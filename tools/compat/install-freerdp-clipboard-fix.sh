#!/usr/bin/env bash
set -euo pipefail

fail() { echo "$*" >&2; exit 1; }

options=(--only-upgrade --no-remove --no-install-recommends)
case "$#:${1-}" in
    0:) (( EUID == 0 )) || fail "Run this installer with sudo, or use --simulate to preview." ;;
    1:--simulate) options+=(--simulate) ;;
    *) fail "Usage: bash ${0##*/} [--simulate]" ;;
esac

. /etc/os-release
[[ $ID == ubuntu && $VERSION_ID == 26.04 && $(dpkg --print-architecture) == amd64 ]] ||
    fail "This package bundle requires Ubuntu 26.04 amd64."

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
shopt -s nullglob
packages=(./packages/*.deb)
(( ${#packages[@]} )) || fail "No .deb files found in the bundle's packages directory."

selected=()
includes_winpr=0
for file in "${packages[@]}"; do
    fields=$(dpkg-deb --showformat='${Package}\t${Architecture}\t${Version}\t${Source}\n' --show "$file")
    IFS=$'\t' read -r name arch version source <<< "$fields"
    [[ ${source%% *} == freerdp3 && ( $arch == amd64 || $arch == all ) ]] ||
        fail "Unexpected source or architecture in $file."

    state=$(dpkg-query -W -f='${db:Status-Status} ${Version}' "$name:$arch" 2>/dev/null) || {
        (( $? == 1 )) || fail "Could not inspect the installed version of $name:$arch."
        continue
    }
    [[ $state == "installed "* ]] || continue
    installed=${state#installed }
    if dpkg --compare-versions "$installed" gt "$version"; then
        fail "$name $installed is newer than the bundled $version. No packages were changed."
    fi
    selected+=("$file")
    if [[ $name == libwinpr3-3 ]]; then includes_winpr=1; fi
done

(( includes_winpr )) || fail "The bundle and this installation must both contain libwinpr3-3."
echo "APT will resolve dependencies and show the planned changes."
exec apt-get "${options[@]}" install "${selected[@]}"
