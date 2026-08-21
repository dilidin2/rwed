#!/usr/bin/env bash
# rwed M1 exit gate — toggle race test (SPEC §9).
#
#   1. 20× fast double-invocations of `rwed`: at most one session at any
#      time. After each pair the system must return to idle (the second
#      invocation commits the first, which exits — no speech → silent).
#   2. kill -9 the session mid-recording, then re-toggle → the next
#      session starts cleanly (flock auto-release, SPEC §4.2).
#
# Usage:  scripts/race-test.sh        (uses target/release/rwed)
#         RWED=/path/to/rwed scripts/race-test.sh
#
# Needs a working microphone only for the kill -9 leg to have something
# alive to kill; a broken mic just makes the session exit early.
set -u

RWED="${RWED:-$(cd "$(dirname "$0")/.." && pwd)/target/release/rwed}"
RUNTIME="${XDG_RUNTIME_DIR:-/tmp/$(id -u)}/rwed"
PAIRS=20
fails=0

fail() { echo "FAIL: $*"; fails=$((fails + 1)); }
ok()   { echo "  ok: $*"; }

status_is() { # $1 = idle|recording
    local out
    out="$("$RWED" status 2>&1)"
    case "$1" in
        idle)      [[ "$out" == "idle"* ]] ;;
        recording) [[ "$out" == "recording:"* ]] ;;
    esac
}

wait_idle() { # $1 = timeout seconds
    local deadline=$((SECONDS + $1))
    while ! status_is idle; do
        (( SECONDS >= deadline )) && return 1
        sleep 0.2
    done
    return 0
}

echo "== rwed race test — binary: $RWED"
if ! "$RWED" status >/dev/null 2>&1; then
    echo "cannot run '$RWED' status — build it first (cargo build --release)"
    exit 2
fi

# Pre-warm the pipeline: the *first* transcription compiles the Vulkan
# shaders, which can take tens of seconds and would eat the pair idle
# timeouts. `rwed test` runs the full model+inference path without a mic.
echo "-- pre-warm (model load + inference)"
"$RWED" test >/dev/null 2>&1 || true

# --- 1. fast double-invocations ------------------------------------------
echo "-- double-toggle pairs: $PAIRS"
for i in $(seq 1 "$PAIRS"); do
    if [[ -f "$RUNTIME/active" ]]; then
        fail "pair $i: stale 'active' file before start"
    fi
    "$RWED" >/dev/null 2>&1 &
    "$RWED" >/dev/null 2>&1 &
    wait
    if ! wait_idle 10; then
        fail "pair $i: not idle 10 s after the pair (double recorder?)"
        break
    fi
    if [[ -f "$RUNTIME/active" ]]; then
        fail "pair $i: 'active' file left behind"
    fi
done
if (( fails == 0 )); then
    ok "all $PAIRS pairs returned to idle, no orphans"
fi

# --- 2. kill -9 mid-recording, clean restart -----------------------------
echo "-- kill -9 recovery"
"$RWED" >/dev/null 2>&1
sleep 0.5
if ! status_is recording; then
    fail "session did not start after 'rwed'"
else
    pid=$("$RWED" status 2>/dev/null | sed -n 's/.*pid=\([0-9]*\).*/\1/p')
    if [[ -z "${pid:-}" ]]; then
        fail "could not parse the session pid from 'rwed status'"
    else
        kill -9 "$pid" 2>/dev/null
        if wait_idle 5; then
            ok "flock released automatically after kill -9 (pid $pid)"
        else
            fail "lock still held 5 s after kill -9"
        fi
        # The stale 'active' file (if any) is cleaned by the next start.
        "$RWED" >/dev/null 2>&1
        sleep 0.5
        if status_is recording; then
            ok "re-toggle starts a fresh session cleanly"
            "$RWED" cancel >/dev/null 2>&1
            if wait_idle 5; then ok "cancel reaches idle"; else fail "cancel did not reach idle"; fi
        else
            fail "re-toggle did not start a session after kill -9"
        fi
    fi
fi

echo
if (( fails > 0 )); then
    echo "RACE TEST: $fails failure(s)"
    exit 1
fi
echo "RACE TEST: all green"
