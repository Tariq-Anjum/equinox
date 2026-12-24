#!/usr/bin/env bash
# Installs Equinox for this user only (no sudo): the ready-made program beside this file, or one built from the source. Undo: install.sh --remove
set -euo pipefail
cd "$(dirname "$(realpath "$0")")"
id=io.github.tariq_anjum.Equinox
bin="$HOME/.local/bin/update-all"
short="$HOME/.local/bin/equinox" # a second name for the same program
ours() { [ "$(readlink "$short")" = update-all ]; }
apps="$HOME/.local/share/applications"
icons="$HOME/.local/share/icons/hicolor/scalable/apps"
old=("$apps/local.update_all.desktop" "$icons/local.update_all.svg") # their names before 1.0.0
if [ "${1:-}" = --remove ]; then
  # The icon in the bar would open nothing any more.
  if [ -e "${XDG_CONFIG_HOME:-$HOME/.config}/noctalia/update-all.toml" ]; then
    bash packaging/noctalia/install.sh --remove || echo "The icon stays in the bar for now. To take it out: bash $PWD/packaging/noctalia/install.sh --remove"
  fi
  rm -f -- "$bin" "$apps/$id.desktop" "$icons/$id.svg" "${old[@]}"
  if ours; then rm -f -- "$short"; fi
  echo "Removed. History and saved copies stay in ~/.local/state/update-all."
  exit 0
fi
needs="gtk4 libadwaita pacman-contrib fakeroot bubblewrap git curl"
new=./update-all
if [ ! -f "$new" ]; then
  cargo build --release --locked
  new="${CARGO_TARGET_DIR:-target}/release/update-all"
fi
if ! "$new" --version >/dev/null; then
  echo "It does not start on this computer. On Arch Linux and its relatives, bring the system up to date and install what it needs:" >&2
  echo "  sudo pacman -Syu --needed $needs" >&2
  exit 1
fi
mkdir -p "$(dirname "$bin")" "$apps" "$icons"
install -m 755 "$new" "$bin.new"
mv -f -- "$bin.new" "$bin"
if ours; then :; elif [ -e "$short" ] || [ -L "$short" ]; then echo "$short belongs to something else and was left alone."; else ln -s update-all "$short"; fi
install -m 644 docs/design/update-all.svg "$icons/$id.svg"
sed "s|@BIN@|$bin|" "$id.desktop" >"$apps/$id.desktop"
rm -f -- "${old[@]}"
for helper in checkupdates fakeroot bwrap git curl; do
  command -v "$helper" >/dev/null || { echo "Something it works with is missing ($helper). To get everything: sudo pacman -Syu --needed $needs"; break; }
done
echo "Installed. Open “Equinox” from the app menu, or type: equinox (update-all works too)"
