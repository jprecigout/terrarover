#!/usr/bin/env bash
# Install or update TerraRover on a Raspberry Pi (docs/deploiement.md, ADR 0006).
#
# Runs as root on the Pi, from the extracted release archive produced by
# `scripts/package.sh` (this script, the binary, the systemd unit, the example
# configuration and VERSION sit in the same directory).
#
# Idempotent: running it again replaces the binary and the systemd unit, and
# never overwrites an existing configuration (the new example is installed
# next to it as `terrarover.toml.example`).
#
# Usage: sudo ./install.sh [--setup-interfaces] [--no-start] [--dry-run]
#
#   --setup-interfaces  enable I2C and SPI and disable the serial console
#                       (GPIO14, docs/materiel.md § 6) with `raspi-config
#                       nonint`; a reboot is then required, so the service is
#                       enabled but not started.
#   --no-start          install and enable the service without (re)starting it.
#   --dry-run           print every modifying action instead of running it.
#
# Environment variables, for tests only (scripts/test-install.sh):
#   TERRAROVER_ROOT       absolute prefix prepended to every file path
#                         (default: empty, i.e. the real system). User,
#                         group and systemd commands are still executed: tests
#                         put fake commands first in PATH. Refused unless the
#                         directory holds the `.terrarover-test-root` marker.
#   TERRAROVER_TEST_ARCH  replaces the output of `uname -m`, to simulate
#                         another machine (ignored without TERRAROVER_ROOT).

set -euo pipefail

readonly SERVICE=terrarover
readonly SERVICE_USER=terrarover
# Supplementary groups of the service user: /dev/i2c-1, /dev/gpiochip0,
# /dev/spidev0.0 and the camera. They must match `SupplementaryGroups=` in
# terrarover.service, otherwise systemd refuses to start the unit.
readonly DEVICE_GROUPS=(i2c gpio spi video)

# Installed paths, as seen on the Pi (without TERRAROVER_ROOT).
readonly BIN_PATH=/usr/local/bin/terrarover
readonly UNIT_PATH=/etc/systemd/system/terrarover.service
readonly CONFIG_DIR=/etc/terrarover
readonly CONFIG_PATH=/etc/terrarover/terrarover.toml
readonly SHARE_DIR=/usr/local/share/terrarover

# Device nodes required by the default configuration (docs/materiel.md).
readonly DEVICES=(/dev/i2c-1 /dev/spidev0.0 /dev/gpiochip0)

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
readonly SCRIPT_DIR

ROOT="${TERRAROVER_ROOT:-}"
# A trailing slash would produce `//etc/...`; "/" itself means the real system.
ROOT="${ROOT%/}"
readonly ROOT
# File that must exist in a non-empty TERRAROVER_ROOT (created by the tests).
readonly TEST_MARKER=.terrarover-test-root

DRY_RUN=false
NO_START=false
SETUP_INTERFACES=false
CONFIG_CREATED=false
WARNINGS=()

usage() {
    cat <<'EOF'
Usage: sudo ./install.sh [--setup-interfaces] [--no-start] [--dry-run]

Install or update TerraRover from this directory (see docs/deploiement.md).

  --setup-interfaces  enable I2C and SPI, disable the serial console (reboot required)
  --no-start          do not (re)start the service
  --dry-run           print the actions without performing them
  -h, --help          print this help
EOF
}

info() { printf '==> %s\n' "$*"; }

# Warnings are printed immediately and repeated at the end, because the
# `systemctl status` output printed last would otherwise hide them.
warn() {
    printf 'WARNING: %s\n' "$*" >&2
    WARNINGS+=("$*")
}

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
            --setup-interfaces) SETUP_INTERFACES=true ;;
            --no-start) NO_START=true ;;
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
        # A TERRAROVER_ROOT inherited by mistake (`sudo -E`, root shell) must
        # never divert a real installation: user and systemd commands would
        # still act on the real system. Only a fake root prepared by the tests
        # carries this marker.
        [[ -f "$ROOT/$TEST_MARKER" ]] ||
            die "TERRAROVER_ROOT is reserved for scripts/test-install.sh ($ROOT/$TEST_MARKER" \
                "is missing): unset it to install on this system"
        info "TEST MODE: files are installed under $ROOT"
    fi
    # Root is only needed when touching the real system; a dry run only reads.
    if [[ -z "$ROOT" && "$DRY_RUN" == false && "$(id -u)" != 0 ]]; then
        die "must run as root: sudo $0"
    fi
}

check_platform() {
    local arch
    arch="$(uname -m)"
    # The override is honoured in test mode only (validated TERRAROVER_ROOT).
    if [[ -n "$ROOT" && -n "${TERRAROVER_TEST_ARCH:-}" ]]; then
        arch="$TERRAROVER_TEST_ARCH"
    fi
    # The archive only holds an aarch64 binary (ADR 0006): a 32-bit Raspberry
    # Pi OS reports armv7l and could not execute it.
    if [[ "$arch" != aarch64 ]]; then
        die "unsupported architecture '$arch': a 64-bit Raspberry Pi OS (aarch64) is required"
    fi
    # Same test as sd_booted(3): this directory exists only when systemd is PID 1.
    if [[ ! -d "$(path /run/systemd/system)" ]] || ! command -v systemctl >/dev/null 2>&1; then
        die "systemd is not running: TerraRover is installed as a systemd service"
    fi
}

check_package() {
    local file
    for file in terrarover terrarover.service terrarover.example.toml VERSION uninstall.sh; do
        [[ -f "$SCRIPT_DIR/$file" ]] ||
            die "missing '$file' next to install.sh: run it from the extracted release archive"
    done
    info "Package: $(tr '\n' ' ' <"$SCRIPT_DIR/VERSION")"
}

ensure_user() {
    if getent passwd "$SERVICE_USER" >/dev/null; then
        info "System user '$SERVICE_USER' already exists"
    else
        info "Creating system user '$SERVICE_USER'"
        # --user-group: the unit runs with `Group=terrarover`.
        run useradd --system --user-group --no-create-home --home-dir /nonexistent \
            --shell /usr/sbin/nologin "$SERVICE_USER"
    fi

    local group present=()
    for group in "${DEVICE_GROUPS[@]}"; do
        if getent group "$group" >/dev/null; then
            present+=("$group")
        else
            # Not created here: the group is normally created by Raspberry Pi
            # OS together with the udev rules granting it access to the
            # device; a group of our own would not have that access.
            warn "group '$group' does not exist: systemd will refuse to start the service" \
                "(SupplementaryGroups=); is this Raspberry Pi OS?"
        fi
    done
    if ((${#present[@]} > 0)); then
        local joined
        joined="$(IFS=,; printf '%s' "${present[*]}")"
        info "Adding '$SERVICE_USER' to groups: $joined"
        # --append keeps any group added by hand; re-running is harmless.
        run usermod --append --groups "$joined" "$SERVICE_USER"
    fi
}

setup_interfaces() {
    local raspi_config
    raspi_config="$(command -v raspi-config || true)"
    [[ -n "$raspi_config" ]] ||
        die "raspi-config not found: enable I2C/SPI and disable the serial console by hand" \
            "(docs/materiel.md § 9)"

    # `raspi-config nonint`: 0 means "enable", 1 means "disable".
    info "Enabling I2C and SPI, disabling the serial console (GPIO14/15)"
    run raspi-config nonint do_i2c 0
    run raspi-config nonint do_spi 0
    # Bookworm splits the serial setting into console and hardware UART; older
    # releases only have `do_serial`, whose "1" disables both. The UART must be
    # off: the Pi would otherwise drive GPIO14 against the left IR sensor.
    if grep -q do_serial_cons "$raspi_config"; then
        run raspi-config nonint do_serial_cons 1
        run raspi-config nonint do_serial_hw 1
    else
        run raspi-config nonint do_serial 1
    fi
    warn "interfaces changed: reboot the Pi (sudo reboot); the service starts at boot"
}

check_interfaces() {
    local device
    for device in "${DEVICES[@]}"; do
        if [[ ! -e "$(path "$device")" ]]; then
            warn "$device is missing: enable I2C/SPI with 'sudo ./install.sh --setup-interfaces'" \
                "or raspi-config, then reboot (docs/materiel.md § 9)"
        fi
    done

    local cmdline
    cmdline="$(path /proc/cmdline)"
    # serial0/ttyS0 (mini UART) or ttyAMA0 (PL011) carry GPIO14/15 depending
    # on the model: any serial console conflicts with the IR line sensors.
    if [[ -r "$cmdline" ]] && grep -Eq 'console=(serial[01]|ttyS0|ttyAMA0)' "$cmdline"; then
        warn "a serial console is active (/proc/cmdline): it drives GPIO14 against the left" \
            "IR sensor; disable it with 'sudo ./install.sh --setup-interfaces' or raspi-config"
    fi
}

check_camera() {
    if ! command -v rpicam-vid >/dev/null 2>&1; then
        # Not installed automatically: the user chooses between rpicam-apps
        # and rpicam-apps-lite, or disables the camera (ADR 0005).
        warn "rpicam-vid not found: install it with 'sudo apt install rpicam-apps'" \
            "(or rpicam-apps-lite), or set hardware.camera.enabled = false"
    fi
}

# Replaces `dest` with `src` through a temporary file in the same directory
# and a rename, so that a reader never sees a half-written file.
install_file() {
    local mode="$1" src="$2" dest
    dest="$(path "$3")"
    run install -D -m "$mode" "$src" "$dest.new"
    run mv -f "$dest.new" "$dest"
}

stop_running_service() {
    # Keyed on the installed unit, not on `is-active`: that test is false for
    # "activating" (ExecStartPre, auto-restart after a crash) and
    # "deactivating", where a process may still drive the motors. Stopping an
    # inactive unit is a no-op. Stopping runs ExecStopPost (`terrarover stop`),
    # which cuts the motors with the old binary still in place; only then is
    # the binary replaced. A failed stop aborts the script (set -e) before any
    # file is touched.
    if [[ -e "$(path "$UNIT_PATH")" ]]; then
        info "Stopping the service before the update"
        run systemctl stop "$SERVICE"
    fi
}

install_files() {
    info "Installing $BIN_PATH"
    install_file 0755 "$SCRIPT_DIR/terrarover" "$BIN_PATH"
    install_file 0644 "$SCRIPT_DIR/VERSION" "$SHARE_DIR/VERSION"
    # Kept on the Pi: the extracted archive is usually deleted after install.
    install_file 0755 "$SCRIPT_DIR/uninstall.sh" "$SHARE_DIR/uninstall.sh"

    info "Installing $UNIT_PATH"
    install_file 0644 "$SCRIPT_DIR/terrarover.service" "$UNIT_PATH"

    run install -d -m 0755 "$(path "$CONFIG_DIR")"
    install_file 0644 "$SCRIPT_DIR/terrarover.example.toml" "$CONFIG_PATH.example"
    if [[ -e "$(path "$CONFIG_PATH")" ]]; then
        info "Keeping the existing configuration $CONFIG_PATH (new example: $CONFIG_PATH.example)"
    else
        info "Creating $CONFIG_PATH from the example"
        install_file 0644 "$SCRIPT_DIR/terrarover.example.toml" "$CONFIG_PATH"
        CONFIG_CREATED=true
    fi
    # A rover often loses power abruptly (battery pulled): flush the new
    # files before the service is (re)started, so that a power cut cannot
    # leave an empty binary or unit behind the renames.
    run sync
}

enable_service() {
    run systemctl daemon-reload
    run systemctl enable "$SERVICE"

    if [[ "$NO_START" == true ]]; then
        info "Service enabled, not started (--no-start): sudo systemctl start $SERVICE"
    elif [[ "$SETUP_INTERFACES" == true ]]; then
        info "Service enabled, not started: it starts after the reboot"
    elif [[ "$CONFIG_CREATED" == true ]]; then
        # First installation: the example configuration has not been reviewed
        # yet (hardware.board.pcb_version is board-specific), so the rover is
        # not brought up behind the user's back.
        # The unit is enabled, though: it starts at the next boot.
        warn "new configuration: check hardware.board.pcb_version (\"V1\" or \"V2\", printed on" \
            "the board) in $CONFIG_PATH, then: sudo systemctl start $SERVICE" \
            "(the service is enabled and also starts at the next boot)"
    else
        info "Starting the service"
        run systemctl restart "$SERVICE"
    fi
}

print_summary() {
    if [[ "$DRY_RUN" == false ]]; then
        # `status` exits non-zero for an inactive unit: this is informative only.
        systemctl --no-pager --lines=10 status "$SERVICE" || true
    fi
    info "Logs: journalctl -u $SERVICE -f"
    info "Uninstall: sudo $SHARE_DIR/uninstall.sh [--purge]"
    if ((${#WARNINGS[@]} > 0)); then
        printf '\n%d warning(s):\n' "${#WARNINGS[@]}" >&2
        printf '  - %s\n' "${WARNINGS[@]}" >&2
    fi
}

main() {
    parse_args "$@"
    check_privileges
    check_platform
    check_package
    if [[ "$DRY_RUN" == true ]]; then
        info "Dry run: nothing will be modified"
    fi

    ensure_user
    if [[ "$SETUP_INTERFACES" == true ]]; then
        setup_interfaces
    else
        check_interfaces
    fi
    check_camera

    stop_running_service
    install_files
    enable_service
    print_summary
}

main "$@"
