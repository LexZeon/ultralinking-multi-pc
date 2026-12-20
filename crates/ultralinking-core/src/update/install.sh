#!/bin/bash
# UltraLinking Multi PC self-update on macOS (written and started by the app).
# Waits for the app to exit, unpacks the new .app, signs it with this Mac's fixed local
# signature (same as scripts/install.sh, so Accessibility / Screen Recording stay granted),
# moves the old app aside, puts the new one in place, opens it and waits for it to report
# healthy (file "ok" = new tag). No report in 90 s: put the old app back and open it.
# Args: app-pid archive bundle work-dir tag check(1/0)
APP_PID="$1"; ARCHIVE="$2"; BUNDLE="$3"; DIR="$4"; TAG="$5"; CHECK="${6:-1}"
OPEN="${UL_OPEN:-open}"
WAIT="${UL_HEALTH_WAIT:-90}"
CFG="$(dirname "$DIR")"
log() { echo "$(date +%s)000 $*" >> "$DIR/update.log"; }
result() {
  printf '{"tag":"%s","ok":%s,"reason":"%s","t":%s000}\n' "$TAG" "$1" "$2" "$(date +%s)" > "$DIR/result.json"
  log "result ok=$1 reason=$2"
}
launch() {
  for _ in 1 2 3 4 5; do
    "$OPEN" "$BUNDLE" 2>>"$DIR/update.log" && return 0
    sleep 1
  done
  return 1
}
stop_app() {
  pkill -f "$BUNDLE/Contents/MacOS/" 2>/dev/null
  sleep 0.5
}

# Only one copy at a time (a stale lock older than 10 minutes is from a copy that died)
LOCK="$DIR/lock"
find "$LOCK" -maxdepth 0 -mmin +10 -exec rm -rf {} \; 2>/dev/null
if ! mkdir "$LOCK" 2>/dev/null; then log "another update is running, exit"; exit 0; fi
trap 'rm -rf "$LOCK"' EXIT
log "start tag=$TAG pid=$APP_PID bundle=$BUNDLE check=$CHECK"
for _ in $(seq 1 66); do kill -0 "$APP_PID" 2>/dev/null || break; sleep 0.3; done
kill -9 "$APP_PID" 2>/dev/null
stop_app

STAGE="$DIR/stage.$$"
rm -rf "$STAGE"; mkdir -p "$STAGE"
if ! tar -xzf "$ARCHIVE" -C "$STAGE" 2>>"$DIR/update.log"; then
  result false unpack; launch; exit 1
fi
NEW="$(find "$STAGE" -maxdepth 2 -name '*.app' -type d | head -1)"
if [ -z "$NEW" ]; then result false unpack; launch; exit 1; fi
xattr -dr com.apple.quarantine "$NEW" 2>/dev/null

# Same fixed local signature as scripts/install.sh. If the old app has it and the new one
# can't get it, stop here: an unsigned copy would lose Accessibility without anyone noticing.
KC="$CFG/signing/signing.keychain-db"
PASS="$CFG/signing/keychain.pass"
old_stable=0
[[ "$(codesign -d -r- "$BUNDLE" 2>&1)" == *"certificate leaf"* ]] && old_stable=1
signed=0
if [ "${UL_SKIP_SIGN:-0}" = 1 ]; then
  signed=1
elif [ -f "$KC" ] && [ -f "$PASS" ]; then
  security unlock-keychain -p "$(cat "$PASS")" "$KC" >/dev/null 2>&1
  sha="$(security find-certificate -a -c "UltraLinking Local Signing" -Z "$KC" 2>/dev/null | awk '/SHA-1 hash:/{print $3; exit}')"
  if [ -n "$sha" ] && codesign --force --deep --keychain "$KC" --sign "$sha" --identifier dev.ultralinking.multipc "$NEW" 2>>"$DIR/update.log" \
     && [[ "$(codesign -d -r- "$NEW" 2>&1)" == *"certificate leaf"* ]]; then
    signed=1
  fi
fi
if [ "$signed" = 0 ] && [ "$old_stable" = 1 ]; then
  rm -rf "$STAGE"; result false sign; launch; exit 1
fi
log "signed=$signed old_stable=$old_stable"

BAK="$DIR/backup"
rm -rf "$BAK"; mkdir -p "$BAK"
if ! mv "$BUNDLE" "$BAK/" 2>>"$DIR/update.log"; then
  rm -rf "$STAGE"; result false moveOld; launch; exit 1
fi
OLD="$BAK/$(basename "$BUNDLE")"
if ! mv "$NEW" "$BUNDLE" 2>>"$DIR/update.log"; then
  mv "$OLD" "$BUNDLE"; rm -rf "$STAGE"; result false moveNew; launch; exit 1
fi
rm -rf "$STAGE"
rm -f "$DIR/ok"
sleep 1
launch
ok=1
why=ok
if [ "$CHECK" = 1 ]; then
  ok=0; why=noHealth
  for _ in $(seq 1 "$WAIT"); do
    sleep 1
    if [ "$(cat "$DIR/ok" 2>/dev/null)" = "$TAG" ]; then ok=1; why=ok; break; fi
  done
fi
if [ "$ok" = 1 ]; then
  result true ok
  rm -f "$ARCHIVE"
  exit 0
fi
log "rolling back"
stop_app
rm -rf "$DIR/failed"; mkdir -p "$DIR/failed"
mv "$BUNDLE" "$DIR/failed/" 2>>"$DIR/update.log" || rm -rf "$BUNDLE"
if mv "$OLD" "$BUNDLE" 2>>"$DIR/update.log"; then result false "$why"; else result false rollback; fi
launch
exit 1
