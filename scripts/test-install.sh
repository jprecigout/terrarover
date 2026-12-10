#!/usr/bin/env bash
# Tests of the installation scripts, runnable on any Linux PC without a
# Raspberry Pi, root or systemd (docs/deploiement.md § Tests).
#
# Usage: scripts/test-install.sh
#
# - `bash -n` and shellcheck on every script (shellcheck is skipped with a
#   warning when absent: `pip install shellcheck-py` or `apt install shellcheck`).
# - package.sh with a fake aarch64 ELF binary (`cross` is not needed).
# - install.sh / uninstall.sh with TERRAROVER_ROOT pointing to a temporary
#   directory and fake system commands (systemctl, useradd, raspi-config, …)
#   first in PATH; each fake logs its call to $FAKE_LOG.
# - deploy.sh end to end, with fake ssh/scp/sudo running the "remote" side
#   locally.
#
# Requires GNU coreutils/findutils (stat -c, find -printf) and cargo.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd -P)"
readonly SCRIPT_DIR REPO_ROOT

readonly SCRIPTS=(
    "$REPO_ROOT/scripts/build-pilot-web.sh"
    "$REPO_ROOT/scripts/package.sh"
    "$REPO_ROOT/scripts/deploy.sh"
    "$REPO_ROOT/scripts/test-install.sh"
    "$REPO_ROOT/deploy/install.sh"
    "$REPO_ROOT/deploy/uninstall.sh"
)

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf "$WORK"' EXIT

PASSED=0
FAILED=0
FAILED_NAMES=()

# --------------------------------------------------------------------------
# Assertions: each one exits the subshell of the current test on failure.
# --------------------------------------------------------------------------

fail() {
    printf '    FAIL: %s\n' "$*" >&2
    exit 1
}

assert_file() { [[ -f "$1" ]] || fail "missing file $1"; }
assert_no_path() { [[ ! -e "$1" ]] || fail "unexpected path $1"; }
assert_mode() {
    local mode
    mode="$(stat -c %a "$1")"
    [[ "$mode" == "$2" ]] || fail "$1: mode $mode, expected $2"
}
assert_contains() { grep -Fq -- "$2" "$1" || fail "$1 does not contain '$2'"; }
assert_not_contains() { ! grep -Fq -- "$2" "$1" || fail "$1 contains '$2'"; }
assert_same() { cmp -s "$1" "$2" || fail "$1 differs from $2"; }

# Runs one test function in a subshell, so that its environment and its
# failures stay local. `set -e` is re-enabled explicitly: it would be ignored
# if the subshell were run as an `if` condition.
run_test() {
    local name="$1"
    printf -- '- %s\n' "$name"
    set +e
    (
        set -e
        "$name"
    )
    local status=$?
    set -e
    if ((status == 0)); then
        PASSED=$((PASSED + 1))
    else
        FAILED=$((FAILED + 1))
        FAILED_NAMES+=("$name")
    fi
}

# --------------------------------------------------------------------------
# Fixtures
# --------------------------------------------------------------------------

# Writes a minimal ELF header (64-bit, little-endian, executable) with the
# given e_machine bytes (octal escapes), followed by a marker text so that two
# fake binaries can be told apart.
fake_elf() {
    local path="$1" machine="$2" marker="$3"
    {
        printf '\177ELF\002\001\001\000\000\000\000\000\000\000\000\000'
        printf '\002\000'
        printf '%b' "$machine"
        printf '\n%s\n' "$marker"
    } >"$path"
    chmod 0755 "$path"
}

# Creates the fake system commands. They log "<name> <args>" to $FAKE_LOG and
# keep their state (users, groups, active/enabled unit) in $FAKE_STATE.
make_fake_bin() {
    local bin="$WORK/fakebin"
    mkdir -p "$bin"

    cat >"$bin/systemctl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "systemctl $*" >>"$FAKE_LOG"
args=()
for arg in "$@"; do
    [[ "$arg" == --* ]] || args+=("$arg")
done
binary="$TERRAROVER_ROOT/usr/local/bin/terrarover"
case "${args[0]:-}" in
    is-active) [[ -f "$FAKE_STATE/active" ]] ;;
    is-enabled) [[ -f "$FAKE_STATE/enabled" ]] ;;
    # Records which binary is installed when the service stops, to check that
    # an update stops the service before replacing it.
    stop)
        # FAKE_STOP_FAIL=1: the stop fails, the service keeps running.
        [[ -z "${FAKE_STOP_FAIL:-}" ]] || exit 1
        if [[ -f "$binary" ]]; then
            echo "stop-with-binary $(tail -n 1 "$binary")" >>"$FAKE_LOG"
        fi
        rm -f "$FAKE_STATE/active"
        ;;
    start | restart) touch "$FAKE_STATE/active" ;;
    enable) touch "$FAKE_STATE/enabled" ;;
    disable) rm -f "$FAKE_STATE/enabled" ;;
    status) [[ -f "$FAKE_STATE/active" ]] || exit 3 ;;
esac
EOF

    cat >"$bin/getent" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
case "$1" in
    passwd) grep -qx -- "$2" "$FAKE_STATE/users" && echo "$2:x:999:999::/nonexistent:/usr/sbin/nologin" ;;
    group) grep -qx -- "$2" "$FAKE_STATE/groups" && echo "$2:x:999:" ;;
    *) exit 2 ;;
esac
EOF

    cat >"$bin/useradd" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "useradd $*" >>"$FAKE_LOG"
user="${*: -1}"
echo "$user" >>"$FAKE_STATE/users"
echo "$user" >>"$FAKE_STATE/groups"
EOF

    cat >"$bin/userdel" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "userdel $*" >>"$FAKE_LOG"
for db in users groups; do
    grep -vx -- "$1" "$FAKE_STATE/$db" >"$FAKE_STATE/$db.new" || true
    mv "$FAKE_STATE/$db.new" "$FAKE_STATE/$db"
done
EOF

    # Bookworm raspi-config: the script mentions do_serial_cons. The old
    # variant (FAKE_OLD_RASPI_CONFIG=1) is a separate file chosen by PATH.
    cat >"$bin/raspi-config" <<'EOF'
#!/usr/bin/env bash
# Fake raspi-config supporting do_serial_cons and do_serial_hw.
echo "raspi-config $*" >>"$FAKE_LOG"
EOF
    mkdir -p "$WORK/oldraspi"
    cat >"$WORK/oldraspi/raspi-config" <<'EOF'
#!/usr/bin/env bash
echo "raspi-config $*" >>"$FAKE_LOG"
EOF

    # Log-only fakes: the command name is taken from the file name.
    cat >"$bin/usermod" <<'EOF'
#!/usr/bin/env bash
echo "$(basename "$0") $*" >>"$FAKE_LOG"
EOF
    cp "$bin/usermod" "$bin/groupdel"
    cat >"$bin/rpicam-vid" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
    # `id -u`: root unless FAKE_UID says otherwise.
    cat >"$bin/id" <<'EOF'
#!/usr/bin/env bash
echo "${FAKE_UID:-0}"
EOF

    # deploy.sh: scp copies "host:" to the fake remote home; ssh runs the
    # remote command locally there; sudo just runs its command.
    cat >"$bin/scp" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "scp $*" >>"$FAKE_LOG"
files=()
for arg in "$@"; do
    case "$arg" in
        -q | --) ;;
        *:) dest="$FAKE_REMOTE_HOME" ;;
        *) files+=("$arg") ;;
    esac
done
cp -- "${files[@]}" "$dest/"
EOF
    cat >"$bin/ssh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "ssh $1 $2 $3" >>"$FAKE_LOG"
shift 3 # -t -- host
HOME="$FAKE_REMOTE_HOME" sh -c "$1"
EOF
    cat >"$bin/sudo" <<'EOF'
#!/usr/bin/env bash
echo "sudo $*" >>"$FAKE_LOG"
exec "$@"
EOF

    chmod 0755 "$bin"/* "$WORK/oldraspi/raspi-config"
    FAKE_BIN="$bin"
}

# Fresh fake Pi for one test: root filesystem, fake command state and log.
# Exported variables only live in the subshell of the test. The directory name
# holds a space, so that every test also checks the quoting of the paths.
setup_pi() {
    local dir
    dir="$(mktemp -d "$WORK/fake pi.XXXXXX")"
    export TERRAROVER_ROOT="$dir/root"
    export FAKE_STATE="$dir/state"
    export FAKE_LOG="$dir/log"
    export TERRAROVER_TEST_ARCH=aarch64
    export PATH="$FAKE_BIN:$PATH"
    mkdir -p "$TERRAROVER_ROOT/run/systemd/system" "$TERRAROVER_ROOT/dev" \
        "$TERRAROVER_ROOT/proc" "$FAKE_STATE"
    # Without this marker, install.sh and uninstall.sh refuse TERRAROVER_ROOT.
    touch "$TERRAROVER_ROOT/.terrarover-test-root"
    touch "$TERRAROVER_ROOT/dev/i2c-1" "$TERRAROVER_ROOT/dev/spidev0.0" \
        "$TERRAROVER_ROOT/dev/gpiochip0" "$FAKE_LOG" "$FAKE_STATE/users"
    printf '%s\n' i2c gpio spi video >"$FAKE_STATE/groups"
    echo 'console=tty1 root=PARTUUID=0-02 rootfstype=ext4 rootwait' \
        >"$TERRAROVER_ROOT/proc/cmdline"
    OUT="$dir/out"
}

# Lists every path of the fake root with its mode and content hash.
snapshot() {
    (
        cd "$TERRAROVER_ROOT"
        find . -printf '%p %m %y\n' | sort
        find . -type f -exec sha256sum {} + | sort
    )
}

# Packs an archive from a fake binary and extracts it in a new directory;
# prints that directory.
make_package() {
    local marker="$1" dir
    # A space in the path checks the quoting of package.sh and install.sh.
    dir="$(mktemp -d "$WORK/pkg dir.XXXXXX")"
    fake_elf "$dir/terrarover" '\267\000' "$marker"
    local archive
    archive="$("$REPO_ROOT/scripts/package.sh" --binary "$dir/terrarover" \
        --output-dir "$dir/dist" 2>/dev/null)"
    tar -xzf "$archive" -C "$dir"
    printf '%s/%s' "$dir" "$(basename "$archive" .tar.gz)"
}

install_sh() { bash "$PKG_V1/install.sh" "$@" >"$OUT" 2>&1; }
uninstall_sh() { bash "$PKG_V1/uninstall.sh" "$@" >"$OUT" 2>&1; }

# --------------------------------------------------------------------------
# Static checks
# --------------------------------------------------------------------------

test_syntax() {
    local script
    for script in "${SCRIPTS[@]}"; do
        bash -n "$script" || fail "syntax error in $script"
        [[ -x "$script" ]] || fail "$script is not executable"
    done
}

test_shellcheck() {
    if ! command -v shellcheck >/dev/null 2>&1; then
        printf '    SKIPPED: shellcheck not installed (pip install shellcheck-py)\n' >&2
        return
    fi
    shellcheck --shell=bash --severity=style "${SCRIPTS[@]}" || fail "shellcheck reported issues"
}

# --------------------------------------------------------------------------
# package.sh
# --------------------------------------------------------------------------

test_package_contents() {
    local dist="$WORK/dist-contents" version archive
    fake_elf "$WORK/bin-contents" '\267\000' fake-1
    archive="$("$REPO_ROOT/scripts/package.sh" --binary "$WORK/bin-contents" \
        --output-dir "$dist" 2>/dev/null)"
    version="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$REPO_ROOT/Cargo.toml" | head -n 1)"
    local name="terrarover-$version-aarch64"

    [[ "$archive" == "$dist/$name.tar.gz" ]] || fail "unexpected archive path $archive"
    (cd "$dist" && sha256sum -c --quiet "$name.tar.gz.sha256") || fail "bad SHA-256 sum"

    tar -tzf "$archive" | sort >"$WORK/listing"
    printf '%s\n' "$name/" "$name/VERSION" "$name/install.sh" "$name/terrarover" \
        "$name/terrarover.example.toml" "$name/terrarover.service" "$name/uninstall.sh" |
        sort >"$WORK/expected"
    assert_same "$WORK/listing" "$WORK/expected"

    mkdir -p "$WORK/extract"
    tar -xzf "$archive" -C "$WORK/extract"
    local dir="$WORK/extract/$name"
    assert_mode "$dir/terrarover" 755
    assert_mode "$dir/install.sh" 755
    assert_mode "$dir/terrarover.service" 644
    assert_same "$dir/terrarover" "$WORK/bin-contents"
    assert_same "$dir/terrarover.service" "$REPO_ROOT/deploy/terrarover.service"
    assert_same "$dir/terrarover.example.toml" "$REPO_ROOT/config/terrarover.example.toml"
    assert_contains "$dir/VERSION" "version=$version"
    assert_contains "$dir/VERSION" "commit=$(git -C "$REPO_ROOT" rev-parse --short=12 HEAD)"
    assert_contains "$dir/VERSION" "target=aarch64-unknown-linux-gnu"
    assert_contains "$dir/VERSION" "built=reused"
}

test_package_no_build_uses_target_dir() {
    export CARGO_TARGET_DIR="$WORK/cargo-target"
    mkdir -p "$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release"
    fake_elf "$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release/terrarover" '\267\000' no-build
    local archive
    archive="$("$REPO_ROOT/scripts/package.sh" --no-build --output-dir "$WORK/dist-nb" 2>/dev/null)"
    tar -xzf "$archive" -C "$WORK/dist-nb"
    assert_contains "$WORK/dist-nb/$(basename "$archive" .tar.gz)/terrarover" no-build
}

test_package_rejects_host_binary() {
    # e_machine 0x3e: x86-64.
    fake_elf "$WORK/bin-x86" '\076\000' x86
    if "$REPO_ROOT/scripts/package.sh" --binary "$WORK/bin-x86" --output-dir "$WORK/dist-x86" \
        >"$WORK/out-x86" 2>&1; then
        fail "an x86-64 binary was packed"
    fi
    assert_contains "$WORK/out-x86" "is not an aarch64 Linux executable"
    assert_no_path "$WORK/dist-x86"
}

# --------------------------------------------------------------------------
# install.sh
# --------------------------------------------------------------------------

test_first_install() {
    setup_pi
    install_sh || fail "install failed: $(cat "$OUT")"
    local r="$TERRAROVER_ROOT"
    assert_file "$r/usr/local/bin/terrarover"
    assert_mode "$r/usr/local/bin/terrarover" 755
    assert_same "$r/usr/local/bin/terrarover" "$PKG_V1/terrarover"
    assert_file "$r/etc/systemd/system/terrarover.service"
    assert_mode "$r/etc/systemd/system/terrarover.service" 644
    assert_same "$r/etc/terrarover/terrarover.toml" "$REPO_ROOT/config/terrarover.example.toml"
    assert_mode "$r/etc/terrarover/terrarover.toml" 644
    assert_file "$r/etc/terrarover/terrarover.toml.example"
    assert_file "$r/usr/local/share/terrarover/VERSION"
    assert_mode "$r/usr/local/share/terrarover/uninstall.sh" 755
    assert_no_path "$r/usr/local/bin/terrarover.new"

    assert_contains "$FAKE_LOG" "useradd --system --user-group --no-create-home"
    assert_contains "$FAKE_LOG" "--shell /usr/sbin/nologin terrarover"
    assert_contains "$FAKE_LOG" "usermod --append --groups i2c,gpio,spi,video terrarover"
    assert_contains "$FAKE_LOG" "systemctl daemon-reload"
    assert_contains "$FAKE_LOG" "systemctl enable terrarover"
    # Fresh configuration: not started before the user has reviewed it.
    assert_not_contains "$FAKE_LOG" "systemctl restart"
    assert_contains "$OUT" "check hardware.board.pcb_version"
    assert_contains "$OUT" "journalctl -u terrarover -f"
    assert_not_contains "$OUT" "WARNING: /dev/"
    assert_not_contains "$OUT" "rpicam-vid not found"
}

test_reinstall_keeps_config_and_stops_first() {
    setup_pi
    install_sh || fail "first install failed: $(cat "$OUT")"
    local config="$TERRAROVER_ROOT/etc/terrarover/terrarover.toml"
    printf '[hardware.board]\npcb_version = "V2"\n' >"$config"
    cp "$config" "$WORK/config-before"

    # Second run: existing configuration, the service gets started.
    install_sh || fail "second install failed: $(cat "$OUT")"
    assert_same "$config" "$WORK/config-before"
    assert_contains "$OUT" "Keeping the existing configuration"
    assert_contains "$FAKE_LOG" "systemctl restart terrarover"
    [[ "$(grep -c '^useradd' "$FAKE_LOG")" == 1 ]] || fail "user created twice"

    # Third run, service active, new binary: stopped with the old binary.
    : >"$FAKE_LOG"
    bash "$PKG_V2/install.sh" >"$OUT" 2>&1 || fail "update failed: $(cat "$OUT")"
    assert_contains "$FAKE_LOG" "stop-with-binary fake-v1"
    assert_same "$TERRAROVER_ROOT/usr/local/bin/terrarover" "$PKG_V2/terrarover"
    assert_same "$config" "$WORK/config-before"
    assert_contains "$FAKE_LOG" "systemctl restart terrarover"
}

test_update_stops_inactive_service() {
    setup_pi
    install_sh || fail "first install failed"
    # Installed but not active (e.g. "activating" in an auto-restart loop,
    # which `is-active` reports as inactive): stopped all the same.
    rm -f "$FAKE_STATE/active"
    : >"$FAKE_LOG"
    bash "$PKG_V2/install.sh" --no-start >"$OUT" 2>&1 || fail "update failed: $(cat "$OUT")"
    assert_contains "$FAKE_LOG" "stop-with-binary fake-v1"
}

test_update_aborts_when_stop_fails() {
    setup_pi
    install_sh || fail "first install failed"
    if FAKE_STOP_FAIL=1 bash "$PKG_V2/install.sh" >"$OUT" 2>&1; then
        fail "update went on after a failed stop"
    fi
    # The old binary stays: ExecStopPost still needs it to cut the motors.
    assert_same "$TERRAROVER_ROOT/usr/local/bin/terrarover" "$PKG_V1/terrarover"
}

test_no_start() {
    setup_pi
    install_sh || fail "first install failed"
    install_sh --no-start || fail "install --no-start failed"
    assert_not_contains "$FAKE_LOG" "systemctl restart"
    assert_contains "$OUT" "not started (--no-start)"
}

test_dry_run_changes_nothing() {
    setup_pi
    snapshot >"$WORK/before-fresh"
    install_sh --dry-run || fail "dry run failed: $(cat "$OUT")"
    snapshot >"$WORK/after-fresh"
    assert_same "$WORK/before-fresh" "$WORK/after-fresh"
    assert_contains "$OUT" "[dry-run] useradd"
    assert_contains "$OUT" "[dry-run] systemctl enable terrarover"
    assert_not_contains "$FAKE_LOG" "useradd"
    assert_not_contains "$FAKE_LOG" "usermod"

    # Dry run over an existing, running installation.
    install_sh || fail "install failed"
    install_sh || fail "second install failed"
    : >"$FAKE_LOG"
    snapshot >"$WORK/before"
    bash "$PKG_V2/install.sh" --dry-run --setup-interfaces >"$OUT" 2>&1 || fail "dry run failed"
    snapshot >"$WORK/after"
    assert_same "$WORK/before" "$WORK/after"
    assert_contains "$OUT" "[dry-run] systemctl stop terrarover"
    assert_contains "$OUT" "[dry-run] raspi-config nonint do_i2c 0"
    # Only read-only commands reached the fakes.
    if grep -Ev '^systemctl (is-active|is-enabled)' "$FAKE_LOG"; then
        fail "modifying commands ran during a dry run"
    fi
}

test_wrong_architecture_refused() {
    setup_pi
    snapshot >"$WORK/before-arch"
    if TERRAROVER_TEST_ARCH=armv7l install_sh; then
        fail "installed on armv7l"
    fi
    assert_contains "$OUT" "unsupported architecture 'armv7l'"
    snapshot >"$WORK/after-arch"
    assert_same "$WORK/before-arch" "$WORK/after-arch"
    [[ ! -s "$FAKE_LOG" ]] || fail "commands ran: $(cat "$FAKE_LOG")"
}

test_without_systemd_refused() {
    setup_pi
    rm -r "$TERRAROVER_ROOT/run/systemd"
    if install_sh; then
        fail "installed without systemd"
    fi
    assert_contains "$OUT" "systemd is not running"
}

# PATH holding the fake commands and the read-only tools install.sh needs to
# reach its checks, but no tool able to write a file (install, mv, rm, sync):
# a test pointed at the real system cannot modify it even if the script under
# test had a bug.
read_only_path() {
    local bin="$WORK/read-only-bin" cmd
    mkdir -p "$bin"
    for cmd in "$FAKE_BIN"/*; do
        ln -sf "$cmd" "$bin/"
    done
    for cmd in bash env dirname cat tr grep uname; do
        ln -sf "$(command -v "$cmd")" "$bin/"
    done
    printf '%s' "$bin"
}

test_non_root_refused() {
    setup_pi
    # Real system paths, but the fake `id` reports a regular user: the script
    # must stop before touching anything.
    if TERRAROVER_ROOT="" FAKE_UID=1000 PATH="$(read_only_path)" install_sh; then
        fail "ran without root"
    fi
    assert_contains "$OUT" "must run as root"
    if TERRAROVER_ROOT="" FAKE_UID=1000 PATH="$(read_only_path)" uninstall_sh; then
        fail "uninstall ran without root"
    fi
    assert_contains "$OUT" "must run as root"
    [[ ! -s "$FAKE_LOG" ]] || fail "commands ran: $(cat "$FAKE_LOG")"
}

test_root_without_marker_refused() {
    setup_pi
    # A TERRAROVER_ROOT inherited by mistake (e.g. `sudo -E`) points to a
    # directory that was not prepared by the tests.
    local stray="$WORK/stray root"
    mkdir -p "$stray"
    if TERRAROVER_ROOT="$stray" PATH="$(read_only_path)" install_sh; then
        fail "installed into an unmarked TERRAROVER_ROOT"
    fi
    assert_contains "$OUT" "TERRAROVER_ROOT is reserved for scripts/test-install.sh"
    if TERRAROVER_ROOT="$stray" PATH="$(read_only_path)" uninstall_sh; then
        fail "uninstalled from an unmarked TERRAROVER_ROOT"
    fi
    assert_contains "$OUT" "TERRAROVER_ROOT is reserved for scripts/test-install.sh"
    [[ -z "$(ls -A "$stray")" ]] || fail "files written into $stray"
    [[ ! -s "$FAKE_LOG" ]] || fail "commands ran: $(cat "$FAKE_LOG")"
}

test_missing_group_warns() {
    setup_pi
    printf '%s\n' i2c gpio video >"$FAKE_STATE/groups"
    install_sh || fail "install failed: $(cat "$OUT")"
    assert_contains "$OUT" "group 'spi' does not exist"
    assert_contains "$FAKE_LOG" "usermod --append --groups i2c,gpio,video terrarover"
    assert_not_contains "$FAKE_LOG" "groupadd"
}

test_interface_checks_warn() {
    setup_pi
    rm "$TERRAROVER_ROOT/dev/i2c-1"
    echo 'console=serial0,115200 console=tty1 root=PARTUUID=0-02' \
        >"$TERRAROVER_ROOT/proc/cmdline"
    install_sh || fail "install failed: $(cat "$OUT")"
    assert_contains "$OUT" "WARNING: /dev/i2c-1 is missing"
    assert_not_contains "$OUT" "WARNING: /dev/spidev0.0"
    assert_contains "$OUT" "a serial console is active"
    assert_not_contains "$FAKE_LOG" "raspi-config"
}

test_rpicam_missing_warns() {
    setup_pi
    # PATH without the fake rpicam-vid (and without the real system dirs,
    # which might hold a real one): only the tools the script needs.
    local bin="$WORK/no-rpicam"
    mkdir -p "$bin"
    local cmd
    for cmd in "$FAKE_BIN"/*; do
        [[ "$(basename "$cmd")" == rpicam-vid ]] || ln -sf "$cmd" "$bin/"
    done
    for cmd in bash env install mv grep tr dirname cat touch rm tail sync uname; do
        ln -sf "$(command -v "$cmd")" "$bin/"
    done
    PATH="$bin" install_sh || fail "install failed: $(cat "$OUT")"
    assert_contains "$OUT" "rpicam-vid not found: install it with 'sudo apt install rpicam-apps'"
    assert_not_contains "$FAKE_LOG" "apt"
}

test_setup_interfaces() {
    setup_pi
    install_sh || fail "first install failed"
    install_sh --setup-interfaces || fail "install failed: $(cat "$OUT")"
    assert_contains "$FAKE_LOG" "raspi-config nonint do_i2c 0"
    assert_contains "$FAKE_LOG" "raspi-config nonint do_spi 0"
    assert_contains "$FAKE_LOG" "raspi-config nonint do_serial_cons 1"
    assert_contains "$FAKE_LOG" "raspi-config nonint do_serial_hw 1"
    assert_contains "$OUT" "reboot the Pi"
    assert_not_contains "$FAKE_LOG" "systemctl restart"
}

test_setup_interfaces_old_raspi_config() {
    setup_pi
    PATH="$WORK/oldraspi:$PATH" install_sh --setup-interfaces || fail "install failed"
    assert_contains "$FAKE_LOG" "raspi-config nonint do_serial 1"
    assert_not_contains "$FAKE_LOG" "do_serial_cons"
}

# --------------------------------------------------------------------------
# uninstall.sh
# --------------------------------------------------------------------------

test_uninstall_keeps_config() {
    setup_pi
    install_sh || fail "install failed"
    install_sh || fail "second install failed"
    : >"$FAKE_LOG"
    # The copy installed on the Pi, as documented.
    bash "$TERRAROVER_ROOT/usr/local/share/terrarover/uninstall.sh" >"$OUT" 2>&1 ||
        fail "uninstall failed: $(cat "$OUT")"
    local r="$TERRAROVER_ROOT"
    assert_no_path "$r/usr/local/bin/terrarover"
    assert_no_path "$r/etc/systemd/system/terrarover.service"
    assert_no_path "$r/usr/local/share/terrarover"
    assert_file "$r/etc/terrarover/terrarover.toml"
    # Stopped while the binary was there (ExecStopPost cuts the motors).
    assert_contains "$FAKE_LOG" "stop-with-binary fake-v1"
    assert_contains "$FAKE_LOG" "systemctl disable terrarover"
    assert_contains "$FAKE_LOG" "systemctl daemon-reload"
    assert_not_contains "$FAKE_LOG" "userdel"
    assert_contains "$OUT" "use --purge"
}

test_uninstall_purge() {
    setup_pi
    install_sh || fail "install failed"
    uninstall_sh --purge || fail "uninstall failed: $(cat "$OUT")"
    assert_no_path "$TERRAROVER_ROOT/etc/terrarover"
    assert_no_path "$TERRAROVER_ROOT/usr/local/bin/terrarover"
    assert_contains "$FAKE_LOG" "userdel terrarover"
    assert_not_contains "$FAKE_STATE/users" terrarover

    # Second run on a clean system: nothing to do, no error.
    uninstall_sh --purge || fail "second uninstall failed: $(cat "$OUT")"
    assert_contains "$OUT" "nothing to stop"
}

test_uninstall_stop_failure_keeps_binary() {
    setup_pi
    install_sh || fail "install failed"
    if FAKE_STOP_FAIL=1 uninstall_sh --purge; then
        fail "uninstall went on after a failed stop"
    fi
    assert_contains "$OUT" "nothing removed"
    assert_file "$TERRAROVER_ROOT/usr/local/bin/terrarover"
    assert_file "$TERRAROVER_ROOT/etc/systemd/system/terrarover.service"
    assert_file "$TERRAROVER_ROOT/etc/terrarover/terrarover.toml"
    assert_not_contains "$FAKE_LOG" "userdel"
}

test_uninstall_dry_run() {
    setup_pi
    install_sh || fail "install failed"
    : >"$FAKE_LOG"
    snapshot >"$WORK/before-un"
    uninstall_sh --purge --dry-run || fail "dry run failed: $(cat "$OUT")"
    snapshot >"$WORK/after-un"
    assert_same "$WORK/before-un" "$WORK/after-un"
    assert_contains "$OUT" "[dry-run] userdel terrarover"
    [[ ! -s "$FAKE_LOG" ]] || fail "commands ran: $(cat "$FAKE_LOG")"
}

# --------------------------------------------------------------------------
# deploy.sh
# --------------------------------------------------------------------------

test_deploy_end_to_end() {
    setup_pi
    export FAKE_REMOTE_HOME="$WORK/remote-home"
    mkdir -p "$FAKE_REMOTE_HOME"
    fake_elf "$WORK/bin-deploy" '\267\000' deployed
    "$REPO_ROOT/scripts/deploy.sh" --binary "$WORK/bin-deploy" --output-dir "$WORK/dist-deploy" \
        --no-start pi@rover.local >"$OUT" 2>&1 || fail "deploy failed: $(cat "$OUT")"
    assert_contains "$FAKE_LOG" "ssh -t -- pi@rover.local"
    assert_contains "$FAKE_LOG" "pi@rover.local:"
    assert_contains "$OUT" ": OK" # sha256sum -c
    assert_contains "$FAKE_LOG" "/install.sh --no-start"
    assert_contains "$TERRAROVER_ROOT/usr/local/bin/terrarover" deployed
    # The remote temporary directory and the copied files are gone.
    [[ -z "$(ls -A "$FAKE_REMOTE_HOME")" ]] || fail "files left in the remote home"
}

test_deploy_detects_corruption() {
    setup_pi
    export FAKE_REMOTE_HOME="$WORK/remote-home-bad"
    mkdir -p "$FAKE_REMOTE_HOME"
    fake_elf "$WORK/bin-bad" '\267\000' corrupted
    local dist="$WORK/dist-bad"
    # A sum that does not match the archive, as after a truncated copy.
    "$REPO_ROOT/scripts/package.sh" --binary "$WORK/bin-bad" --output-dir "$dist" >/dev/null 2>&1
    local sums=("$dist"/*.sha256)
    local archives=("$dist"/*.tar.gz)
    printf '%064d  %s\n' 0 "$(basename "${archives[0]}")" >"${sums[0]}"
    # deploy.sh repacks: point it at a wrapper that keeps the corrupted sum.
    local wrapper="$WORK/wrapped-scripts"
    mkdir -p "$wrapper"
    cp "$REPO_ROOT/scripts/deploy.sh" "$wrapper/deploy.sh"
    printf '#!/usr/bin/env bash\nls %q/*.tar.gz\n' "$dist" >"$wrapper/package.sh"
    chmod 0755 "$wrapper/package.sh"
    if "$wrapper/deploy.sh" pi@rover.local >"$OUT" 2>&1; then
        fail "a corrupted archive was installed"
    fi
    assert_contains "$OUT" "FAILED"
    assert_not_contains "$FAKE_LOG" "sudo"
    assert_no_path "$TERRAROVER_ROOT/usr/local/bin/terrarover"
}

# --------------------------------------------------------------------------

main() {
    make_fake_bin
    PKG_V1="$(make_package fake-v1)"
    PKG_V2="$(make_package fake-v2)"

    local test
    for test in test_syntax test_shellcheck \
        test_package_contents test_package_no_build_uses_target_dir \
        test_package_rejects_host_binary \
        test_first_install test_reinstall_keeps_config_and_stops_first \
        test_update_stops_inactive_service test_update_aborts_when_stop_fails test_no_start \
        test_dry_run_changes_nothing test_wrong_architecture_refused \
        test_without_systemd_refused test_non_root_refused test_root_without_marker_refused \
        test_missing_group_warns \
        test_interface_checks_warn test_rpicam_missing_warns test_setup_interfaces \
        test_setup_interfaces_old_raspi_config \
        test_uninstall_keeps_config test_uninstall_purge test_uninstall_stop_failure_keeps_binary \
        test_uninstall_dry_run \
        test_deploy_end_to_end test_deploy_detects_corruption; do
        run_test "$test"
    done

    printf '\n%d passed, %d failed\n' "$PASSED" "$FAILED"
    if ((FAILED > 0)); then
        printf 'Failed: %s\n' "${FAILED_NAMES[*]}" >&2
        exit 1
    fi
}

main "$@"
