#!/bin/bash
# 蓝牙 vs Wi-Fi 真机测量（Mac 上跑）。只在没人用电脑时跑：键鼠空闲不到 MINIDLE 秒就退出。
# 用法：bash mac-run.sh <输出目录> [场景...]   场景：idle download upload watch heavy outage
set -u
OUT="${1:-$HOME/ulpc-bt-vs-wifi}"; shift || true
SC="${*:-idle download upload watch heavy}"
MINIDLE="${MINIDLE:-180}"
A="/Applications/UltraLinking Multi PC.app/Contents/MacOS/ultralinking"
[ -x "$A" ] || A="$HOME/Applications/UltraLinking Multi PC.app/Contents/MacOS/ultralinking"
mkdir -p "$OUT"
idle() { ioreg -c IOHIDSystem | awk '/HIDIdleTime/ {print int($NF/1000000000); exit}'; }
guard() {
  local s; s=$(idle)
  if pgrep -qi "League|Riot"; then echo "game running, stop" | tee -a "$OUT/log.txt"; exit 3; fi
  if [ "$s" -lt "$MINIDLE" ]; then echo "$(date -u +%T) user active (idle ${s}s), stop" | tee -a "$OUT/log.txt"; exit 2; fi
}
probe() { # 名字 秒 [--watch] → 文件
  local f="$OUT/$1.json"; shift
  echo "$(date -u +%T) probe $*" >> "$OUT/log.txt"
  "$A" probe "$@" > "$f" 2>&1
}
DL="https://speed.cloudflare.com/__down?bytes=4000000000"
echo "$(date -u +%FT%T) start build=$("$A" version)" >> "$OUT/log.txt"
"$A" devices > "$OUT/devices.json"
system_profiler SPAirPortDataType 2>/dev/null | sed -n '/Current Network Information/,/Other Local/p' | head -14 > "$OUT/wifi.txt"
for s in $SC; do
  guard
  case $s in
    idle)     probe idle-td TRUE_DRAGON 60; guard; probe idle-lz LEXZEON 60 ;;
    download) curl -s -o /dev/null --max-time 70 "$DL" & P=$!; sleep 3; probe download-td TRUE_DRAGON 60; kill $P 2>/dev/null ;;
    upload)   (head -c 3000000000 /dev/zero | curl -s -o /dev/null --max-time 70 -X POST --data-binary @- https://speed.cloudflare.com/__up) & P=$!; sleep 3; probe upload-td TRUE_DRAGON 60; kill $P 2>/dev/null; pkill -f "speed.cloudflare.com/__up" ;;
    watch)    probe watch-td TRUE_DRAGON 60 --watch ;;
    heavy)    curl -s -o /dev/null --max-time 70 "$DL" & P=$!; sleep 3; probe heavy-lz LEXZEON 60 --watch; kill $P 2>/dev/null ;;
    outage)   # Wi-Fi 关 8 秒再开（远程会话会断，结果写文件）
              ( "$A" probe TRUE_DRAGON 40 > "$OUT/outage-td.json" 2>&1 ) & P=$!
              sleep 10; networksetup -setairportpower en1 off; sleep 8; networksetup -setairportpower en1 on; wait $P ;;
  esac
done
"$A" status > "$OUT/status-end.json"
echo "$(date -u +%FT%T) done" >> "$OUT/log.txt"
