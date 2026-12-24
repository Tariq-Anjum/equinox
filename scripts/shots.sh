#!/usr/bin/env bash
# Runs the demo in a hidden display of its own (scripts/display.c) and saves a picture of every state.
# Usage: shots.sh <folder> [size...]   Needs wlroots 0.20 with its headers, wayland-protocols, a C compiler and grim.
# Colours: tests/fixtures/config, a copy of the owner's. Light: libadwaita's own look, home, run, details, assistant and settings.
# Everything runs on a message bus of its own, so no notification reaches the owner's screen.
set -euo pipefail
out=$(realpath -m "$1"); shift; mkdir -p "$out"
cd "$(dirname "$0")/.."
sizes=("$@"); [ $# -gt 0 ] || sizes=(945x1130 1400x900 420x800)
build=target/display; mkdir -p "$build"
wayland-scanner server-header /usr/share/wayland-protocols/stable/xdg-shell/xdg-shell.xml "$build/xdg-shell-protocol.h"
# shellcheck disable=SC2046 # several words are wanted
cc -O1 -Wall -DWLR_USE_UNSTABLE -I"$build" scripts/display.c -o "$build/display" $(pkg-config --cflags --libs wlroots-0.20 wayland-server xkbcommon)
cargo test --lib --no-run
tests=$(cargo test --lib --no-run --message-format=json 2>/dev/null | python3 -Ic 'import json,sys; print([m["executable"] for m in map(json.loads, sys.stdin) if m.get("executable") and m["target"]["name"] == "update_all"][-1])')
one() { # <test> <size> <dark|light>
    local work config="$PWD/tests/fixtures/config" look=prefer-dark code=0
    work=$(mktemp -d); mkdir "$work/state" "$work/empty"
    [ "$3" = dark ] || { config="$work/empty"; look=prefer-light; }
    env -u DISPLAY -u WAYLAND_DISPLAY GDK_BACKEND=wayland GDK_DEBUG=no-portals ADW_DISABLE_PORTAL=1 GTK_A11Y=none \
        XDG_CONFIG_HOME="$config" ADW_DEBUG_COLOR_SCHEME="$look" UPDATE_ALL_STATE="$work/state" UPDATE_ALL_SIZE="$2" UPDATE_ALL_SHOTS="$out" \
        timeout 150 "$build/display" "${2%x*}" "${2#*x}" dbus-run-session -- "$tests" --ignored --nocapture --exact "window::render::$1" </dev/null || code=$?
    rm -rf -- "$work"
    return "$code"
}
jobs=()
for test in the_keyboard_follows a_press_means_what_it_says a_check_is_alone; do jobs+=("$test ${sizes[0]} dark"); done
for size in "${sizes[@]}"; do
    for test in before_the_run the_run a_round_by_itself other_pages details_talk_and_settings; do jobs+=("$test $size dark"); done
done
[ $# -gt 0 ] || for test in before_the_run the_run a_round_by_itself details_talk_and_settings; do jobs+=("$test 945x1130 light"); done
# Three displays side by side: more would make the slow computer miss its moments.
bad=0 running=0
for job in "${jobs[@]}"; do
    [ "$running" -lt 3 ] || { wait -n || bad=1; running=$((running - 1)); }
    # shellcheck disable=SC2086 # three words
    one $job & running=$((running + 1))
done
while [ "$running" -gt 0 ]; do wait -n || bad=1; running=$((running - 1)); done
exit "$bad"
