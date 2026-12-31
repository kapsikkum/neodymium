use serde::Serialize;

use crate::db::TorrentFile;
use crate::taxonomy;

const MAX_REASONS: usize = 5;
const MAX_FILES: usize = 4;
const MAX_FILE_CHARS: usize = 200;

const REASON_ALWAYS: &str = "High-risk executable, script, or shortcut";
const REASON_VIDEO: &str = "Program or script inside a video torrent";
const REASON_AUDIO: &str = "Program or script inside an audio torrent";
const REASON_BOOK: &str = "Program or script inside a book torrent";
const REASON_MEDIA: &str = "Program or script bundled with media files";
const REASON_MACRO: &str = "Macro-enabled Office document";
const REASON_DOUBLE_EXTENSION: &str = "Double extension hides an executable or script";
const REASON_HIDDEN_UNICODE: &str = "Hidden Unicode direction controls in filename";
const REASON_CODEC_LURE: &str = "Suspicious codec lure file";
const REASON_PASSWORD_LURE: &str = "Suspicious password lure file";

/// Heuristic metadata warning for a torrent. This never scans file contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RiskAssessment {
    pub reasons: Vec<&'static str>,
    pub files: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MediaContext {
    Video,
    Audio,
    Book,
    Media,
}

impl MediaContext {
    fn reason(self) -> &'static str {
        match self {
            Self::Video => REASON_VIDEO,
            Self::Audio => REASON_AUDIO,
            Self::Book => REASON_BOOK,
            Self::Media => REASON_MEDIA,
        }
    }
}

const ALWAYS_RISKY_EXTS: &[&str] = &[
    "scr",
    "pif",
    "hta",
    "lnk",
    "url",
    "reg",
    "scf",
    "cpl",
    "msc",
    "gadget",
    "application",
    "appref-ms",
    "vbs",
    "vbe",
    "wsf",
    "wsh",
    "wsc",
    "jse",
];

const EXEC_RISK_EXTS: &[&str] = &[
    "exe",
    "com",
    "bat",
    "cmd",
    "ps1",
    "psm1",
    "psd1",
    "js",
    "mjs",
    "msi",
    "msp",
    "mst",
    "msix",
    "msixbundle",
    "appx",
    "appxbundle",
    "dll",
    "sys",
    "drv",
    "vxd",
    "ocx",
    "inf",
    "py",
    "pyw",
    "pl",
    "rb",
    "jar",
    "jnlp",
    "apk",
    "xapk",
    "app",
    "pkg",
    "dmg",
    "command",
    "scpt",
    "applescript",
    "sh",
    "bash",
    "zsh",
    "run",
    "appimage",
    "deb",
    "rpm",
    "vhd",
    "vhdx",
    "vmdk",
];

const MACRO_EXTS: &[&str] = &[
    "docm", "dotm", "xlsm", "xltm", "xlam", "xlsb", "pptm", "potm", "ppam",
];

const DECOY_EXTS: &[&str] = &[
    "mkv", "mp4", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "ts", "m2ts", "vob",
    "mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "wma", "jpg", "jpeg", "png", "gif", "bmp",
    "webp", "svg", "tif", "tiff", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "rtf",
    "odt", "csv", "epub", "mobi", "azw3", "djvu", "cbz", "cbr", "zip", "rar", "7z", "tar", "gz",
    "bz2", "xz", "tgz", "srt", "sub", "ass", "ssa", "vtt", "iso", "img", "cue",
];

const MEDIA_EXTS: &[&str] = &[
    "mkv", "mp4", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "ts", "m2ts", "vob",
    "mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "epub", "pdf", "mobi", "azw3", "djvu",
    "cbz", "cbr",
];

const BENIGN_EXTRA_EXTS: &[&str] = &[
    "mkv", "mp4", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "ts", "m2ts", "vob",
    "mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "wma", "jpg", "jpeg", "png", "gif", "bmp",
    "webp", "svg", "tif", "tiff", "ico", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt",
    "txt", "rtf", "nfo", "md", "csv", "epub", "mobi", "azw3", "djvu", "cbz", "cbr", "zip", "rar",
    "7z", "tar", "gz", "bz2", "xz", "tgz", "srt", "sub", "ass", "ssa", "vtt", "idx", "sup", "sfv",
    "md5", "sha1", "sha256", "m3u", "m3u8", "cue", "log", "html", "htm", "xml", "json", "ttf",
    "otf", "woff", "woff2",
];

const PASSWORD_LURE_EXTS: &[&str] = &[
    "txt", "url", "lnk", "exe", "scr", "bat", "cmd", "ps1", "vbs", "vbe", "js", "jse", "wsf",
    "hta", "reg", "html", "htm", "rtf",
];

/// Inspect a torrent name and file manifest for common malware lures.
///
/// This is a single O(files) allocation-free pass for clean torrents. It uses no regexes,
/// database calls, network calls, or file-content reads.
pub fn assess_torrent(
    name: &str,
    files: &[TorrentFile],
    category_id: u32,
) -> Option<RiskAssessment> {
    let media = media_context(category_id, files);
    let mut out = RiskAssessment {
        reasons: Vec::new(),
        files: Vec::new(),
    };

    inspect_candidate(name, name, media, &mut out);
    for file in files {
        if out.reasons.len() >= MAX_REASONS {
            break;
        }
        inspect_candidate(&file.path, file_basename(&file.path), media, &mut out);
    }

    if out.reasons.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn media_context(category_id: u32, files: &[TorrentFile]) -> Option<MediaContext> {
    match taxonomy::root_id(category_id) {
        2000 | 5000 | 6000 => return Some(MediaContext::Video),
        3000 => return Some(MediaContext::Audio),
        7000 => return Some(MediaContext::Book),
        _ => {}
    }
    if files
        .iter()
        .any(|file| extension(file_basename(&file.path)).is_some_and(|ext| ext_in(ext, MEDIA_EXTS)))
    {
        Some(MediaContext::Media)
    } else {
        None
    }
}

fn inspect_candidate(
    candidate: &str,
    basename: &str,
    media: Option<MediaContext>,
    out: &mut RiskAssessment,
) {
    if has_hidden_unicode(candidate) {
        add_finding(out, REASON_HIDDEN_UNICODE, candidate);
    }

    let Some(ext) = extension(basename) else {
        if is_password_lure(basename, None) {
            add_finding(out, REASON_PASSWORD_LURE, candidate);
        }
        return;
    };

    let always_risky = ext_in(ext, ALWAYS_RISKY_EXTS);
    if always_risky {
        add_finding(out, REASON_ALWAYS, candidate);
    } else if let Some(context) = media {
        if ext_in(ext, EXEC_RISK_EXTS) {
            add_finding(out, context.reason(), candidate);
        }
    }

    if ext_in(ext, MACRO_EXTS) {
        add_finding(out, REASON_MACRO, candidate);
    }

    if is_dangerous_extension(ext)
        && preceding_extension(basename).is_some_and(|prev| ext_in(prev, DECOY_EXTS))
    {
        add_finding(out, REASON_DOUBLE_EXTENSION, candidate);
    }

    if media.is_some()
        && contains_ascii_case_insensitive(basename, "codec")
        && !always_risky
        && !ext_in(ext, EXEC_RISK_EXTS)
        && !ext_in(ext, MACRO_EXTS)
        && !ext_in(ext, BENIGN_EXTRA_EXTS)
    {
        add_finding(out, REASON_CODEC_LURE, candidate);
    }

    if is_password_lure(basename, Some(ext)) {
        add_finding(out, REASON_PASSWORD_LURE, candidate);
    }
}

fn add_finding(out: &mut RiskAssessment, reason: &'static str, candidate: &str) {
    if out.reasons.len() >= MAX_REASONS {
        return;
    }
    if !out.reasons.contains(&reason) {
        out.reasons.push(reason);
    }
    if out.files.len() < MAX_FILES {
        let display = truncate_path(candidate);
        if !out.files.contains(&display) {
            out.files.push(display);
        }
    }
}

fn truncate_path(path: &str) -> String {
    let len = path.chars().count();
    if len <= MAX_FILE_CHARS {
        return path.to_string();
    }
    let tail: String = path.chars().skip(len - (MAX_FILE_CHARS - 1)).collect();
    format!("…{tail}")
}

fn file_basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn extension(name: &str) -> Option<&str> {
    let trimmed = name.trim_end();
    let dot = trimmed.rfind('.')?;
    if dot == 0 || dot + 1 >= trimmed.len() {
        return None;
    }
    let ext = &trimmed[dot + 1..];
    if ext
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Some(ext)
    } else {
        None
    }
}

fn preceding_extension(name: &str) -> Option<&str> {
    let trimmed = name.trim_end();
    let last_dot = trimmed.rfind('.')?;
    let stem = trimmed[..last_dot].trim_end();
    let prev_dot = stem.rfind('.')?;
    if prev_dot == 0 || prev_dot + 1 >= stem.len() {
        return None;
    }
    let ext = &stem[prev_dot + 1..];
    if ext
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Some(ext)
    } else {
        None
    }
}

fn ext_in(ext: &str, list: &[&str]) -> bool {
    list.iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

fn is_dangerous_extension(ext: &str) -> bool {
    ext_in(ext, ALWAYS_RISKY_EXTS) || ext_in(ext, EXEC_RISK_EXTS) || ext_in(ext, MACRO_EXTS)
}

fn is_password_lure(basename: &str, ext: Option<&str>) -> bool {
    if !contains_ascii_case_insensitive(basename, "password")
        && !contains_ascii_case_insensitive(basename, "passwd")
    {
        return false;
    }
    ext.is_none_or(|value| ext_in(value, PASSWORD_LURE_EXTS))
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    !needle.is_empty()
        && haystack.len() >= needle.len()
        && haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

fn has_hidden_unicode(input: &str) -> bool {
    input.chars().any(|c| {
        matches!(
            c,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> TorrentFile {
        TorrentFile {
            path: path.to_string(),
            size: 1_000,
        }
    }

    #[test]
    fn clean_media_torrents_are_not_flagged() {
        let files = vec![
            file("Movie.2024.1080p.mkv"),
            file("Movie.2024.1080p.srt"),
            file("Sample/sample.mkv"),
            file("Cover.jpg"),
            file("Release.nfo"),
            file("Subs/French.srt"),
        ];
        assert_eq!(assess_torrent("Movie.2024.1080p-GRP", &files, 2040), None);
        assert_eq!(
            assess_torrent(
                "Album.2024.FLAC",
                &[file("01.flac"), file("cover.png")],
                3010
            ),
            None
        );
        assert_eq!(
            assess_torrent("Ebook.EPUB", &[file("Ebook.epub"), file("cover.jpg")], 7020),
            None
        );
    }

    #[test]
    fn executable_inside_media_torrent_is_flagged() {
        let files = vec![file("Movie.2024.1080p.mkv"), file("Codec.Installer.exe")];
        let risk = assess_torrent("Movie.2024.1080p-GRP", &files, 2040).expect("flagged");
        assert!(risk.reasons.contains(&REASON_VIDEO));
        assert!(risk.files.iter().any(|f| f == "Codec.Installer.exe"));
    }

    #[test]
    fn software_torrents_do_not_flag_expected_executables() {
        let files = vec![
            file("setup.exe"),
            file("data.dll"),
            file("install.bat"),
            file("readme.txt"),
        ];
        assert_eq!(assess_torrent("App.Setup", &files, 4010), None);
        // Native folders are fine too, while always-risky types still warn.
        assert!(
            assess_torrent("App.Setup", &[file("setup.exe"), file("loader.scr")], 4010).is_some()
        );
    }

    #[test]
    fn double_extension_and_hidden_unicode_are_flagged() {
        let risk =
            assess_torrent("Movie.2024", &[file("Movie.2024.mkv.exe")], 2040).expect("flagged");
        assert!(risk.reasons.contains(&REASON_DOUBLE_EXTENSION));
        assert!(risk.reasons.contains(&REASON_VIDEO));

        let rtl = assess_torrent("Movie", &[file("Movie.\u{202E}exe.mkv")], 2040).expect("flagged");
        assert!(rtl.reasons.contains(&REASON_HIDDEN_UNICODE));

        let spaced = assess_torrent("Movie", &[file("Movie.mkv   .scr")], 2040).expect("flagged");
        assert!(spaced.reasons.contains(&REASON_DOUBLE_EXTENSION));
        assert!(spaced.reasons.contains(&REASON_ALWAYS));
    }

    #[test]
    fn name_only_media_results_can_be_flagged() {
        let risk = assess_torrent("Movie.2024.1080p.mkv.exe", &[], 2000).expect("flagged");
        assert!(risk.reasons.contains(&REASON_DOUBLE_EXTENSION));
        assert!(risk.reasons.contains(&REASON_VIDEO));
        assert_eq!(assess_torrent("Movie.2024.1080p.mkv", &[], 2000), None);
    }

    #[test]
    fn macro_documents_and_other_category_media_bundles_are_flagged() {
        let macro_risk =
            assess_torrent("Templates", &[file("Invoice.xlsm")], 4010).expect("flagged");
        assert!(macro_risk.reasons.contains(&REASON_MACRO));

        let bundle = assess_torrent("Mystery", &[file("clip.mp4"), file("helper.exe")], 8000)
            .expect("flagged");
        assert!(bundle.reasons.contains(&REASON_MEDIA));
        // A plain executable in Other is not enough to guess.
        assert_eq!(assess_torrent("Tool", &[file("helper.exe")], 8000), None);
    }

    #[test]
    fn codec_and_password_lures_are_flagged_without_false_positives() {
        let codec = assess_torrent("Movie", &[file("Movie.mkv"), file("starcodec.pma")], 2040)
            .expect("flagged");
        assert!(codec.reasons.contains(&REASON_CODEC_LURE));

        let password = assess_torrent("Movie", &[file("Movie.mkv"), file("password.txt")], 2040)
            .expect("flagged");
        assert!(password.reasons.contains(&REASON_PASSWORD_LURE));

        assert_eq!(
            assess_torrent(
                "Password.2002.1080p.mkv",
                &[file("Password.2002.1080p.mkv")],
                2040
            ),
            None
        );
        assert_eq!(
            assess_torrent(
                "The.Password.2002.pdf",
                &[file("The.Password.2002.pdf")],
                7020
            ),
            None
        );
    }

    #[test]
    fn always_risky_types_are_flagged_across_categories() {
        for ext in ["scr", "pif", "hta", "lnk", "url", "vbs", "wsf"] {
            let path = format!("Program.{ext}");
            let risk = assess_torrent("Program", &[file(&path)], 4010).expect("flagged");
            assert!(risk.reasons.contains(&REASON_ALWAYS), "{ext}");
        }
    }

    #[test]
    fn clean_large_manifests_scan_without_false_positives() {
        let files: Vec<TorrentFile> = (0..5_000)
            .map(|i| file(&format!("Series/Season 01/Episode {i:04}.mkv")))
            .collect();
        assert_eq!(assess_torrent("Series.S01.1080p", &files, 5040), None);
    }
}
