fn main() {
    // ── Git metadata ──────────────────────────────────────────────
    if let Ok(output) = std::process::Command::new("git")
        .args(["rev-parse", "--short=7", "HEAD"])
        .output()
    {
        if output.status.success() {
            let hash = String::from_utf8_lossy(&output.stdout).trim().to_string();
            println!("cargo:rustc-env=DIT_GIT_HASH={}", hash);
        }
    }

    // ── Build timestamp (YYYYMMDD UTC) ────────────────────────────
    // Uses chrono instead of `date` command for cross-platform support.
    let date = chrono::Utc::now().format("%Y%m%d").to_string();
    println!("cargo:rustc-env=DIT_BUILD_TIME={}", date);

    // ── Pre-release tag ────────────────────────────────────────────
    // Official builds have no suffix. Use DIT_PRE_RELEASE=rc.1 for a candidate.
    if let Some(pre) = std::env::var("DIT_PRE_RELEASE")
        .ok()
        .filter(|pre| !pre.is_empty())
    {
        println!("cargo:rustc-env=DIT_PRE_RELEASE={}", pre);
    }

    // ── Rerun triggers ────────────────────────────────────────────
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-env-changed=DIT_PRE_RELEASE");

    // ── Tauri build ───────────────────────────────────────────────
    #[cfg(feature = "desktop")]
    tauri_build::build();
}
