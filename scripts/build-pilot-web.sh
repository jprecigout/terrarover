#!/usr/bin/env bash
# Build the browser pilot client (terrarover-pilot-web, ADR 0015 step 7).
#
# Usage: scripts/build-pilot-web.sh [--debug]
#
#   --debug   unoptimized WebAssembly (faster build, larger module)
#
# Compiles the crate for wasm32-unknown-unknown, generates its JavaScript glue
# with the `wasm-bindgen` command-line tool (`--target web`: an ES module the
# page imports), and copies the hand-written page (www/) next to it, in
# crates/terrarover-pilot-web/pkg/. The `terrarover` binary embeds that
# directory when it exists (crates/terrarover/build.rs); otherwise it serves a
# placeholder page.
#
# Requirements:
#   rustup target add wasm32-unknown-unknown
#   cargo install wasm-bindgen-cli --version <version of wasm-bindgen in Cargo.lock>
# `wasm-opt` (binaryen) is used when present, to shrink the module.

set -euo pipefail

readonly TARGET=wasm32-unknown-unknown
readonly CRATE=terrarover-pilot-web
readonly ARTIFACT=terrarover_pilot_web
# Hand-written files of the page, copied as they are.
readonly PAGE_FILES=(index.html style.css app.js)

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd -P)"
readonly SCRIPT_DIR REPO_ROOT
readonly CRATE_DIR="$REPO_ROOT/crates/$CRATE"
readonly OUT_DIR="$CRATE_DIR/pkg"

PROFILE=pilot-web

info() { printf '==> %s\n' "$*" >&2; }

die() {
    printf 'ERROR: %s\n' "$*" >&2
    exit 1
}

parse_args() {
    while (($# > 0)); do
        case "$1" in
            --debug) PROFILE=dev ;;
            -h | --help)
                sed -n '2,19p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
                exit 0
                ;;
            *) die "unknown option: $1" ;;
        esac
        shift
    done
}

# Version of the `wasm-bindgen` crate locked in Cargo.lock: the command-line
# tool must be exactly the same version, or the glue does not match the
# module.
locked_bindgen_version() {
    awk '
        $0 == "name = \"wasm-bindgen\"" { found = 1; next }
        found && /^version = / { gsub(/"/, "", $3); print $3; exit }
    ' "$REPO_ROOT/Cargo.lock"
}

check_tools() {
    command -v cargo >/dev/null 2>&1 || die "cargo not found"
    if command -v rustup >/dev/null 2>&1; then
        rustup target list --installed | grep -qx "$TARGET" ||
            die "target $TARGET missing: rustup target add $TARGET"
    fi
    local locked installed
    locked="$(locked_bindgen_version)"
    [[ -n "$locked" ]] || die "wasm-bindgen not found in Cargo.lock"
    command -v wasm-bindgen >/dev/null 2>&1 ||
        die "wasm-bindgen not found: cargo install wasm-bindgen-cli --version $locked"
    installed="$(wasm-bindgen --version | awk '{ print $2 }')"
    [[ "$installed" == "$locked" ]] ||
        die "wasm-bindgen $installed installed, $locked required:" \
            "cargo install wasm-bindgen-cli --version $locked --force"
}

main() {
    parse_args "$@"
    check_tools

    local target_dir="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
    if [[ "$target_dir" != /* ]]; then
        target_dir="$REPO_ROOT/$target_dir"
    fi
    # Cargo writes the `dev` profile to `debug/`, any other to its own name.
    local profile_dir="$PROFILE"
    [[ "$PROFILE" == dev ]] && profile_dir=debug

    info "Building $CRATE for $TARGET ($PROFILE)"
    (cd -- "$REPO_ROOT" && cargo build --locked -p "$CRATE" --target "$TARGET" --profile "$PROFILE") >&2

    # Built in a temporary directory, then swapped in: an interrupted build
    # never leaves a half-written page that the binary would embed.
    local stage
    stage="$(mktemp -d "$CRATE_DIR/.pkg.XXXXXX")"
    # mktemp creates it private (0700): readable by a build run under
    # another account (cross container, CI).
    chmod 0755 -- "$stage"
    trap 'rm -rf -- "$stage"' EXIT

    info "Generating the JavaScript glue"
    wasm-bindgen --target web --no-typescript --out-dir "$stage" \
        "$target_dir/$TARGET/$profile_dir/$ARTIFACT.wasm"

    if [[ "$PROFILE" != dev ]] && command -v wasm-opt >/dev/null 2>&1; then
        info "Optimizing with wasm-opt"
        wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int \
            -o "$stage/${ARTIFACT}_bg.wasm" "$stage/${ARTIFACT}_bg.wasm"
    fi

    local file
    for file in "${PAGE_FILES[@]}"; do
        install -m 0644 -- "$CRATE_DIR/www/$file" "$stage/$file"
    done

    rm -rf -- "$OUT_DIR"
    mv -- "$stage" "$OUT_DIR"
    trap - EXIT
    info "Pilot page ready in ${OUT_DIR#"$REPO_ROOT"/}: rebuild terrarover to embed it"
    ls -l -- "$OUT_DIR" >&2
}

main "$@"
