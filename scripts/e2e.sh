#!/usr/bin/env bash
# rwed end-to-end: whole-pipeline verification on one machine (U3).
#
# Steps: release build -> rwed doctor (compositor + model present) ->
# 5 s of generated silence must yield no text -> live agreement between
# the app_id doctor reports and `niri msg -j focused-window` ->
# fixture-speech transcription smoke when a model is installed.
# Exits non-zero if any step fails; every step runs, failures accumulate.
#
# Usage: bash scripts/e2e.sh
set -u
cd "$(dirname "$0")/.." || exit 1

FAIL=0
ok()   { printf '[pass] %s\n' "$1"; }
bad()  { printf '[FAIL] %s\n' "$1" >&2; FAIL=1; }
skip() { printf '[skip] %s\n' "$1"; }

# --- 1. release build --------------------------------------------------------
if cargo build --release --quiet; then
    ok "release build"
else
    bad "release build failed"
    exit 1
fi
BIN=./target/release/rwed

# --- 2. doctor: compositor + model -------------------------------------------
DOC=$("$BIN" doctor 2>&1)
RC=$?
CLEAN=$(printf '%s\n' "$DOC" | sed 's/\x1b\[[0-9;]*m//g')
if [ "$RC" -eq 0 ]; then
    ok "doctor all green (rc=0)"
else
    bad "doctor rc=$RC"
    printf '%s\n' "$CLEAN" >&2
fi
case "$CLEAN" in
    *"niri IPC reachable"*|*"swaymsg reachable"*) ok "compositor check present" ;;
    *) bad "doctor reports no reachable compositor" ;;
esac
case "$CLEAN" in
    *"model present:"*) ok "model present" ;;
    *) bad "doctor reports no model" ;;
esac

# --- 3. silence produces no text ----------------------------------------------
if command -v ffmpeg >/dev/null 2>&1; then
    SIL=$(mktemp /tmp/rwed-e2e-silence-XXXX.wav)
    if ffmpeg -hide_banner -loglevel error -y -f lavfi -i anullsrc=r=16000:cl=mono -t 5 -c:a pcm_s16le "$SIL" 2>/dev/null; then
        OUT=$("$BIN" test "$SIL" 2>&1)
        RC=$?
        if [ "$RC" -eq 0 ] && printf '%s\n' "$OUT" | grep -q 'discarded\|raw        : ""'; then
            ok "silence guard (5 s silence -> no text)"
        else
            bad "silence produced text or failed (rc=$RC):"
            printf '%s\n' "$OUT" >&2
        fi
    else
        bad "could not generate the silence fixture with ffmpeg"
    fi
    rm -f "$SIL"
else
    bad "ffmpeg missing — cannot generate the silence fixture"
fi

# --- 4. live focused-app agreement -------------------------------------------
if [ -n "${NIRI_SOCKET:-}" ] && command -v niri >/dev/null 2>&1 && command -v jq >/dev/null 2>&1; then
    GT=$(niri msg -j focused-window 2>/dev/null | jq -r '.app_id // empty')
    RP=$(printf '%s\n' "$CLEAN" | sed -n 's/^.*focused window app_id: \(.*\)$/\1/p' | head -1)
    if [ -n "$GT" ] && [ "$GT" = "$RP" ]; then
        ok "focused app_id agrees with niri ($GT)"
    else
        bad "app_id mismatch: doctor='$RP' niri='$GT'"
    fi
else
    skip "focused-app agreement (no NIRI_SOCKET, niri or jq)"
fi

# --- 5. fixture-speech smoke when a model is installed -------------------------
MODELS="$HOME/.local/share/rwed/models"
if [ -d "$MODELS" ] && [ -n "$(ls -A "$MODELS" 2>/dev/null)" ]; then
    FIX=tests/fixtures/it_speech.wav
    if [ ! -f "$FIX" ]; then
        bad "model installed but fixture missing: $FIX"
    else
        OUT=$("$BIN" test "$FIX" 2>&1)
        RC=$?
        RAW=$(printf '%s\n' "$OUT" | sed -n 's/.*raw *: *"\(.*\)".*/\1/p' | head -1)
        if [ "$RC" -eq 0 ] && [ -n "$RAW" ]; then
            ok "fixture transcription (raw non-empty)"
        else
            bad "fixture smoke failed (rc=$RC, raw='$RAW')"
            printf '%s\n' "$OUT" >&2
        fi
    fi
else
    skip "fixture transcription (no model installed)"
fi

echo
if [ "$FAIL" -eq 0 ]; then
    echo "e2e: all steps passed"
else
    echo "e2e: FAILURES above" >&2
fi
exit "$FAIL"