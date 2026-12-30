fn main() {
    // Ensure web/dist exists so `rust-embed` compiles even before `pnpm build` runs.
    let dist = std::path::Path::new("web/dist");
    if !dist.exists() {
        let _ = std::fs::create_dir_all(dist);
    }
    println!("cargo:rerun-if-changed=web/dist");
    println!("cargo:rerun-if-changed=sites");
}
