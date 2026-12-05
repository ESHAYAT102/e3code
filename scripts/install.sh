#!/bin/sh
# Builds e3code and installs it to ~/.local/bin (or $XDG_BIN_HOME).
set -eu

repo=${E3CODE_REPO:-https://get.eshayat.com/e3code.git}
install_dir=${XDG_BIN_HOME:-$HOME/.local/bin}
minimum_minor=88 # Rust 1.88, for edition 2024 with let chains

say() { printf '%s\n' "$*"; }
die() { printf 'e3code: %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

# Asks on the terminal, which also works when the script arrives through a pipe.
confirm() {
    (: </dev/tty) 2>/dev/null || die "$1 Run this in a terminal to be asked."
    printf '%s [Y/n] ' "$1" >/dev/tty
    read -r answer </dev/tty
    case $answer in "" | y | Y | yes | YES) return 0 ;; *) return 1 ;; esac
}

as_root() {
    if [ "$(id -u)" -eq 0 ]; then "$@"
    elif have sudo; then sudo "$@"
    else die "Need root to run: $*"
    fi
}

# Installs the system tools that are missing: git and a C compiler.
install_packages() {
    if have pacman; then as_root pacman -S --needed --noconfirm git base-devel
    elif have apt-get; then as_root apt-get update && as_root apt-get install -y git build-essential
    elif have dnf; then as_root dnf install -y git gcc
    elif have yum; then as_root yum install -y git gcc
    elif have zypper; then as_root zypper install -y git gcc
    elif have apk; then as_root apk add git build-base
    elif have xbps-install; then as_root xbps-install -Sy git base-devel
    elif have brew; then brew install git
    else die "No supported package manager found. Install git and a C compiler, then retry."
    fi
}

rust_is_recent() {
    have cargo || return 1
    minor=$(cargo --version 2>/dev/null | sed -n 's/^cargo 1\.\([0-9]*\).*/\1/p')
    [ -n "$minor" ] && [ "$minor" -ge "$minimum_minor" ]
}

case $(uname -s) in
    Linux | Darwin) ;;
    *) die "Only Linux and macOS are supported." ;;
esac

# A checkout builds itself; a piped script clones.
source_dir=
case $0 in
    */install.sh)
        root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
        [ -f "$root/crates/tui/Cargo.toml" ] && source_dir=$root
        ;;
esac

if ! have cc || { [ -z "$source_dir" ] && ! have git; }; then
    confirm "git or a C compiler is missing. Install them?" || die "Cancelled."
    install_packages
fi

# rustup may be installed without being on PATH yet.
[ -d "$HOME/.cargo/bin" ] && PATH=$HOME/.cargo/bin:$PATH
if ! rust_is_recent; then
    have curl || die "Install curl, or Rust 1.$minimum_minor or newer, then retry."
    confirm "Rust 1.$minimum_minor or newer is needed. Install it with rustup?" || die "Cancelled."
    if have rustup; then
        rustup toolchain install stable
        rustup default stable
    else
        curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal
        PATH=$HOME/.cargo/bin:$PATH
    fi
    rust_is_recent || die "Rust is still older than 1.$minimum_minor."
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT TERM

if [ -z "$source_dir" ]; then
    say "Cloning $repo"
    git clone --depth 1 "$repo" "$work/source"
    source_dir=$work/source
fi

say "Building e3code (the first build takes a few minutes)"
target=${CARGO_TARGET_DIR:-$work/target}
revision=
if [ -e "$source_dir/.git" ] && have git &&
    changes=$(git -C "$source_dir" status --porcelain) && [ -z "$changes" ]; then
    revision=$(git -C "$source_dir" rev-parse HEAD)
fi
E3CODE_BUILD_REVISION=$revision CARGO_TARGET_DIR=$target cargo build --release --locked \
    --manifest-path "$source_dir/Cargo.toml" -p e3code

mkdir -p "$install_dir"
# Renaming over the old file is safe while e3code is running.
cp "$target/release/e3code" "$install_dir/.e3code.new"
chmod 755 "$install_dir/.e3code.new"
mv -f "$install_dir/.e3code.new" "$install_dir/e3code"
say "Installed $install_dir/e3code"

case :$PATH: in
    *:"$install_dir":*) ;;
    *) say "Add $install_dir to your PATH to run e3code." ;;
esac
have t3 || say "Note: the t3 command was not found. e3code needs it to start a server when the T3 Code app is closed."
