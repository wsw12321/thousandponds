#!/usr/bin/env bash
# Run from the checkout root on a disposable Linux desktop with Xvfb.
set -euo pipefail

if [[ $# == 1 ]]; then
    image=$(realpath "$1")
    test -x "$image"
    for engine in fcitx ibus none explicit; do
        (
            sandbox=$(mktemp -d)
            trap 'rm -rf -- "$sandbox"' EXIT
            export HOME="$sandbox"
            export XDG_DATA_HOME="$HOME/data" XDG_CONFIG_HOME="$HOME/config"
            export XDG_CACHE_HOME="$HOME/cache" XDG_RUNTIME_DIR="$HOME/run" TMPDIR="$HOME/tmp"
            mkdir -m700 "$XDG_RUNTIME_DIR" "$TMPDIR"
            unset WAYLAND_DISPLAY GTK_IM_MODULE_FILE GTK_IM_MODULE XMODIFIERS IBUS_ADDRESS DBUS_SESSION_BUS_ADDRESS
            LC_ALL=zh_CN.UTF-8 GDK_BACKEND=x11 timeout 90 xvfb-run -a -s '-screen 0 1440x960x24 -nolisten tcp' \
                dbus-run-session -- bash "$0" --session "$image" "$engine"
        )
    done
    exit
fi

[[ $# = 3 && $1 = --session && $XDG_DATA_HOME = "$HOME/data" && ! -e $XDG_DATA_HOME ]]
image=$2
engine=$3
umask 077
# Seed an offline assistant, never a credential. Verify the real desktop IPC
# result in SQLite, independently of the expected missing-key worker failure.
export DB="$XDG_DATA_HOME/com.water555.thousandponds/local-v1/thousandponds.sqlite3"
python3 -IB - <<'PY'
import os, sqlite3
from pathlib import Path
db = Path(os.environ["DB"])
db.parent.mkdir(mode=0o700, parents=True)
with sqlite3.connect(db) as conn:
    conn.executescript(Path("crates/core/src/schema.sql").read_text())
    conn.executescript("""
        INSERT INTO assistants(id,root_id,name,deletable,depth,created_at)
            VALUES ('top','top','输入测试',0,1,1);
        INSERT INTO services(id,root_id,url,model,allow_delegation,credential_ref,created_at)
            VALUES ('s','top','https://example.invalid/v1/responses','model',0,'ime-test',1);
        UPDATE assistants SET service_id='s';
    """)
PY

case "$engine" in
    fcitx)
        mkdir -p "$XDG_CONFIG_HOME/fcitx5"
        cat > "$XDG_CONFIG_HOME/fcitx5/profile" <<'PROFILE'
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=pinyin

[Groups/0/Items/0]
Name=keyboard-us

[Groups/0/Items/1]
Name=pinyin

[GroupOrder]
0=Default
PROFILE
        fcitx5 -D >"$HOME/ime.log" 2>&1 &
        daemon=$!
        export GTK_IM_MODULE=fcitx
        ;;
    ibus)
        ibus-daemon --cache=none --emoji-extension=disable --config=/usr/libexec/ibus-memconf >"$HOME/ime.log" 2>&1 &
        daemon=$!
        export GTK_IM_MODULE=ibus
        ;;
    none) ;;
    explicit)
        # A user-provided cache (including whitespace in the path) must win.
        export GTK_IM_MODULE_FILE="$HOME/empty cache" GTK_IM_MODULE=gtk-im-context-simple
        touch "$GTK_IM_MODULE_FILE"
        ;;
    *) exit 2 ;;
esac

cleanup() {
    if [[ $? != 0 ]]; then cat "$HOME"/{app,ime}.log 2>/dev/null || :; fi
    kill "${app:-$outer}" 2>/dev/null || :
    if [[ -n ${daemon:-} ]]; then kill "$daemon" 2>/dev/null || :; fi
    wait "$outer" || :
}
echo "Testing $engine with $image"
APPIMAGE_EXTRACT_AND_RUN=1 "$image" >"$HOME/app.log" 2>&1 &
outer=$!
trap cleanup EXIT
# Transient IM windows can disappear during XQueryTree and make xdotool
# abort with BadWindow. Retry discovery only, never replay input or assertions.
deadline=$((SECONDS + 40))
until win=$(xdotool search --onlyvisible --limit 1 --name '^千潭阁$') &&
      app=$(xdotool getwindowpid "$win") &&
      xdotool windowfocus --sync "$win"; do
    if ((SECONDS >= deadline)) || ! kill -0 "$outer" 2>/dev/null; then
        echo "Could not focus the desktop window" >&2
        exit 1
    fi
    sleep .25
done
# Use the first sidebar row, independent of the dashboard cards and recent tasks.
# These coordinates are relative to the default 1280×820 window on the Xvfb display.
# The native window can appear well before WebKit paints the first snapshot.
sleep 8
xdotool mousemove --window "$win" 90 383 sleep .4 mousedown 1 sleep .15 mouseup 1 sleep .6 click 1 sleep 2
xdotool mousemove --window "$win" 500 660 sleep .3 mousedown 1 sleep .15 mouseup 1 sleep .5

check_tasks() {
    python3 -IB - "$@" <<'PY'
import os, sqlite3, sys
with sqlite3.connect(os.environ["DB"]) as db:
    actual = [row[0] for row in db.execute("SELECT prompt FROM tasks")]
    if actual != sys.argv[1:]:
        raise SystemExit(f"Expected {sys.argv[1:]}, got {actual}")
    print("Submitted", actual)
PY
}

case "$engine" in
    fcitx)
        module=fcitx5
        fcitx5-remote -o
        fcitx5-remote -s pinyin
        sleep .4
        test "$(fcitx5-remote)" = 2
        ;;
    ibus)
        # Some IBus releases return 1 even after switching. Verify the active engine.
        module=ibus
        ibus engine libpinyin || :
        sleep .4
        test "$(ibus engine)" = libpinyin
        ;;
    explicit)
        grep -zFxq "GTK_IM_MODULE_FILE=$GTK_IM_MODULE_FILE" "/proc/$app/environ"
        grep -zFxq "GTK_IM_MODULE=$GTK_IM_MODULE" "/proc/$app/environ"
        ;;
esac

expected=nihao
if [[ "$engine" == fcitx || "$engine" == ibus ]]; then
    grep -m1 -E "/appimage_extracted_.*/im-$module\.so" "/proc/$app/maps"
    # Enter commits raw pinyin. Space then selects the first candidate.
    xdotool key --delay 120 n i h a o sleep .4 key Return sleep .6
    check_tasks
    xdotool key --delay 120 n i h a o sleep .4 key space sleep .4
    check_tasks
    expected=nihao你好
else
    xdotool key --delay 100 n i h a o
fi
xdotool key Return sleep 1
check_tasks "$expected"
