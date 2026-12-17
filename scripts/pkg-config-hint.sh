#!/bin/sh
# pkg-config wrapper used only on Linux builds (wired in .cargo/config.toml).
#
# Playback goes through rodio -> cpal -> alsa-sys, and alsa-sys needs the ALSA dev files
# (alsa.pc) found via pkg-config. When they're missing, cargo stops inside alsa-sys's build
# script before any build script of ours runs, so this wrapper is the only place where we can
# explain what to install. It forwards everything to the real pkg-config and, if the lookup
# fails, appends the install command for the user's distro to the error.

real="${PKG_CONFIG:-}"
if [ -z "$real" ]; then
    real="$(command -v pkg-config || command -v pkgconf || true)"
fi

hint() {
    id=""
    if [ -r /etc/os-release ]; then
        id="$(. /etc/os-release && echo "$ID $ID_LIKE")"
    fi
    echo "" >&2
    echo "==================================================================" >&2
    echo " Crate Rat: $1" >&2
    echo " Install the ALSA dev files and pkg-config, then run cargo again:" >&2
    echo "" >&2
    case " $id " in
        *" arch "*)   echo "   sudo pacman -S --needed alsa-lib pkgconf" >&2 ;;
        *" debian "*|*" ubuntu "*) echo "   sudo apt install libasound2-dev pkg-config" >&2 ;;
        *" fedora "*|*" rhel "*)   echo "   sudo dnf install alsa-lib-devel pkgconf-pkg-config" >&2 ;;
        *" opensuse"*|*" suse "*)  echo "   sudo zypper install alsa-devel pkgconf" >&2 ;;
        *)
            echo "   Arch:          sudo pacman -S --needed alsa-lib pkgconf" >&2
            echo "   Debian/Ubuntu: sudo apt install libasound2-dev pkg-config" >&2
            echo "   Fedora:        sudo dnf install alsa-lib-devel pkgconf-pkg-config" >&2
            echo "   openSUSE:      sudo zypper install alsa-devel pkgconf" >&2
            ;;
    esac
    echo "==================================================================" >&2
}

if [ -z "$real" ]; then
    hint "pkg-config is not installed (needed to find ALSA for audio playback)."
    exit 127
fi

"$real" "$@"
status=$?
if [ "$status" -ne 0 ]; then
    for arg in "$@"; do
        if [ "$arg" = "alsa" ]; then
            hint "ALSA (libasound) was not found; audio playback needs it."
            break
        fi
    done
fi
exit "$status"
