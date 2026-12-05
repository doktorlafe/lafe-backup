#!/bin/sh
# Sestaví aktuální verzi a nainstaluje ji do ~/.local/bin.
# Spouštět jako `sh install.sh` (na síťovém disku soubory nemívají právo spouštění).
# `sh install.sh --system` navíc nainstaluje kopii patřící rootovi do /usr/local/bin, aby šlo `sudo lafe-backup`.
set -eu

if [ "$(id -u)" = 0 ] && [ -n "${SUDO_USER:-}" ]; then
    echo "chyba: nespouštějte přes sudo, program by skončil v /root/.local/bin." >&2
    echo "Použijte: sh install.sh --system   (sudo si vyžádá sám jen pro kopii do /usr/local/bin)" >&2
    exit 1
fi

cd "$(dirname "$0")"
bin_dir="$HOME/.local/bin"
# Mimo repo: na takovém disku by build skripty závislostí nešly spustit.
export CARGO_TARGET_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/lafe-backup-target"

if ! command -v cargo >/dev/null 2>&1; then
    if [ -x "$HOME/.cargo/bin/cargo" ]; then
        PATH="$HOME/.cargo/bin:$PATH"
    else
        echo "chyba: chybí cargo, nainstalujte Rust z https://rustup.rs" >&2
        exit 1
    fi
fi

cargo build --release --locked
install -Dm755 "$CARGO_TARGET_DIR/release/lafe-backup" "$bin_dir/lafe-backup"
echo
echo "nainstalováno: $bin_dir/lafe-backup"
if [ "${1:-}" = --system ]; then
    # Kopie patřící rootovi, ne odkaz: systémový timer ji spouští jako root,
    # takže ji nesmí jít změnit bez sudo.
    sudo rm -f /usr/local/bin/lafe-backup
    sudo install -o root -g root -m755 "$bin_dir/lafe-backup" /usr/local/bin/lafe-backup
    echo "kopie pro sudo: /usr/local/bin/lafe-backup (po každé úpravě znovu: sh install.sh --system)"
fi

case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) echo "pozor: $bin_dir není v PATH" ;;
esac
if [ "$(loginctl show-user "$USER" -p Linger --value 2>/dev/null)" != yes ]; then
    echo "pozor: bez 'sudo loginctl enable-linger $USER' běží automatické zálohy jen po dobu přihlášení"
fi
echo
"$bin_dir/lafe-backup" show
