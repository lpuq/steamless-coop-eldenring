#!/usr/bin/env bash
# Installs or updates Steamless Co-op in Elden Ring's Game folder.
# Run it in that folder, or give the folder:  … | bash -s -- "/path/to/ELDEN RING/Game"
set -euo pipefail

main() {
    local from=${STEAMLESS_URL:-https://github.com/lpuq/steamless-coop-eldenring/releases/latest/download}
    local game="" dir system zip sum
    fail() { echo "$*" >&2; exit 1; }

    for dir in "${1:-$PWD}" "${1:-$PWD}/Game" ${1:+""} \
        "$HOME/.local/share/Steam/steamapps/common/ELDEN RING/Game" \
        "$HOME/.var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/common/ELDEN RING/Game"; do
        [[ -z $dir ]] && break # a folder was given, so look nowhere else
        [[ -f $dir/eldenring.exe ]] && { game=$(cd -- "$dir" && pwd); break; }
    done
    [[ -n $game ]] || fail "Elden Ring isn't here. Open a terminal in the game's Game folder, the one with eldenring.exe, and try again."
    [[ $(basename -- "$game") != Game-ERSC ]] || fail "This is the co-op copy. Use the normal Game folder next to it."
    [[ -w $game ]] || fail "You can't write to $game."

    case $(uname -s)-$(uname -m) in
        Linux-x86_64) system=Linux-x86_64 ;;
        Linux-aarch64) system=Linux-Asahi ;;
        *) fail "There is no version for this system." ;;
    esac
    command -v unzip >/dev/null || fail "Install unzip first."

    temp=$(mktemp -d)
    trap 'rm -rf -- "$temp"' EXIT
    get() { curl -fsSL --retry 2 -o "$temp/$1" "$from/$1" || fail "Couldn't download $1. Check your internet connection."; }
    get SHA256SUMS
    read -r sum zip < <(grep -E "^[0-9a-f]{64} [ *]Steamless-Coop-[A-Za-z0-9.-]+-$system\.zip$" "$temp/SHA256SUMS") || fail "The newest release has no version for this system."
    zip=${zip#\*}
    echo "Downloading $zip"
    get "$zip"
    (cd "$temp" && echo "$sum  $zip" | sha256sum -c --quiet -) || fail "The download is damaged. Nothing was installed."
    unzip -qo "$temp/$zip" -d "$game"
    echo "Installed in $game"
    echo "Open steamless_launcher there to play."
}
main "$@"
