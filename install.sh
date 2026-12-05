#!/bin/sh
# Builds the current version and installs it to ~/.local/bin.
# Run as `sh install.sh` (files on a network drive often lack the execute bit).
# `sh install.sh --system` also installs a root-owned copy to /usr/local/bin for `sudo lafe-backup`.
set -eu

if [ "$(id -u)" = 0 ] && [ -n "${SUDO_USER:-}" ]; then
    echo "error: do not run this through sudo, the program would end up in /root/.local/bin." >&2
    echo "Use: sh install.sh --system   (it asks for sudo itself, only for the copy in /usr/local/bin)" >&2
    exit 1
fi

cd "$(dirname "$0")"
bin_dir="$HOME/.local/bin"
# Outside the repo: build scripts of dependencies could not run from such a drive.
export CARGO_TARGET_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/lafe-backup-target"

if ! command -v cargo >/dev/null 2>&1; then
    if [ -x "$HOME/.cargo/bin/cargo" ]; then
        PATH="$HOME/.cargo/bin:$PATH"
    else
        echo "error: cargo is missing, install Rust from https://rustup.rs" >&2
        exit 1
    fi
fi

cargo build --release --locked
install -Dm755 "$CARGO_TARGET_DIR/release/lafe-backup" "$bin_dir/lafe-backup"
echo
echo "installed: $bin_dir/lafe-backup"
if [ "${1:-}" = --system ]; then
    # A root-owned copy, not a link: the system timer runs it as root,
    # so it must not be changeable without sudo.
    sudo rm -f /usr/local/bin/lafe-backup
    sudo install -o root -g root -m755 "$bin_dir/lafe-backup" /usr/local/bin/lafe-backup
    echo "copy for sudo: /usr/local/bin/lafe-backup (after every update run sh install.sh --system again)"
fi

case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) echo "note: $bin_dir is not in PATH" ;;
esac
if [ "$(loginctl show-user "$USER" -p Linger --value 2>/dev/null)" != yes ]; then
    echo "note: without 'sudo loginctl enable-linger $USER' automatic backups only run while you are logged in"
fi
echo
"$bin_dir/lafe-backup" show
