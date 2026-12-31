#!/usr/bin/env bash
# Build Debian/Ubuntu .deb, Fedora/RHEL/openSUSE .rpm, and Arch .pkg.tar.zst packages
# from a prebuilt Neodymium binary.
set -euo pipefail

if [[ $# -ne 4 ]]; then
  echo "usage: $0 <binary> <version> <rust-target> <output-dir>" >&2
  exit 2
fi

binary="$(realpath "$1")"
raw_version="${2#v}"
target="$3"
out_dir="$4"

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/.." && pwd)"
common_dir="$script_dir/common"

case "$target" in
  x86_64-unknown-linux-gnu)
    deb_arch="amd64"
    rpm_arch="x86_64"
    pkg_arch="x86_64"
    ;;
  aarch64-unknown-linux-gnu)
    deb_arch="arm64"
    rpm_arch="aarch64"
    pkg_arch="aarch64"
    ;;
  *)
    echo "unsupported package target: $target" >&2
    exit 2
    ;;
esac

[[ -x "$binary" ]] || { echo "binary not found or not executable: $binary" >&2; exit 1; }
[[ -f "$common_dir/neodymium.service" ]] || { echo "missing service unit" >&2; exit 1; }
[[ -f "$common_dir/neodymium.env" ]] || { echo "missing environment template" >&2; exit 1; }
[[ -f "$repo_root/LICENSE" ]] || { echo "missing LICENSE" >&2; exit 1; }

# Debian/RPM use '~' for prereleases so 0.1.0~rc1 < 0.1.0; Arch strips '-' (0.1.0rc1 < 0.1.0).
deb_version="${raw_version//-/\~}"
rpm_version="${raw_version//-/\~}"
arch_pkgver="${raw_version//-/}"

mkdir -p "$out_dir"
out_dir="$(realpath "$out_dir")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

checksum() {
  local file="$1"
  (cd "$out_dir" && sha256sum "$(basename "$file")" > "$(basename "$file").sha256")
}

build_deb() {
  local root="$work/deb-root"
  local pkg="$work/deb-pkg"
  local installed_size

  install -Dm0755 "$binary" "$root/usr/bin/neodymium"
  install -Dm0644 "$common_dir/neodymium.service" "$root/lib/systemd/system/neodymium.service"
  install -Dm0600 "$common_dir/neodymium.env" "$root/etc/neodymium/neodymium.env"
  install -Dm0644 "$repo_root/LICENSE" "$root/usr/share/doc/neodymium/LICENSE"

  installed_size="$(du -sk "$root" | cut -f1)"
  mkdir -p "$pkg/DEBIAN"
  cp -a "$root/." "$pkg/"

  cat > "$pkg/DEBIAN/control" <<EOF
Package: neodymium
Version: ${deb_version}
Architecture: ${deb_arch}
Maintainer: kapsikkum <kapsikkum@users.noreply.github.com>
Installed-Size: ${installed_size}
Depends: libc6, libgcc-s1, ca-certificates
Section: net
Priority: optional
Homepage: https://github.com/kapsikkum/neodymium
Description: Self-hosted BitTorrent DHT crawler and meta-search indexer
 Neodymium is a single-binary pure-Rust BitTorrent DHT crawler, multi-site
 meta-search indexer, and Torznab server with an embedded web UI.
EOF

  cat > "$pkg/DEBIAN/conffiles" <<'EOF'
/etc/neodymium/neodymium.env
EOF

  cat > "$pkg/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = "configure" ] && [ -d /run/systemd/system ]; then
  systemctl daemon-reload >/dev/null 2>&1 || true
fi
EOF
  chmod 0755 "$pkg/DEBIAN/postinst"

  cat > "$pkg/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = "remove" ] && [ -d /run/systemd/system ]; then
  systemctl daemon-reload >/dev/null 2>&1 || true
fi
EOF
  chmod 0755 "$pkg/DEBIAN/postrm"

  local out="$out_dir/neodymium_${deb_version}_${deb_arch}.deb"
  dpkg-deb --root-owner-group --build "$pkg" "$out" >/dev/null
  checksum "$out"
}

build_rpm() {
  local top="$work/rpm"
  local spec="$top/SPECS/neodymium.spec"
  local out="$out_dir/neodymium-${rpm_version}-1.${rpm_arch}.rpm"

  mkdir -p "$top"/{BUILD,RPMS,SOURCES,SPECS,SRPMS}
  install -m 0755 "$binary" "$top/SOURCES/neodymium"
  install -m 0644 "$common_dir/neodymium.service" "$top/SOURCES/neodymium.service"
  install -m 0600 "$common_dir/neodymium.env" "$top/SOURCES/neodymium.env"
  install -m 0644 "$repo_root/LICENSE" "$top/SOURCES/LICENSE"

  cat > "$spec" <<EOF
Name: neodymium
Version: ${rpm_version}
Release: 1
Summary: Self-hosted BitTorrent DHT crawler and meta-search indexer
License: MIT
URL: https://github.com/kapsikkum/neodymium
Source0: neodymium
Source1: neodymium.service
Source2: neodymium.env
Source3: LICENSE
BuildArch: ${rpm_arch}
AutoReqProv: no
Requires: glibc, ca-certificates

%global debug_package %{nil}
%global __os_install_post %{nil}

%description
Neodymium is a single-binary pure-Rust BitTorrent DHT crawler, multi-site
meta-search indexer, and Torznab server with an embedded web UI.

%install
install -Dm0755 %{SOURCE0} %{buildroot}/usr/bin/neodymium
install -Dm0644 %{SOURCE1} %{buildroot}/usr/lib/systemd/system/neodymium.service
install -Dm0600 %{SOURCE2} %{buildroot}/etc/neodymium/neodymium.env
install -Dm0644 %{SOURCE3} %{buildroot}/usr/share/licenses/neodymium/LICENSE

%files
/usr/bin/neodymium
/usr/lib/systemd/system/neodymium.service
%attr(0600,root,root) %config(noreplace) /etc/neodymium/neodymium.env
/usr/share/licenses/neodymium/LICENSE

%post
if [ -d /run/systemd/system ]; then
  systemctl daemon-reload >/dev/null 2>&1 || :
fi

%preun
if [ "\$1" -eq 0 ] && [ -d /run/systemd/system ]; then
  systemctl disable --now neodymium.service >/dev/null 2>&1 || :
fi

%postun
if [ -d /run/systemd/system ]; then
  systemctl daemon-reload >/dev/null 2>&1 || :
fi
EOF

  rpmbuild \
    --define "_topdir $top" \
    --define "debug_package %{nil}" \
    --define "__os_install_post %{nil}" \
    -bb "$spec" >/dev/null
  install -m 0644 "$(find "$top/RPMS" -type f -name '*.rpm' -print -quit)" "$out"
  checksum "$out"
}

build_arch() {
  local root="$work/arch-root"
  local size

  install -Dm0755 "$binary" "$root/usr/bin/neodymium"
  install -Dm0644 "$common_dir/neodymium.service" "$root/usr/lib/systemd/system/neodymium.service"
  install -Dm0600 "$common_dir/neodymium.env" "$root/etc/neodymium/neodymium.env"
  install -Dm0644 "$repo_root/LICENSE" "$root/usr/share/licenses/neodymium/LICENSE"

  size="$(du -sb "$root/usr" "$root/etc" | awk '{sum += $1} END {print sum}')"
  cat > "$root/.PKGINFO" <<EOF
pkgname = neodymium
pkgbase = neodymium
pkgver = ${arch_pkgver}-1
pkgdesc = Self-hosted BitTorrent DHT crawler and meta-search indexer
url = https://github.com/kapsikkum/neodymium
builddate = $(date +%s)
packager = kapsikkum <kapsikkum@users.noreply.github.com>
size = ${size}
arch = ${pkg_arch}
license = MIT
backup = etc/neodymium/neodymium.env
depend = glibc
depend = ca-certificates
EOF

  local out="$out_dir/neodymium-${arch_pkgver}-1-${pkg_arch}.pkg.tar.zst"
  (cd "$root" && tar --zstd --owner=0 --group=0 --numeric-owner -cf "$out" .PKGINFO etc usr)
  checksum "$out"
}

for cmd in dpkg-deb rpmbuild tar zstd sha256sum; do
  command -v "$cmd" >/dev/null 2>&1 || { echo "missing packaging tool: $cmd" >&2; exit 1; }
done

build_deb
build_rpm
build_arch
echo "Built packages in $out_dir"
ls -1 "$out_dir"
