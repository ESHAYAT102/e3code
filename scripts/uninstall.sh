#!/bin/sh
# Removes e3code. T3 Code and its data in ~/.t3 are never touched.
set -eu

install_dir=${XDG_BIN_HOME:-$HOME/.local/bin}
credentials=$HOME/.e3code
config=${XDG_CONFIG_HOME:-$HOME/.config}/e3code
purge=false

usage() {
    cat <<'EOF'
Usage: uninstall.sh [--purge]

Removes the e3code program.
  --purge  also remove its saved sign-in (~/.e3code), settings and themes
EOF
}

for argument in "$@"; do
    case $argument in
        --purge) purge=true ;;
        -h | --help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done

if [ -e "$install_dir/e3code" ] || [ -L "$install_dir/e3code" ]; then
    rm -f "$install_dir/e3code"
    printf 'Removed %s\n' "$install_dir/e3code"
else
    printf 'e3code is not installed in %s\n' "$install_dir"
fi

if [ "$purge" = true ]; then
    rm -rf "$credentials" "$config"
    printf 'Removed %s and %s\n' "$credentials" "$config"
else
    printf 'Kept your sign-in and settings. Use --purge to remove them.\n'
fi
