#!/usr/bin/env bash
# Build TerraRover for the Raspberry Pi and pack a release archive
# (docs/deploiement.md, ADR 0006).
#
# Usage: scripts/package.sh [--no-build] [--binary PATH] [--output-dir DIR]
#
# Building runs scripts/build-pilot-web.sh first (browser pilot page, embedded
# in the binary), then cross.
#
#   --no-build        reuse the binary of a previous cross build
#                     ($CARGO_TARGET_DIR or target/, aarch64-unknown-linux-gnu/release)
#   --binary PATH     pack this binary instead (implies --no-build)
#   --output-dir DIR  where to write the archive (default: dist/)
#
# Produces DIR/terrarover-<version>-aarch64.tar.gz and its `.sha256` file (in
# `sha256sum` format, checkable with `sha256sum -c`). The archive holds one
# directory with the binary, the example configuration, the systemd unit,
# install.sh, uninstall.sh and VERSION (Cargo version and git commit).
#
# Progress goes to stderr; the archive path is the only line on stdout, so
# that scripts/deploy.sh can capture it.

set -euo pipefail

readonly TARGET=aarch64-unknown-linux-gnu
# ELF e_machine value of AArch64 (EM_AARCH64 = 183 = 0xb7), little-endian.
readonly EM_AARCH64=b700

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd -P)"
readonly SCRIPT_DIR REPO_ROOT

BUILD=true
BINARY=""
OUTPUT_DIR="$REPO_ROOT/dist"
STAGE=""

usage() {
    cat <<'EOF'
Usage: scripts/package.sh [--no-build] [--binary PATH] [--output-dir DIR]

Cross-compile TerraRover for aarch64 (without the `sim` feature) and pack
dist/terrarover-<version>-aarch64.tar.gz with its SHA-256 sum.

  --no-build        reuse target/aarch64-unknown-linux-gnu/release/terrarover
  --binary PATH     pack this binary instead (implies --no-build)
  --output-dir DIR  output directory (default: dist/)
  -h, --help        print this help
EOF
}

info() { printf '==> %s\n' "$*" >&2; }

die() {
    printf 'ERROR: %s\n' "$*" >&2
    exit 1
}

cleanup() {
    if [[ -n "$STAGE" ]]; then
        rm -rf "$STAGE"
    fi
}

parse_args() {
    while (($# > 0)); do
        case "$1" in
            --no-build) BUILD=false ;;
            --binary)
                (($# >= 2)) || die "--binary needs a path"
                BINARY="$2"
                BUILD=false
                shift
                ;;
            --output-dir)
                (($# >= 2)) || die "--output-dir needs a path"
                OUTPUT_DIR="$2"
                shift
                ;;
            -h | --help)
                usage
                exit 0
                ;;
            *)
                usage >&2
                die "unknown argument: $1"
                ;;
        esac
        shift
    done
}

build() {
    command -v cross >/dev/null 2>&1 ||
        die "cross not found: cargo install cross --git https://github.com/cross-rs/cross" \
            "(Docker or Podman is also required, see docs/deploiement.md)"
    # The browser pilot page is embedded in the binary (ADR 0015 step 7):
    # built first, then required by crates/terrarover/build.rs, so that an
    # archive never ships the placeholder page. stdout is redirected: it is
    # reserved for the archive path.
    "$SCRIPT_DIR/build-pilot-web.sh" >&2
    info "Building terrarover for $TARGET with cross"
    # No `--features sim`: the binary deployed on the Pi carries no simulation
    # (ADR 0002). The variable reaches the container through Cross.toml.
    (cd -- "$REPO_ROOT" &&
        TERRAROVER_REQUIRE_PILOT_WEB=1 cross build --release --target "$TARGET" -p terrarover) >&2
}

default_binary() {
    local target_dir="${CARGO_TARGET_DIR:-target}"
    # Cargo resolves a relative CARGO_TARGET_DIR against the directory it runs
    # in, which is the repository root for `build`.
    if [[ "$target_dir" != /* ]]; then
        target_dir="$REPO_ROOT/$target_dir"
    fi
    printf '%s/%s/release/terrarover' "$target_dir" "$TARGET"
}

# Refuses anything but a 64-bit little-endian AArch64 ELF file, so that a host
# binary (e.g. `cargo build` output) is never shipped to the Pi by mistake.
check_binary() {
    local binary="$1" header
    [[ -f "$binary" ]] || die "binary not found: $binary (build it first, or drop --no-build)"
    # Bytes 0-3: magic; 4: class (02 = 64-bit); 5: data (01 = little-endian);
    # 18-19: e_machine.
    header="$(od -An -tx1 -N20 -- "$binary" | tr -d ' \n')"
    if [[ "${header:0:12}" != 7f454c460201 || "${header:36:4}" != "$EM_AARCH64" ]]; then
        die "$binary is not an aarch64 Linux executable"
    fi
}

# A reused binary (--no-build, --binary) may predate the pilot page or have
# been built without it: warn, since the browser would get the placeholder.
# The WebAssembly glue names its module, which the placeholder never does.
check_pilot_page() {
    if ! grep -qaF 'terrarover_pilot_web_bg.wasm' -- "$1"; then
        printf 'WARNING: %s has no embedded pilot page (scripts/build-pilot-web.sh, then rebuild)\n' \
            "$1" >&2
    fi
}

cargo_version() {
    local pkgid version
    command -v cargo >/dev/null 2>&1 || die "cargo not found"
    pkgid="$(cd -- "$REPO_ROOT" && cargo pkgid -p terrarover)"
    # `path+file:///…/crates/terrarover#0.1.0` or `…#terrarover@0.1.0`.
    version="${pkgid##*#}"
    version="${version##*@}"
    [[ "$version" =~ ^[0-9A-Za-z.+-]+$ ]] || die "unexpected cargo pkgid output: $pkgid"
    printf '%s' "$version"
}

git_commit() {
    local commit
    if commit="$(git -C "$REPO_ROOT" rev-parse --short=12 HEAD 2>/dev/null)"; then
        # Tracked changes not yet committed: the binary may not match the commit.
        if [[ -n "$(git -C "$REPO_ROOT" status --porcelain --untracked-files=no)" ]]; then
            commit="$commit-dirty"
        fi
        printf '%s' "$commit"
    else
        printf 'unknown'
    fi
}

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum -- "$@"
    else
        # macOS: same output format as sha256sum.
        shasum -a 256 -- "$@"
    fi
}

main() {
    parse_args "$@"

    if [[ "$BUILD" == true ]]; then
        build
    fi
    if [[ -z "$BINARY" ]]; then
        BINARY="$(default_binary)"
    fi
    check_binary "$BINARY"
    check_pilot_page "$BINARY"

    local version commit name archive
    version="$(cargo_version)"
    commit="$(git_commit)"
    name="terrarover-$version-aarch64"

    trap cleanup EXIT
    STAGE="$(mktemp -d)"
    local dir="$STAGE/$name"
    mkdir -p -- "$dir"
    install -m 0755 -- "$BINARY" "$dir/terrarover"
    install -m 0644 -- "$REPO_ROOT/config/terrarover.example.toml" "$dir/terrarover.example.toml"
    install -m 0644 -- "$REPO_ROOT/deploy/terrarover.service" "$dir/terrarover.service"
    install -m 0755 -- "$REPO_ROOT/deploy/install.sh" "$dir/install.sh"
    install -m 0755 -- "$REPO_ROOT/deploy/uninstall.sh" "$dir/uninstall.sh"
    cat >"$dir/VERSION" <<EOF
name=terrarover
version=$version
commit=$commit
target=$TARGET
built=$([[ "$BUILD" == true ]] && printf 'cross' || printf 'reused')
date=$(date -u +%Y-%m-%dT%H:%M:%SZ)
EOF
    chmod 0644 "$dir/VERSION"

    mkdir -p -- "$OUTPUT_DIR"
    OUTPUT_DIR="$(cd -- "$OUTPUT_DIR" && pwd -P)"
    archive="$OUTPUT_DIR/$name.tar.gz"

    local tar_options=()
    # GNU tar: root ownership and a stable member order, whoever packs it.
    # (No `tar --version | grep -q`: with pipefail, grep closing the pipe early
    # could make tar fail with SIGPIPE.)
    if [[ "$(tar --version 2>/dev/null)" == *"GNU tar"* ]]; then
        tar_options=(--owner=0 --group=0 --numeric-owner --sort=name)
    fi
    # `${a[@]+…}`: an empty array is "unbound" for `set -u` in bash < 4.4 (macOS).
    tar ${tar_options[@]+"${tar_options[@]}"} -C "$STAGE" -czf "$archive.tmp" "$name"
    mv -f -- "$archive.tmp" "$archive"
    # Relative name inside the sum file: `sha256sum -c` runs next to the archive.
    (cd -- "$OUTPUT_DIR" && sha256 "$name.tar.gz" >"$name.tar.gz.sha256")

    info "Archive: $archive ($commit)"
    printf '%s\n' "$archive"
}

main "$@"
