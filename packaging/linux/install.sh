#!/usr/bin/env bash
set -euo pipefail
data=${XDG_DATA_HOME:-"$HOME/.local/share"}
app="$data/beamsen"
desktop="$data/applications/beamsen.desktop"
icon="$data/icons/hicolor/256x256/apps/beamsen.png"
binary="$HOME/.local/bin/beamsen"
source_dir=$(cd "$(dirname "$0")" && pwd)
payload="$source_dir"
assets="$source_dir"
license="$source_dir/LICENSE"
if [[ ! -f "$source_dir/beamsen" && -f "$source_dir/../../Cargo.toml" ]]; then
    payload="$source_dir/../../target/release"
    assets="$source_dir/../../assets"
    license="$source_dir/../../LICENSE"
fi
if [[ $data != /* || $HOME != /* || $HOME == *$'\n'* ]]; then
    echo "Expected absolute HOME and XDG_DATA_HOME paths." >&2
    exit 1
fi

refresh_menu() {
    if command -v update-desktop-database >/dev/null; then
        update-desktop-database "$data/applications" || true
    fi
    touch "$data/icons/hicolor" 2>/dev/null || true
}

if [[ ${1:-} == --uninstall || ${0##*/} == uninstall.sh ]]; then
    if [[ ! -f "$app/uninstall.sh" ]]; then
        echo "No Beamsen installation found for this account."
        exit 0
    fi
    rm -f -- "$binary" "$desktop" "$icon" "$app/LICENSE" "$app/uninstall.sh"
    rmdir -- "$app" 2>/dev/null || true
    refresh_menu
    echo "Removed Beamsen. Your presets and certificates are still in your configuration folder."
    exit 0
fi

if [[ $# != 0 ]]; then
    echo "Usage: bash install.sh [--uninstall]" >&2
    exit 1
fi
if [[ ! -f "$app/uninstall.sh" ]]; then
    for path in "$binary" "$desktop" "$icon" "$app/LICENSE"; do
        if [[ -e $path || -L $path ]]; then
            echo "An existing file is in the way: $path" >&2
            exit 1
        fi
    done
fi

# Check the actual binary and runtime libraries before changing an installation.
"$payload/beamsen" --version
mkdir -p "$app" "$(dirname "$desktop")" "$(dirname "$icon")" "$(dirname "$binary")"
# The desktop entry must work even when the login shell omits ~/.local/bin.
# Escape reserved characters in the quoted Exec argument and literal field codes.
escaped=$(printf '%s' "$binary" | sed 's/\\/\\\\/g; s/["$\x60]/\\&/g; s/\\/\\\\/g; s/%/%%/g')
tmp=$(mktemp -d "$app/.install.XXXXXXXX")
cleanup() {
    if [[ -n ${new_binary:-} ]]; then rm -f -- "$new_binary"; fi
    rm -f -- "$tmp/beamsen.desktop" "$tmp/beamsen.png" "$tmp/uninstall.sh" "$tmp/LICENSE"
    rmdir "$tmp"
}
new_binary=
trap cleanup EXIT
while IFS= read -r line || [[ -n $line ]]; do
    if [[ $line == Exec=* ]]; then
        printf 'Exec="%s" gui\n' "$escaped"
    else
        printf '%s\n' "$line"
    fi
done < "$source_dir/beamsen.desktop" > "$tmp/beamsen.desktop"
chmod 644 "$tmp/beamsen.desktop"
install -m644 "$assets/beamsen.png" "$tmp/beamsen.png"
install -m644 "$license" "$tmp/LICENSE"
if [[ -f "$source_dir/OPENH264-LICENSE" ]]; then
    cat "$source_dir/OPENH264-LICENSE" >> "$tmp/LICENSE"
fi
install -m755 "$source_dir/install.sh" "$tmp/uninstall.sh"
# Stage beside the executable so replacing a running binary is an atomic rename.
new_binary=$(mktemp "$HOME/.local/bin/.beamsen.XXXXXXXX")
install -m755 "$payload/beamsen" "$new_binary"
mv -fT "$tmp/uninstall.sh" "$app/uninstall.sh"
mv -fT "$tmp/LICENSE" "$app/LICENSE"
mv -fT "$tmp/beamsen.png" "$icon"
mv -fT "$tmp/beamsen.desktop" "$desktop"
mv -fT "$new_binary" "$binary"
refresh_menu
printf 'Installed Beamsen. Open it from your applications menu or run %s\n' "$binary"
printf 'Uninstall with %s/uninstall.sh\n' "$app"
