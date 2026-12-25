#!/bin/sh
# Installs brenTV from the folder this file is in, in place of any version
# that is there.
set -eu
cd "$(dirname "$0")"
prefix=${PREFIX:-"$HOME/.local"}
app=xyz.brendynmarroquin.brentv
lib=$prefix/lib/brentv
entry=$prefix/share/applications/$app.desktop
icon=$prefix/share/icons/hicolor/scalable/apps/$app.svg
case "$prefix:$*" in
    /*: | /*:--uninstall) ;;
    *) echo 'Usage: [PREFIX=/usr/local] ./install.sh [--uninstall]' >&2; exit 1 ;;
esac

if [ "$*" = --uninstall ]; then
    rm -rf "$lib" "$prefix/bin/brentv" "$entry" "$icon"
    echo "brenTV is removed. Your library, with its logins, stays in ~/.local/share/$app"
else
    mkdir -p "$prefix/lib" "$prefix/bin" "${entry%/*}" "${icon%/*}"
    # Complete before it takes the place of the old one, which may be running.
    new=$(mktemp -d "$lib.XXXXXX")
    trap 'rm -rf "$new"' EXIT HUP INT TERM
    cp brentv licenses.txt "$new/"
    chmod 755 "$new"
    rm -rf "$lib"
    mv "$new" "$lib"
    ln -sfn "$lib/brentv" "$prefix/bin/brentv"
    cp brentv.svg "$icon"
    # Menus may not look in PREFIX/bin.
    quoted=$(printf %s "$lib/brentv" | sed 's/[\\"`$]/\\\\&/g; s/[&|]/\\&/g')
    sed "s|^Exec=brentv|Exec=\"$quoted\"|" $app.desktop > "$entry"
    echo "brenTV is installed in $prefix. Its command is $prefix/bin/brentv"
fi
if command -v update-desktop-database > /dev/null; then
    update-desktop-database "${entry%/*}" 2> /dev/null || true
fi
