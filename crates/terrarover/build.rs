//! Build script of the `terrarover` binary: embeds the short Git commit and,
//! when it has been built, the browser pilot page.
//!
//! # Git commit
//!
//! Sets `TERRAROVER_GIT_COMMIT` (read with `option_env!` by
//! `terrarover::banner`) to the output of `git rev-parse --short HEAD`.
//! It never fails the build: without `git`, outside a repository (source
//! archive) or inside a container where `git` refuses the checkout, the
//! variable is simply not set and the banner shows no commit. A shallow
//! clone or a linked worktree works like a normal checkout.
//! No dependency is used, on purpose (lightweight, offline).
//!
//! # Pilot page (ADR 0015 step 7)
//!
//! `scripts/build-pilot-web.sh` writes the page to
//! `crates/terrarover-pilot-web/pkg/` (WebAssembly needs its own target and
//! the `wasm-bindgen` tool, which a plain `cargo build` cannot run). When every
//! file is there, the `pilot_web` cfg is set with the directory in
//! `TERRAROVER_PILOT_WEB_DIR`, and `src/pilot_site.rs` embeds the files with
//! `include_bytes!`; otherwise the binary serves a placeholder page, so that
//! `cargo build` and `cargo test` keep working without the WebAssembly
//! toolchain. `TERRAROVER_REQUIRE_PILOT_WEB=1` (set by `scripts/package.sh`)
//! turns a missing page into a build error: a release archive never ships the
//! placeholder by mistake.

use std::path::PathBuf;
use std::process::Command;

/// Files of the pilot page; kept in step with `src/pilot_site.rs`.
const PILOT_FILES: [&str; 5] = [
    "index.html",
    "style.css",
    "app.js",
    "terrarover_pilot_web.js",
    "terrarover_pilot_web_bg.wasm",
];

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    pilot_page();
    git_commit();
}

/// Embeds the pilot page if built (see the module documentation).
fn pilot_page() {
    println!("cargo::rustc-check-cfg=cfg(pilot_web)");
    println!("cargo::rerun-if-env-changed=TERRAROVER_REQUIRE_PILOT_WEB");
    // Always set by Cargo for build scripts.
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let dir = manifest.join("../terrarover-pilot-web/pkg");
    // A directory is scanned recursively by Cargo: a rebuilt file embeds the
    // page again. A missing path would be stale forever (the binary rebuilt
    // on every command), so without `pkg/` its parent is watched: the
    // directory appearing triggers the embedding.
    let watched = if dir.is_dir() {
        dir.clone()
    } else {
        manifest.join("../terrarover-pilot-web")
    };
    println!("cargo::rerun-if-changed={}", watched.display());

    let missing: Vec<&str> = PILOT_FILES
        .into_iter()
        .filter(|file| !dir.join(file).is_file())
        .collect();
    if missing.is_empty() {
        println!("cargo::rustc-cfg=pilot_web");
        println!(
            "cargo::rustc-env=TERRAROVER_PILOT_WEB_DIR={}",
            dir.display()
        );
    } else if std::env::var_os("TERRAROVER_REQUIRE_PILOT_WEB").is_some_and(|value| value == "1") {
        println!(
            "cargo::error=pilot page missing in {} ({}): run scripts/build-pilot-web.sh first",
            dir.display(),
            missing.join(", ")
        );
    }
}

/// Sets `TERRAROVER_GIT_COMMIT` (see the module documentation).
fn git_commit() {
    if let Some(git_dir) = git_output(&["rev-parse", "--absolute-git-dir"]) {
        // Rebuild when the checked-out commit changes: `HEAD` moves on a
        // checkout, the refs on a commit (directories are scanned
        // recursively by Cargo), `packed-refs` after a `git gc`.
        // In a linked worktree, `HEAD` is private to the worktree but the
        // refs live in the common directory: watching only the worktree's
        // git dir would keep a stale commit after a commit on its branch.
        let git_dir = PathBuf::from(git_dir);
        let common_dir = git_output(&["rev-parse", "--git-common-dir"])
            .map(PathBuf::from)
            // Printed relative to the current directory when not absolute;
            // `Path::join` keeps an absolute path as is.
            .and_then(|dir| Some(std::env::current_dir().ok()?.join(dir)))
            .unwrap_or_else(|| git_dir.clone());
        let watched = [
            git_dir.join("HEAD"),
            common_dir.join("refs"),
            common_dir.join("packed-refs"),
        ];
        for path in watched {
            // A missing path would make Cargo rerun the script every time.
            if path.exists() {
                println!("cargo::rerun-if-changed={}", path.display());
            }
        }
    }
    if let Some(commit) = git_output(&["rev-parse", "--short", "HEAD"]).filter(|c| is_short_hash(c))
    {
        println!("cargo::rustc-env=TERRAROVER_GIT_COMMIT={commit}");
    }
}

/// Runs `git` with `args` and returns its trimmed standard output, or `None`
/// when `git` is missing, fails or prints something that is not UTF-8.
fn git_output(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// `true` for an abbreviated SHA-1/SHA-256 object name: only lowercase hex
/// digits, 4 to 64 characters. Anything else (unexpected `git` output) is
/// not embedded, so the banner cannot be fed arbitrary text.
fn is_short_hash(text: &str) -> bool {
    (4..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
