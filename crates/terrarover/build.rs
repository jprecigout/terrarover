//! Build script of the `terrarover` binary: embeds the short Git commit.
//!
//! Sets `TERRAROVER_GIT_COMMIT` (read with `option_env!` by
//! `terrarover::banner`) to the output of `git rev-parse --short HEAD`.
//! It never fails the build: without `git`, outside a repository (source
//! archive) or inside a container where `git` refuses the checkout, the
//! variable is simply not set and the banner shows no commit. A shallow
//! clone or a linked worktree works like a normal checkout.
//! No dependency is used, on purpose (lightweight, offline).

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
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
