#!/usr/bin/env bash
# Builds update-all and installs it for this user only (no sudo). Undo: install.sh --remove
set -euo pipefail
cd "$(dirname "$(realpath "$0")")"
bin="$HOME/.local/bin/update-all"
short="$HOME/.local/bin/equinox" # a second name for the same program
ours() { [ "$(readlink "$short")" = update-all ]; }
entry="$HOME/.local/share/applications/local.update_all.desktop"
icon="$HOME/.local/share/icons/hicolor/scalable/apps/local.update_all.svg"
if [ "${1:-}" = --remove ]; then
  # The icon in the bar would open nothing any more.
  if [ -e "${XDG_CONFIG_HOME:-$HOME/.config}/noctalia/update-all.toml" ]; then
    bash packaging/noctalia/install.sh --remove || echo "The icon stays in the bar for now. To take it out: bash $PWD/packaging/noctalia/install.sh --remove"
  fi
  rm -f -- "$bin" "$entry" "$icon"
  if ours; then rm -f -- "$short"; fi
  echo "Removed. History and saved copies stay in ~/.local/state/update-all."
  exit 0
fi
cargo build --release --locked
mkdir -p "$(dirname "$bin")" "$(dirname "$entry")" "$(dirname "$icon")"
install -m 755 "${CARGO_TARGET_DIR:-target}/release/update-all" "$bin.new"
mv -f -- "$bin.new" "$bin"
if ours; then :; elif [ -e "$short" ] || [ -L "$short" ]; then echo "$short belongs to something else and was left alone."; else ln -s update-all "$short"; fi
install -m 644 docs/design/update-all.svg "$icon"
sed "s|@BIN@|$bin|" local.update_all.desktop > "$entry"
echo "Installed. Open “Equinox” from the app menu, or type: equinox (update-all works too)"
