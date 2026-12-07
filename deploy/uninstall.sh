#!/usr/bin/env bash
# Uninstall TerraRover from a Raspberry Pi (docs/deploiement.md).
#
# Stops and disables the service, then removes the binary, the systemd unit and
# /usr/local/share/terrarover. The configuration (/etc/terrarover) and the
# `terrarover` system user are kept unless --purge is given.
#
# Installed by install.sh as /usr/local/share/terrarover/uninstall.sh; also
# shipped in the release archive.
#
# Usage: sudo ./uninstall.sh [--purge] [--dry-run]
#
# Environment variables, for tests only (scripts/test-install.sh):
#   TERRAROVER_ROOT  absolute prefix prepended to every file path (default:
#                    empty). User and systemd commands are still executed.
#                    Refused unless the directory holds the
#                    `.terrarover-test-root` marker.

set -euo pipefail

readonly SERVICE=terrarover
readonly SERVICE_USER=terrarover

readonly BIN_PATH=/usr/local/bin/terrarover
readonly UNIT_PATH=/etc/systemd/system/terrarover.service
readonly CONFIG_DIR=/etc/terrarover
readonly SHARE_DIR=/usr/local/share/terrarover

ROOT="${TERRAROVER_ROOT:-}"
ROOT="${ROOT%/}"
readonly ROOT
# File that must exist in a non-empty TERRAROVER_ROOT (created by the tests).
readonly TEST_MARKER=.terrarover-test-root

DRY_RUN=false
PURGE=false

usage() {
    cat <<'EOF'
Usage: sudo ./uninstall.sh [--purge] [--dry-run]

Stop and remove the TerraRover service and binary.

  --purge     also remove /etc/terrarover and the 'terrarover' system user
  --dry-run   print the actions without performing them
  -h, --help  print this help
EOF
}

info() { printf '==> %s\n' "$*"; }
warn() { printf 'WARNING: %s\n' "$*" >&2; }

die() {
    printf 'ERROR: %s\n' "$*" >&2
    exit 1
}

# Prefixes a system path with TERRAROVER_ROOT.
path() { printf '%s%s' "$ROOT" "$1"; }

# Runs a modifying command, or only prints it with --dry-run.
run() {
    if [[ "$DRY_RUN" == true ]]; then
        printf '[dry-run]'
        printf ' %q' "$@"
        printf '\n'
    else
        "$@"
    fi
}

parse_args() {
    while (($# > 0)); do
        case "$1" in
            --purge) PURGE=true ;;
            --dry-run) DRY_RUN=true ;;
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

check_privileges() {
    if [[ -n "$ROOT" ]]; then
        [[ "$ROOT" == /* ]] || die "TERRAROVER_ROOT must be an absolute path: $ROOT"
        # Same guard as install.sh: an inherited TERRAROVER_ROOT must never
        # make the real service be stopped while files elsewhere are removed.
        [[ -f "$ROOT/$TEST_MARKER" ]] ||
            die "TERRAROVER_ROOT is reserved for scripts/test-install.sh ($ROOT/$TEST_MARKER" \
                "is missing): unset it to uninstall from this system"
        info "TEST MODE: files are removed under $ROOT"
    fi
    if [[ -z "$ROOT" && "$DRY_RUN" == false && "$(id -u)" != 0 ]]; then
        die "must run as root: sudo $0"
    fi
}

stop_service() {
    if ! command -v systemctl >/dev/null 2>&1; then
        warn "systemctl not found: the service cannot be stopped"
        return
    fi
    if [[ -e "$(path "$UNIT_PATH")" ]]; then
        # The binary must still be present: stopping runs ExecStopPost
        # (`terrarover stop`), which cuts the motors and servos.
        info "Stopping and disabling the service"
        # systemd loads a unit file on demand, so stopping an installed unit
        # only fails when something is really wrong. The binary is then kept:
        # without it, ExecStopPost could no longer cut the motors of a service
        # that may still be running.
        run systemctl stop "$SERVICE" ||
            die "systemctl stop $SERVICE failed: nothing removed (the binary is needed to cut" \
                "the motors); check 'systemctl status $SERVICE'"
        run systemctl disable "$SERVICE" || warn "systemctl disable $SERVICE failed"
    else
        info "No unit $UNIT_PATH: nothing to stop"
    fi
}

remove_files() {
    info "Removing $BIN_PATH, $UNIT_PATH and $SHARE_DIR"
    run rm -f "$(path "$BIN_PATH")" "$(path "$UNIT_PATH")"
    # This script may itself live in SHARE_DIR: bash keeps reading it from its
    # open descriptor, so deleting it while running is safe on Linux.
    run rm -rf "$(path "$SHARE_DIR")"
    if command -v systemctl >/dev/null 2>&1; then
        run systemctl daemon-reload
        # Forget a failed state of the removed unit; unknown units are an error.
        run systemctl reset-failed "$SERVICE" 2>/dev/null || true
    fi
}

purge() {
    if [[ "$PURGE" == false ]]; then
        info "Kept $CONFIG_DIR and the '$SERVICE_USER' user (use --purge to remove them)"
        return
    fi
    info "Purging $CONFIG_DIR"
    run rm -rf "$(path "$CONFIG_DIR")"
    if getent passwd "$SERVICE_USER" >/dev/null; then
        info "Removing the '$SERVICE_USER' system user"
        run userdel "$SERVICE_USER"
    fi
    # userdel only removes the user's group when USERGROUPS_ENAB is set.
    if [[ "$DRY_RUN" == false ]] && getent group "$SERVICE_USER" >/dev/null; then
        run groupdel "$SERVICE_USER"
    fi
}

main() {
    parse_args "$@"
    check_privileges
    if [[ "$DRY_RUN" == true ]]; then
        info "Dry run: nothing will be modified"
    fi
    stop_service
    remove_files
    purge
    info "TerraRover uninstalled"
}

main "$@"
