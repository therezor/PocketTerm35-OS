#!/usr/bin/env bash
# pt35-desktop: a pocket desktop for the Waveshare PocketTerm35.
#
#   curl -fsSL https://raw.githubusercontent.com/therezor/PocketTerm35-OS/main/install.sh | sudo bash
#
# or, from a checkout:   sudo ./install.sh
#
# Flags:
#   --dry-run          print what would happen, change nothing
#   --uninstall        remove pt35-desktop and restore the previous session
#   --from-source      build the binaries here instead of downloading a release
#   --flash-keyboard   also put the face buttons on F13-F18 (see firmware/)
#   --ai[=MODEL]       also set up the local AI agent, without asking
#   --no-ai            do not ask about the AI agent
#   --user NAME        set up the session for this user (default: $SUDO_USER)
#   --version          print the installer version
set -euo pipefail

VERSION="0.4.6"
REPO="${PT35_REPO:-therezor/PocketTerm35-OS}"
SHARE=/usr/share/pt35-desktop
DRY=0; UNINSTALL=0; FROM_SOURCE=0; FLASH_KEYBOARD=0; TARGET_USER=""
AI=ask; AI_MODEL=""

msg()  { printf '\033[1;36m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[!]\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31m[x]\033[0m %s\n' "$*" >&2; exit 1; }
run()  { if [ "$DRY" = 1 ]; then printf '    would run: %s\n' "$*"; else eval "$*"; fi; }

# The help is a heredoc, not a read of "$0": through `curl | bash` there is no
# script file to read.
usage() {
  cat <<'HELP'
pt35-desktop installer

  curl -fsSL https://raw.githubusercontent.com/therezor/PocketTerm35-OS/main/install.sh | sudo bash
  curl -fsSL .../install.sh | sudo bash -s -- --uninstall
  sudo ./install.sh [flags]            from a checkout

Flags:
  --dry-run          print what would happen, change nothing
  --uninstall        remove pt35-desktop and restore the previous session
  --from-source      build the binaries here instead of downloading a release
  --flash-keyboard   also flash the keyboard firmware (see firmware/)
  --ai[=MODEL]       also set up the local AI agent (MODEL: minicpm5-2b,
                     lfm3-1.7b, minicpm5-1b or qwen3-0.6b; default: the one
                     for this RAM)
  --no-ai            do not ask about the AI agent
  --user NAME        set up the session for this user (default: $SUDO_USER)
  --version          print the installer version
HELP
  exit 0
}

# How to run this installer again, the way it was run this time.
again() {
  if [ -n "$(source_dir)" ]; then
    echo "sudo ./install.sh $*"
  else
    echo "curl -fsSL https://raw.githubusercontent.com/$REPO/main/install.sh | sudo bash -s -- $*"
  fi
}

while [ $# -gt 0 ]; do
  case "$1" in
    --dry-run) DRY=1 ;;
    --uninstall) UNINSTALL=1 ;;
    --from-source) FROM_SOURCE=1 ;;
    --flash-keyboard) FLASH_KEYBOARD=1 ;;
    --ai) AI=yes ;;
    --ai=*) AI=yes; AI_MODEL="${1#--ai=}" ;;
    --no-ai) AI=no ;;
    --user) TARGET_USER="${2:?--user needs a name}"; shift ;;
    --version) echo "pt35-desktop installer $VERSION"; exit 0 ;;
    -h|--help) usage ;;
    *) die "unknown option: $1 (try --help)" ;;
  esac
  shift
done

[ "$(id -u)" = 0 ] || die "run as root: $(again)"

TARGET_USER="${TARGET_USER:-${SUDO_USER:-}}"
if [ -z "$TARGET_USER" ] || [ "$TARGET_USER" = root ]; then
  TARGET_USER=$(getent passwd | awk -F: '$3 >= 1000 && $3 < 60000 && $7 !~ /nologin|false/ { print $1; exit }')
fi
[ -n "$TARGET_USER" ] || die "cannot tell which user to set up; pass --user NAME"
id "$TARGET_USER" >/dev/null 2>&1 || die "no such user: $TARGET_USER"

# ---------------------------------------------------------------- guard rails
check_platform() {
  [ "$(dpkg --print-architecture)" = arm64 ] || die "arm64 (64-bit Raspberry Pi OS) is required"

  local codename model
  codename=$(. /etc/os-release && echo "${VERSION_CODENAME:-unknown}")
  case "$codename" in
    trixie) ;;
    bookworm)
      die "Bookworm is not supported: its sway is not built against the Raspberry Pi wlroots.
     Use Raspberry Pi OS (Trixie) 64-bit. Lite is the intended base." ;;
    *) warn "untested Debian release '$codename'; continuing, but expect breakage" ;;
  esac

  model=$(tr -d '\0' < /proc/device-tree/model 2>/dev/null || echo "")
  case "$model" in
    *"Raspberry Pi 5"*|*"Raspberry Pi 4"*) msg "board: $model" ;;
    *) warn "unrecognised board '${model:-unknown}'; the PocketTerm35 ships with a Pi 4B or Pi 5" ;;
  esac

  if [ -x /usr/bin/labwc ] || systemctl list-unit-files 2>/dev/null | grep -q '^lightdm\.service'; then
    warn "this looks like Raspberry Pi OS Desktop: pt35-desktop will take over the session (--uninstall restores it)"
  fi
}

check_sway_build() {
  run "DEBIAN_FRONTEND=noninteractive apt-get update -qq"
  local candidate
  # The label is translated: German apt says "Installationskandidat:".
  candidate=$(LC_ALL=C apt-cache policy sway 2>/dev/null | sed -n 's/^  Candidate: //p')
  [ -n "$candidate" ] && [ "$candidate" != "(none)" ] || die "no 'sway' package available"
  case "$candidate" in
    *rpt*) msg "sway candidate $candidate (Raspberry Pi build)" ;;
    *) warn "sway candidate '$candidate' is not a Raspberry Pi (+rpt) build; it will likely fail against the patched libwlroots" ;;
  esac
}

# ------------------------------------------------------------------- install
source_dir() {
  local here
  here=$(cd "$(dirname "${BASH_SOURCE[0]}")" 2>/dev/null && pwd || echo "")
  if [ -n "$here" ] && [ -d "$here/config" ] && [ -d "$here/crates" ]; then
    echo "$here"
  fi
}

install_from_release() {
  local tmp url deb sums
  tmp=$(mktemp -d)
  url="https://github.com/$REPO/releases/latest/download"
  deb="$tmp/pt35-desktop_arm64.deb"
  sums="$tmp/SHA256SUMS"

  msg "downloading the latest release from $REPO"
  if ! curl -fsSL -o "$deb" "$url/pt35-desktop_arm64.deb"; then
    warn "no published release yet: building from source instead"
    clone_and_build "$tmp"
    return
  fi
  curl -fsSL -o "$sums" "$url/SHA256SUMS" \
    || die "could not download SHA256SUMS for the release, so the package cannot be checked. Try again"
  msg "verifying checksum"
  run "(cd '$tmp' && grep 'pt35-desktop_arm64.deb' SHA256SUMS | sha256sum -c -)" \
    || die "the downloaded package does not match SHA256SUMS"
  # A config file the package ships may already be there, edited or put there
  # by a source install. dpkg would stop to ask, and with no terminal it fails
  # halfway. Keep the one on disk; the package's lands beside it as .dpkg-dist.
  run "PT35_USER='$TARGET_USER' DEBIAN_FRONTEND=noninteractive apt-get install -y \
        -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold '$deb'"
}

# No release to download: fetch the source and build it here instead, so the
# one-command install works even before the first tag is cut.
clone_and_build() {
  local tmp="$1"
  run "DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends git"
  run "git clone --depth 1 'https://github.com/$REPO' '$tmp/src'"
  # mktemp -d is 0700 root: the build runs as the user, who must reach src.
  run "chmod 755 '$tmp' && chown -R '$TARGET_USER' '$tmp/src'"
  install_from_source "$tmp/src"
}

install_from_source() {
  local src="$1"

  # Runtime packages first, then the build dependencies: smithay-client-toolkit
  # needs libxkbcommon through pkg-config, so building before this fails.
  msg "installing dependencies"
  run "DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        sway xwayland foot seatd greetd keyd \
        pipewire pipewire-alsa pipewire-pulse wireplumber \
        xdg-desktop-portal-wlr wl-clipboard grim wtype playerctl \
        fonts-dejavu-core papirus-icon-theme i2c-tools evtest python3-serial htop \
        qt5-gtk-platformtheme qt6-gtk-platformtheme fastfetch bibata-cursor-theme ncdu \
        build-essential pkg-config libxkbcommon-dev"

  # A login shell, so a rustup toolchain in ~/.cargo/bin wins over the older
  # /usr/bin/cargo that Debian ships (Trixie's 1.85 is too old for wayland-protocols).
  su -l "$TARGET_USER" -c 'command -v cargo >/dev/null' \
    || die "cargo is not installed for '$TARGET_USER'; install rustup, or drop --from-source to use a release build"
  msg "cargo: $(su -l "$TARGET_USER" -c 'cargo --version')"
  msg "building (10-40 minutes on a Pi 4)"
  run "su -l '$TARGET_USER' -c 'cd \"$src\" && cargo build --release --workspace'"

  msg "installing files"
  for binary in pt35d pt35ctl pt35-bar pt35-menu; do
    run "install -m755 '$src/target/release/$binary' /usr/bin/$binary"
  done
  run "install -m755 '$src/scripts/pt35-session' /usr/bin/pt35-session"
  run "install -m755 '$src/scripts/pt35-kbd' /usr/bin/pt35-kbd"
  run "install -m755 '$src/scripts/pt35-quick' /usr/bin/pt35-quick"
  run "install -m755 '$src/scripts/pt35-hello' /usr/bin/pt35-hello"
  run "install -m755 '$src/scripts/pt35-ai' /usr/bin/pt35-ai"
  run "install -m644 '$src/config/systemd/pt35-ai.service' /usr/lib/systemd/system/pt35-ai.service"
  run "install -d '$SHARE/ai' && install -m644 '$src/config/ai/darkwire-agents.yaml' '$SHARE/ai/'"
  run "install -Dm644 '$src/config/icons/darkwire.svg' /usr/share/icons/hicolor/scalable/apps/darkwire.svg"
  run "install -d /usr/lib/pt35 && install -m755 '$src/scripts/pt35-cpu-profile' /usr/lib/pt35/pt35-cpu-profile"
  # --uninstall through curl has no checkout, and needs this to undo postinst.
  run "install -m755 '$src/packaging/debian/prerm' /usr/lib/pt35/prerm"
  run "install -d '$SHARE/sway' '$SHARE/pt35' '$SHARE/foot' '$SHARE/boot' '$SHARE/fastfetch'"
  run "install -m644 '$src/config/fastfetch/skull.txt' '$SHARE/fastfetch/'"
  run "install -d /etc/xdg/fastfetch && install -m644 '$src/config/fastfetch/config.jsonc' /etc/xdg/fastfetch/"
  run "install -m644 '$src/config/sway/config' '$SHARE/sway/config'"
  run "install -m644 '$src/config/foot/foot.ini' '$SHARE/foot/foot.ini'"
  run "install -m644 '$src/config/pt35/'*.toml '$SHARE/pt35/'"
  run "install -d '$SHARE/fonts' && install -m644 '$src/assets/fonts/'* '$SHARE/fonts/'"
  run "install -m755 '$src/scripts/pt35-probe.sh' '$SHARE/pt35-probe.sh'"
  run "install -d '$SHARE/firmware/stock'"
  run "install -m644 '$src/firmware/code.py' '$SHARE/firmware/'"
  run "install -m644 '$src/firmware/README.md' '$SHARE/firmware/'"
  run "install -m644 '$src/firmware/stock/code.py' '$SHARE/firmware/stock/'"
  run "install -d '$SHARE/logind' && install -m644 '$src/config/logind/pt35.conf' '$SHARE/logind/'"
  run "install -d '$SHARE/systemd' && install -m644 '$src/config/systemd/greetd-vt1.conf' '$SHARE/systemd/'"
  run "install -d /etc/keyd && install -m644 '$src/config/keyd/pocketterm35.conf' /etc/keyd/"
  run "install -m440 '$src/packaging/pt35-cpu-profile.sudoers' /etc/sudoers.d/pt35-cpu-profile"
  run "install -m644 '$src/packaging/70-pt35-uinput.rules' /etc/udev/rules.d/70-pt35-uinput.rules"
  run "install -d /usr/share/wayland-sessions && install -m644 '$src/config/pt35-session.desktop' /usr/share/wayland-sessions/"
  if [ -f "$src/boot/waveshare-35dpi-5b.dtbo" ]; then
    [ -f "$src/boot/SHA256SUMS" ] && run "(cd '$src/boot' && sha256sum -c SHA256SUMS)"
    run "install -m644 '$src/boot/waveshare-35dpi-5b.dtbo' '$SHARE/boot/'"
  else
    warn "no device-tree overlay in boot/: the touchscreen will not work.
     Fetch it: see boot/README.md"
  fi

  msg "wiring up the session"
  run "PT35_USER='$TARGET_USER' '$src/packaging/debian/postinst' configure"
}

# Yazi is the file manager, and Trixie does not package it. Upstream's static
# musl build runs on any arm64 Pi. Its icons are Nerd Font glyphs, also not
# packaged: the symbols-only font is enough, foot finds it as a fallback.
install_yazi() {
  local tmp url fonts=/usr/local/share/fonts/nerd-symbols
  tmp=$(mktemp -d)
  run "DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends unzip file fontconfig"
  if [ ! -d "$fonts" ]; then
    msg "installing the Nerd Font symbols"
    # Unpacked aside and moved into place, so a failure leaves no empty folder
    # that would stop the next run from trying again.
    if run "curl -fsSL -o '$tmp/symbols.zip' https://github.com/ryanoasis/nerd-fonts/releases/latest/download/NerdFontsSymbolsOnly.zip" \
      && run "unzip -q -o '$tmp/symbols.zip' '*.ttf' -d '$tmp/fonts'"; then
      run "install -d '$fonts' && install -m644 '$tmp/fonts/'*.ttf '$fonts/' && fc-cache -f '$fonts'"
    else
      warn "could not install the Nerd Font symbols; yazi will show boxes for icons"
    fi
  fi
  command -v yazi >/dev/null && { msg "yazi: $(yazi --version | head -n1)"; return; }
  url="https://github.com/sxyazi/yazi/releases/latest/download/yazi-aarch64-unknown-linux-musl.zip"
  msg "installing yazi"
  if ! run "curl -fsSL -o '$tmp/yazi.zip' '$url'"; then
    warn "could not download yazi; Files will not open until it is installed"
    return
  fi
  run "unzip -q -o '$tmp/yazi.zip' -d '$tmp'"
  run "install -m755 '$tmp/yazi-aarch64-unknown-linux-musl/yazi' '$tmp/yazi-aarch64-unknown-linux-musl/ya' /usr/local/bin/"
}

# The AI agent is optional and asked about before the long build, so nobody
# comes back to a prompt. Through `curl | bash` stdin is the script: ask on
# the terminal. The limits match `recommend` in scripts/pt35-ai.
ask_ai() {
  local ram rec answer
  [ "$AI" = ask ] || return 0
  if ! { : </dev/tty; } 2>/dev/null; then
    AI=no
    return
  fi
  ram=$(awk '/^MemTotal:/ { print int($2 / 1024) }' /proc/meminfo)
  if [ "$ram" -ge 3200 ]; then rec=1; elif [ "$ram" -ge 1600 ]; then rec=3; else rec=4; fi
  cat >/dev/tty <<EOF

  Optional: a local AI agent. darkwire runs in a terminal, on a model this Pi
  runs itself. Nothing leaves the device.

    1) MiniCPM5 2B   1.5 GB   best answers and tool use, 4 GB RAM or more
    2) LFM3 1.7B     1.0 GB   writes faster, weaker tool use, 4 GB RAM or more
    3) MiniCPM5 1B   0.7 GB   2 GB RAM
    4) Qwen3 0.6B    0.4 GB   1 GB RAM
    n) no AI agent

  This Pi has $ram MB of RAM: $rec is the one for it.
EOF
  case "$(tr -d '\0' < /proc/device-tree/model 2>/dev/null)" in
    *"Raspberry Pi 4"*) printf '  A Pi 4 reads prompts slower than a Pi 5: 3 is quicker to answer.\n' >/dev/tty ;;
  esac
  printf '\n  Choice [%s]: ' "$rec" >/dev/tty
  read -r answer </dev/tty || answer=n
  case "${answer:-$rec}" in
    1) AI=yes; AI_MODEL=minicpm5-2b ;;
    2) AI=yes; AI_MODEL=lfm3-1.7b ;;
    3) AI=yes; AI_MODEL=minicpm5-1b ;;
    4) AI=yes; AI_MODEL=qwen3-0.6b ;;
    *) AI=no ;;
  esac
}

setup_ai() {
  [ "$AI" = yes ] || return 0
  if [ "$DRY" = 0 ] && ! command -v pt35-ai >/dev/null; then
    warn "this release has no AI agent yet; it comes with the next one"
    AI=no
    return
  fi
  msg "setting up the AI agent"
  run "PT35_USER='$TARGET_USER' pt35-ai setup $AI_MODEL" \
    || warn "the AI agent is not set up. Try again with: sudo pt35-ai setup $AI_MODEL"
}

do_install() {
  check_platform
  ask_ai
  check_sway_build

  local src
  src=$(source_dir)
  if [ "$FROM_SOURCE" = 1 ] || [ -n "$src" ]; then
    [ -n "$src" ] || die "--from-source needs a checkout; clone $REPO first"
    msg "installing from the checkout at $src"
    install_from_source "$src"
  else
    install_from_release
  fi
  install_yazi
  setup_ai

  if [ "$FLASH_KEYBOARD" = 1 ]; then
    msg "putting the face buttons on F13-F18"
    run "pt35-kbd flash"
  fi

  cat <<EOF

  pt35-desktop $VERSION is installed for '$TARGET_USER'.

  Reboot to start it:   sudo reboot
  Uninstall:            $(again --uninstall)
EOF
  [ "$AI" = yes ] || ! command -v pt35-ai >/dev/null || cat <<EOF
  Local AI agent:       sudo pt35-ai setup   (see: pt35-ai models)
EOF
  [ "$FLASH_KEYBOARD" = 1 ] || keyboard_patched || cat <<EOF

  A B X Y L R still send the letters a b x y l r, the same keycodes the keyboard
  sends, so the shell cannot use them as buttons. To change that:

      sudo pt35-kbd flash     (undo with: sudo pt35-kbd restore)

  See $SHARE/firmware/README.md.
EOF
  echo
}

# Whether the keyboard already runs the pt35 firmware. A running pt35d knows.
# Asking the keyboard from here could stall: stock firmware never reads its
# console.
keyboard_patched() {
  local uid
  uid=$(id -u "$TARGET_USER" 2>/dev/null) || return 1
  [ -S "/run/user/$uid/pt35.sock" ] || return 1
  runuser -u "$TARGET_USER" -- env XDG_RUNTIME_DIR="/run/user/$uid" \
    pt35ctl status --json 2>/dev/null | grep -q '"pt35_firmware":true'
}

# prerm undoes postinst: the boot config, greetd and the drop-ins. The copy
# made at install first, then a checkout's, then main's for an install that
# made no copy.
undo_postinst() {
  local prerm=/usr/lib/pt35/prerm src tmp
  src=$(source_dir)
  [ -x "$prerm" ] || [ -z "$src" ] || prerm="$src/packaging/debian/prerm"
  if [ ! -x "$prerm" ]; then
    tmp=$(mktemp -d)
    prerm="$tmp/prerm"
    curl -fsSL -o "$prerm" "https://raw.githubusercontent.com/$REPO/main/packaging/debian/prerm" \
      && chmod 755 "$prerm" || prerm=""
  fi
  if [ -n "$prerm" ]; then
    run "sh '$prerm' remove"
    [ -z "${tmp:-}" ] || rm -rf "$tmp"
  else
    warn "could not fetch prerm. Still to undo by hand: the pt35-desktop block in config.txt,
     /etc/greetd/config.toml (backup: config.toml.pt35.bak), greetd enabled,
     /etc/systemd/logind.conf.d/pt35.conf and /etc/systemd/system/greetd.service.d/pt35-vt1.conf"
  fi
}

do_uninstall() {
  if command -v pt35-ai >/dev/null; then
    msg "removing the AI agent and its models"
    run "pt35-ai remove"
  fi
  if dpkg -s pt35-desktop >/dev/null 2>&1; then
    msg "removing the pt35-desktop package"
    run "DEBIAN_FRONTEND=noninteractive apt-get remove -y pt35-desktop"
    return
  fi
  msg "removing pt35-desktop (installed from source)"
  if [ -d "$SHARE" ] || [ -d /usr/lib/pt35 ]; then undo_postinst; fi
  run "rm -f /usr/bin/pt35d /usr/bin/pt35ctl /usr/bin/pt35-bar /usr/bin/pt35-menu \
        /usr/bin/pt35-session /usr/bin/pt35-kbd /usr/bin/pt35-quick /usr/bin/pt35-hello \
        /usr/bin/pt35-ai /usr/lib/systemd/system/pt35-ai.service \
        /usr/share/icons/hicolor/scalable/apps/darkwire.svg \
        /etc/keyd/pocketterm35.conf \
        /etc/sudoers.d/pt35-cpu-profile /etc/udev/rules.d/70-pt35-uinput.rules /etc/xdg/fastfetch/config.jsonc \
        /usr/share/wayland-sessions/pt35-session.desktop"
  run "rm -rf '$SHARE' /usr/lib/pt35"
  msg "done. Your ~/.config/{sway,pt35,foot} were left untouched. Reboot."
}

if [ "$UNINSTALL" = 1 ]; then do_uninstall; else do_install; fi
