#!/usr/bin/env bash
# Equinox's icon in the bar of Noctalia 5.8 or newer, for the current user. Noctalia must be running.
#   bash install.sh            puts it beside the notifications, or brings its files up to date
#   bash install.sh --remove   takes it out again; the bar is then as it was
# The shell's settings are copied first. The running shell makes the changes to the bar itself.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/noctalia"
SHELL_STATE="${XDG_STATE_HOME:-$HOME/.local/state}/noctalia"
PLUGIN="${XDG_DATA_HOME:-$HOME/.local/share}/noctalia/plugins/update-all"
COPIES="${UPDATE_ALL_STATE:-$HOME/.local/state/update-all}/bar"
NAME="update-all"
ID="tariq-anjum/update-all"
FILES=(plugin.toml widget.luau)
OURS="$CONFIG/update-all.toml"
# Keeps the name from before "Equinox": files already installed are recognised by this exact line.
MARK="# Written by Update All (packaging/noctalia/install.sh); --remove deletes it."
IN='\(\[[^][{}]*\)' # inside a list of plain names
BEGUN=""            # something was changed
SENT=""             # the shell was asked to switch the add-on on, and has not shown yet that it did
DONE=""

shell() { timeout 20 noctalia msg "$@"; }
refuse() { echo "$* Nothing was changed." >&2; exit 1; }
fail() { echo "$*" >&2; exit 1; }
same() { [ "$(tr -d ' \n' <<<"$1")" = "$(tr -d ' \n' <<<"$2")" ]; }
has() { grep -q "$IN'$2'" <<<"$1"; } # LIST NAME

# One setting on one line. Fails with 1 if there is none, with 2 if the shell did not say.
get() {
  local text
  if text="$(shell config-get "$1" 2>&1)"; then
    echo "${text//$'\n'/ }"
  else
    case "$text" in *"path not found"*) return 1 ;; *) return 2 ;; esac
  fi
}

# "on" or "off". Not knowing is a failure, not "off".
addon() {
  local on
  on="$(get plugins.enabled)" || [ $? = 1 ] || return 2
  if has "$on" "$ID"; then echo on; else echo off; fi
}

# What the shell knows as the widget 'update-all', or nothing.
kind() {
  local type
  type="$(get "widget.$NAME.type")" || [ $? = 1 ] || return 2
  tr -d "\"' " <<<"$type"
}

# becomes WHAT VALUE: the shell works in the background, so it gets two seconds.
becomes() {
  local _
  for _ in {1..10}; do
    [ "$($1)" != "$2" ] || return 0
    sleep 0.2
  done
  return 1
}

# The names of the bars, each in quotes, because a name may have spaces. Fails when there is anything this cannot read.
bars() {
  local order
  order="$(get bar.order)" || return 2
  [ -z "$(sed "s/'[^'\"]*'//g" <<<"$order" | tr -d '[], ')" ] || return 2
  grep -o "'[^']*'" <<<"$order" | tr "'" '"' || true
}

# Every list of pieces in every bar, as path, tab, list.
lists() {
  local all bar part list
  all="$(bars)" || return 2
  while IFS= read -r bar <&3; do
    [ -n "$bar" ] || continue
    for part in start center end capsule_group; do
      list="$(get "bar.$bar.$part")" || { [ $? = 1 ] && list="[ ]"; } || return 2
      printf '%s\t%s\n' "bar.$bar.$part" "$list"
    done
  done 3<<<"$all"
}

# change PATH OLD NEW: only if it still is OLD, and done only when the shell shows NEW.
change() {
  local now
  now="$(get "$1")" || { [ $? = 1 ] && now="[ ]"; } || return 1
  same "$now" "$2" || return 1
  shell config-set "$1" "$3" >/dev/null && now="$(get "$1")" && same "$now" "$3"
}

# Equinox touches only what is its own. Anything else with its name stops the script before it begins.
only_ours() {
  local file
  for file in "$OURS" "$PLUGIN" "${FILES[@]/#/$PLUGIN/}"; do
    [ ! -L "$file" ] || refuse "$file is a link, so it is not from this script."
  done
  if [ -e "$OURS" ] && [ "$(head -n 1 "$OURS")" != "$MARK" ]; then refuse "$OURS is not from this script."; fi
  # The name at the top of the file, not one in a part further down.
  if [ -n "$(ls -A "$PLUGIN" 2>/dev/null)" ] && ! sed '/^ *\[/,$d' "$PLUGIN/plugin.toml" 2>/dev/null | grep -qxF "id = \"$ID\""; then
    refuse "$PLUGIN is not from this script."
  fi
  if [ -n "$KIND" ] && [ "$KIND" != "$ID:status" ]; then refuse "Your shell has another widget called '$NAME'."; fi
  if [ ! -e "$OURS" ] && [ -z "$KIND" ] && has "$LISTS" "$NAME" && [ ! -e "$PLUGIN" ]; then
    refuse "Your bar already has something called '$NAME' in it."
  fi
}

copy_settings() {
  local file
  install -d "$COPIES"
  COPY="$(mktemp -d "$COPIES/before-$(date +%Y%m%d-%H%M%S)-XXXX")"
  for file in "$SHELL_STATE/settings.toml" "$CONFIG"/*.toml "${FILES[@]/#/$PLUGIN/}"; do
    [ ! -e "$file" ] || cp -p "$file" "$COPY/" || refuse "$file could not be copied."
  done
}

# The same list without our name.
without() {
  sed ":a; s/$IN'$NAME' *, */\1/; ta; :b; s/\(\[[^][{}]*[^][{} ,]\) *, *'$NAME'/\1/; tb; s/\[ *'$NAME' *\]/[ ]/g" <<<"$1"
}

# Takes the icon out of the bar as it is now, so whatever else was changed meanwhile stays. Stops at the first step that did not work.
take_out() {
  local all path list
  all="$(lists)" || return 1
  while IFS=$'\t' read -r path list <&3; do
    ! has "$list" "$NAME" || change "$path" "$list" "$(without "$list")" || return 1
  done 3<<<"$all"
  rm -f "$OURS"
  shell config-reload >/dev/null || return 1
  shell plugins disable "$ID" >/dev/null && becomes addon off || return 1
  # An order that is still on its way could switch the add-on on after this, and then its files have to be there.
  [ -z "$SENT" ] || return 1
  rm -f "${FILES[@]/#/$PLUGIN/}"
  rmdir "$PLUGIN" 2>/dev/null || true
}

# Every run ends here. One that did not get through is put right as far as the shell lets it, and says so.
finish() {
  local file
  [ -n "$BEGUN" ] && [ -z "$DONE" ] || return 0
  set +e
  trap '' INT TERM HUP
  if [ "$DOING" = remove ]; then
    echo "The icon could not be taken out completely. Switch it off once more to finish."
  elif [ -n "$WAS_THERE" ]; then
    for file in "${FILES[@]}"; do cp -p "$COPY/$file" "$PLUGIN/$file" 2>/dev/null; done
    echo "The icon was not brought up to date. The one you had stays."
  elif take_out; then
    echo "The icon was not added, and nothing of it is left."
  else
    echo "The icon was not added, and Noctalia did not confirm that all of it is gone again. Switch it off once more to finish."
  fi >&2
  echo "Your settings from before: $COPY" >&2
}

add() {
  local path list
  install -d "$PLUGIN" "$CONFIG"
  (cd "$HERE" && install -m 644 "${FILES[@]}" "$PLUGIN/")
  # The add-on first: until it is on, the shell complains about settings that name it.
  if [ "$WAS" = off ]; then
    SENT=yes
    shell plugins enable "$ID" >/dev/null && becomes addon on || fail "Noctalia did not switch the icon on."
    SENT=""
  fi
  printf '%s\n[widget.%s]\ntype = "%s:status"\n' "$MARK" "$NAME" "$ID" >"$OURS"
  shell config-reload >/dev/null && becomes kind "$ID:status" || fail "Noctalia did not take the settings for the icon."
  if has "$LISTS" "$NAME"; then
    echo "The icon is in your bar, and its files are up to date."
    return
  fi
  while IFS=$'\t' read -r path list <&3; do
    if has "$list" notifications; then
      change "$path" "$list" "$(sed "s/$IN'notifications'/\1'$NAME', 'notifications'/" <<<"$list")" || fail "Noctalia did not change the bar."
      echo "The icon is in your bar now, beside the notifications."
      return
    fi
  done 3<<<"$LISTS"
  # No notifications anywhere: the end of the first bar.
  IFS=$'\t' read -r path list < <(sed -n 3p <<<"$LISTS")
  change "$path" "$list" "$(sed "s/^\[ */[ '$NAME', /; s/, *\]/ ]/" <<<"$list")" || fail "Noctalia did not change the bar."
  echo "The icon is in your bar now."
}

case "${1:-}" in
  "") DOING=add ;;
  --remove) DOING=remove ;;
  -h | --help) sed -n '2,5p' "$0"; exit 0 ;;
  *) echo "Unknown option: $1" >&2; exit 2 ;;
esac
VERSION="$(noctalia --version 2>/dev/null | grep -o '[0-9]\+\.[0-9]\+' | head -n 1)" || refuse "Noctalia is not installed."
[ "$(printf '5.8\n%s\n' "$VERSION" | sort -V | head -n 1)" = 5.8 ] || refuse "This needs Noctalia 5.8 or newer, and here is $VERSION."
shell status >/dev/null 2>&1 || refuse "Noctalia is not running."
LISTS="$(lists)" && WAS="$(addon)" && KIND="$(kind)" || refuse "Noctalia did not show its settings."
[ "$DOING" = remove ] || [ -n "$LISTS" ] || refuse "Noctalia has no bar."
only_ours
WAS_THERE=""
[ ! -e "$OURS" ] || [ ! -e "$PLUGIN/plugin.toml" ] || [ "$WAS" = off ] || ! has "$LISTS" "$NAME" || WAS_THERE=yes
if [ "$DOING" = remove ] && [ ! -e "$OURS" ] && [ ! -e "$PLUGIN" ] && [ "$WAS" = off ] && ! has "$LISTS" "$NAME"; then
  echo "The icon is not in your bar."
  exit 0
fi
copy_settings
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP
BEGUN=yes
if [ "$DOING" = add ]; then
  add
else
  take_out || exit 1
  echo "The icon is out of your bar."
fi
DONE=yes
