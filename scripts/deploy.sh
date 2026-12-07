#!/usr/bin/env bash
# Package TerraRover and install it on a Raspberry Pi over SSH
# (docs/deploiement.md, ADR 0006: copy with scp, systemd service).
#
# Usage: scripts/deploy.sh [--no-build] [--binary PATH] [--output-dir DIR]
#                          [--setup-interfaces] [--no-start] [--dry-run] user@host
#
#   --no-build, --binary, --output-dir  passed to scripts/package.sh
#   --setup-interfaces, --no-start      passed to install.sh on the Pi
#   --dry-run                           install.sh only prints its actions on
#                                       the Pi (the archive is still copied)
#
# Steps: package (or reuse) the archive, copy it and its SHA-256 sum to the
# remote home directory with scp, then, in one `ssh -t` session: move them to
# a temporary directory, check the sum, extract, run `sudo ./install.sh`, and
# delete the temporary directory. `-t` lets sudo ask for a password.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
readonly SCRIPT_DIR

PACKAGE_ARGS=()
INSTALL_ARGS=()
HOST=""

usage() {
    cat <<'EOF'
Usage: scripts/deploy.sh [options] user@host

Package TerraRover, copy it to the Raspberry Pi and run install.sh there.

  --no-build          reuse the last cross build
  --binary PATH       deploy this aarch64 binary (implies --no-build)
  --output-dir DIR    local directory of the archive (default: dist/)
  --setup-interfaces  enable I2C/SPI and disable the serial console (reboot required)
  --no-start          do not (re)start the service
  --dry-run           install.sh only prints its actions on the Pi
  -h, --help          print this help
EOF
}

info() { printf '==> %s\n' "$*" >&2; }

die() {
    printf 'ERROR: %s\n' "$*" >&2
    exit 1
}

parse_args() {
    while (($# > 0)); do
        case "$1" in
            --no-build) PACKAGE_ARGS+=("$1") ;;
            --binary | --output-dir)
                (($# >= 2)) || die "$1 needs a path"
                PACKAGE_ARGS+=("$1" "$2")
                shift
                ;;
            --setup-interfaces | --no-start | --dry-run) INSTALL_ARGS+=("$1") ;;
            -h | --help)
                usage
                exit 0
                ;;
            -*)
                usage >&2
                die "unknown option: $1"
                ;;
            *)
                [[ -z "$HOST" ]] || die "only one destination is allowed"
                HOST="$1"
                ;;
        esac
        shift
    done
    [[ -n "$HOST" ]] || {
        usage >&2
        die "missing destination user@host"
    }
}

main() {
    parse_args "$@"

    local archive name top
    archive="$("$SCRIPT_DIR/package.sh" ${PACKAGE_ARGS[@]+"${PACKAGE_ARGS[@]}"})"
    name="$(basename -- "$archive")"
    top="${name%.tar.gz}"
    [[ -f "$archive.sha256" ]] || die "missing $archive.sha256"
    # The name is interpolated into the remote shell command below: only
    # characters that need no quoting are accepted.
    [[ "$name" =~ ^[A-Za-z0-9._+-]+\.tar\.gz$ ]] || die "unexpected archive name: $name"

    info "Copying $name to $HOST"
    # Trailing ':' = remote home directory. The archive is moved to a private
    # temporary directory by the remote script.
    scp -q -- "$archive" "$archive.sha256" "$HOST:"

    # POSIX sh: it runs in the login shell of the remote user. INSTALL_ARGS
    # only holds fixed option names, so plain word joining is safe.
    local remote
    remote="set -eu
dir=\$(mktemp -d /tmp/terrarover-deploy.XXXXXX)
trap 'rm -rf \"\$dir\"' EXIT
mv ~/$name ~/$name.sha256 \"\$dir\"/
cd \"\$dir\"
sha256sum -c $name.sha256
tar -xzf $name
sudo ./$top/install.sh ${INSTALL_ARGS[*]-}"

    info "Installing on $HOST"
    ssh -t -- "$HOST" "$remote"
}

main "$@"
