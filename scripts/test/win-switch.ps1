# 真机测试：热键直达、锁住光标、找光标、过屏边的「停一下 / 连推两下 / 四角」（Windows 一侧）。
# 用 SendInput 发普通（不带 UltraLinking 标记的）事件，钩子会把它当成真人按键和移动。
# 每一步打印本机 status；别的电脑上亮没亮圈，在那台跑 `ultralinking status` 看 rings / lastRing。
# 用法：powershell -ExecutionPolicy Bypass -File scripts\test\win-switch.ps1 [-MinIdle 60000] [-Only hotkeys,lock,find,dwell,double,corner]
param([int]$MinIdle = 60000, [string]$Only = 'hotkeys,find,lock,dwell,double,corner')
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class U {
  [StructLayout(LayoutKind.Sequential)] public struct MI { public int dx; public int dy; public uint data; public uint flags; public uint time; public IntPtr extra; }
  [StructLayout(LayoutKind.Sequential)] public struct KI { public ushort vk; public ushort scan; public uint flags; public uint time; public IntPtr extra; }
  [StructLayout(LayoutKind.Explicit)] public struct IN { [FieldOffset(0)] public uint type; [FieldOffset(8)] public MI mi; [FieldOffset(8)] public KI ki; }
  [DllImport("user32.dll")] public static extern uint SendInput(uint n, IN[] i, int size);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [StructLayout(LayoutKind.Sequential)] public struct P { public int x; public int y; }
  [DllImport("user32.dll")] public static extern bool GetCursorPos(out P p);
  [StructLayout(LayoutKind.Sequential)] public struct LII { public uint size; public uint time; }
  [DllImport("user32.dll")] public static extern bool GetLastInputInfo(ref LII l);
  public static uint IdleMs() { var l = new LII(); l.size = 8; GetLastInputInfo(ref l); return (uint)Environment.TickCount - l.time; }
  public static void Move(int dx, int dy) { var a = new IN[1]; a[0].type = 0; a[0].mi.dx = dx; a[0].mi.dy = dy; a[0].mi.flags = 1; SendInput(1, a, Marshal.SizeOf(typeof(IN))); }
  public static void Key(ushort vk, ushort sc, bool up) { var a = new IN[1]; a[0].type = 1; a[0].ki.vk = vk; a[0].ki.scan = sc; a[0].ki.flags = up ? 2u : 0u; SendInput(1, a, Marshal.SizeOf(typeof(IN))); }
  public static string Pos() { P p; GetCursorPos(out p); return p.x + "," + p.y; }
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
}
"@
# 和 UltraLinking 一样用物理像素（缩放不是 100% 时 SetCursorPos 不然会按逻辑坐标放错地方）
[U]::SetProcessDPIAware() | Out-Null
$exe = Join-Path $env:LOCALAPPDATA 'UltraLinking Multi PC\ultralinking.exe'
$steps = $Only -split ','
function Run([string[]]$a) {
  $o = Join-Path $env:TEMP "ulpc-sw-$([guid]::NewGuid()).json"
  Start-Process -FilePath $exe -ArgumentList $a -RedirectStandardOutput $o -NoNewWindow -Wait
  $j = Get-Content $o -Raw -Encoding UTF8 | ConvertFrom-Json
  Remove-Item $o -ErrorAction SilentlyContinue
  $j
}
function St { $j = Run @('status'); if ($j.status) { $j.status } else { $j } }
function Line { $s = St; "focus=$($s.focus) locked=$($s.locked) rings=$($s.rings)/$($s.lastRing) edge=$($s.edge.last) pos=$([U]::Pos())" }
function Sleep-Ms([int]$ms) { Start-Sleep -Milliseconds $ms }
# Ctrl+Alt+键（vk, 扫描码）
function Hot([uint16]$vk, [uint16]$sc) {
  [U]::Key(0x11, 0x1D, $false); [U]::Key(0x12, 0x38, $false); Sleep-Ms 20
  [U]::Key($vk, $sc, $false); Sleep-Ms 30; [U]::Key($vk, $sc, $true); Sleep-Ms 20
  [U]::Key(0x12, 0x38, $true); [U]::Key(0x11, 0x1D, $true); Sleep-Ms 400
}
function HotNum([int]$n) { Hot (0x30 + $n) (0x01 + $n) }
function CtrlTwice { for ($i = 0; $i -lt 2; $i++) { [U]::Key(0x11, 0x1D, $false); Sleep-Ms 60; [U]::Key(0x11, 0x1D, $true); Sleep-Ms 120 }; Sleep-Ms 300 }
function Check([string]$what, [bool]$ok) { if ($ok) { "  PASS $what" } else { "  FAIL $what"; $script:fails++ } }
$fails = 0

$idle = [U]::IdleMs()
"idle ${idle}ms"
if ($idle -lt $MinIdle) { "ABORT: someone used this computer recently"; exit 2 }
Run @('release') | Out-Null
Sleep-Ms 300
# devices 打印的是数组（PowerShell 5 对数组取 .devices 会得到一串空值）
$raw = Run @('devices')
$devs = if ($raw -is [array]) { $raw } elseif ($raw.devices) { $raw.devices } else { @($raw) }
$me = $devs | Where-Object { $_.local }
$peers = $devs | Where-Object { -not $_.local -and $_.online -and $_.hotkey }
"numbers: " + (($devs | ForEach-Object { "$($_.hotkey)=$($_.name)" }) -join '  ')
"start: $(Line)"

if ($steps -contains 'hotkeys') {
  "== hotkeys"
  foreach ($p in $peers) {
    HotNum $p.hotkey
    $s = St; Check "Ctrl+Alt+$($p.hotkey) -> $($p.name)" ($s.focus -eq $p.id)
  }
  HotNum $me.hotkey
  $s = St; Check "Ctrl+Alt+$($me.hotkey) -> back here" (-not $s.focus)
}

$mac = $peers | Where-Object { $_.os -eq 'macos' } | Select-Object -First 1
if (-not $mac) { $mac = $peers | Select-Object -First 1 }

if ($steps -contains 'find' -and $mac) {
  "== find (look at rings on $($mac.name) before/after)"
  CtrlTwice
  $s = St; Check "double Ctrl here rings here" ($s.lastRing -eq 'find')
  HotNum $mac.hotkey
  "  on $($mac.name): $(Line)"
  CtrlTwice
  "  pressed Ctrl twice on $($mac.name): check its status rings/lastRing=find"
}

if ($steps -contains 'lock' -and $mac) {
  "== lock"
  if ((St).focus -ne $mac.id) { HotNum $mac.hotkey }
  Hot 0x4C 0x26
  $s = St; Check "Ctrl+Alt+L locks" ($s.locked -eq $true)
  foreach ($d in @(@(-1, 0), @(1, 0), @(0, -1), @(0, 1))) { for ($i = 0; $i -lt 40; $i++) { [U]::Move(60 * $d[0], 60 * $d[1]); Sleep-Ms 8 } ; Sleep-Ms 150 }
  $s = St; Check "locked: pushed every edge, still on $($mac.name)" ($s.focus -eq $mac.id)
  Hot 0x4C 0x26
  $s = St; Check "Ctrl+Alt+L again unlocks" ($s.locked -eq $false)
  HotNum $me.hotkey
}

# 本机屏边上的一段通往别的电脑：在中间推
# edges 在 status 的外层（不在 .status 里）；刚切回来时可能还没算好，多试几次
$edge = $null
for ($k = 0; $k -lt 10 -and -not $edge; $k++) { $edge = (Run @('status')).edges | Where-Object { ($_.to - $_.from) -gt 200 } | Select-Object -First 1; if (-not $edge) { Sleep-Ms 300 } }
function EdgePoint([int]$along) {
  $mid = if ($along -ge 0) { $along } else { [int](($edge.from + $edge.to) / 2) }
  switch ($edge.side) { 'left' { @($edge.at, $mid, -1, 0) } 'right' { @($edge.at, $mid, 1, 0) } 'top' { @($mid, $edge.at, 0, -1) } default { @($mid, $edge.at, 0, 1) } }
}
function PlaceAtEdge([int]$along = -1) { $e = EdgePoint $along; [U]::SetCursorPos($e[0] - 30 * $e[2], $e[1] - 30 * $e[3]) | Out-Null; Sleep-Ms 50; for ($i = 0; $i -lt 3; $i++) { [U]::Move(10 * $e[2], 10 * $e[3]); Sleep-Ms 15 }; $e }
if (-not $edge) { "no edge leads to another computer here; skip edge tests" } else {
  "edge: $($edge.side) of $($edge.display) -> $($edge.to_dev)"
  if ($steps -contains 'dwell') {
    "== dwell"
    Run @('pref', 'edgeMode', 'dwell') | Out-Null; Run @('pref', 'edgeDelay', '400') | Out-Null; Sleep-Ms 300
    $e = PlaceAtEdge
    [U]::Move(8 * $e[2], 8 * $e[3]); Sleep-Ms 120
    $s = St; Check "dwell: not across right away (edge=$($s.edge.last))" (-not $s.focus)
    Sleep-Ms 600
    $s = St; Check "dwell: crossed after resting on the edge" ($s.focus -eq $edge.to_dev)
    HotNum $me.hotkey
  }
  if ($steps -contains 'double') {
    "== double"
    Run @('pref', 'edgeMode', 'double') | Out-Null; Sleep-Ms 300
    $e = PlaceAtEdge
    for ($i = 0; $i -lt 10; $i++) { [U]::Move(8 * $e[2], 8 * $e[3]); Sleep-Ms 15 }
    Sleep-Ms 150
    $s = St; Check "double: one long push doesn't cross (edge=$($s.edge.last))" (-not $s.focus)
    if ($s.focus) { HotNum $me.hotkey; Sleep-Ms 900 }
    # 像人手：推一下、退回来、马上再推（中间不查状态，查一次要几百毫秒）
    $e = PlaceAtEdge
    for ($i = 0; $i -lt 3; $i++) { [U]::Move(8 * $e[2], 8 * $e[3]); Sleep-Ms 15 }
    for ($i = 0; $i -lt 3; $i++) { [U]::Move(-10 * $e[2], -10 * $e[3]); Sleep-Ms 15 }
    for ($i = 0; $i -lt 4; $i++) { [U]::Move(10 * $e[2], 10 * $e[3]); Sleep-Ms 15 }
    Sleep-Ms 300
    $s = St; Check "double: push, back off, push again crosses (edge=$($s.edge.last))" ($s.focus -eq $edge.to_dev)
    HotNum $me.hotkey
  }
  if ($steps -contains 'corner') {
    "== corner"
    Run @('pref', 'edgeMode', 'instant') | Out-Null; Sleep-Ms 300
    $scr = [System.Windows.Forms.Screen]::AllScreens | Where-Object { $_.Bounds.Contains((EdgePoint)[0], (EdgePoint)[1]) } | Select-Object -First 1
    $b = $scr.Bounds
    $corner = if ($edge.side -in 'left', 'right') { $b.Y + 4 } else { $b.X + 4 }
    $inside = if ($edge.side -in 'left', 'right') { $edge.from -le $corner } else { $edge.from -le $corner }
    if ($inside) {
      $e = PlaceAtEdge $corner
      for ($i = 0; $i -lt 10; $i++) { [U]::Move(15 * $e[2], 15 * $e[3]); Sleep-Ms 15 }
      Sleep-Ms 200
      $s = St; Check "corner: pushing at the corner doesn't cross (edge=$($s.edge.last))" (-not $s.focus)
    } else { "  corner of this screen is not on the shared edge; skip" }
    $e = PlaceAtEdge; Sleep-Ms 300
    $s = St; Check "instant: middle of the edge crosses" ($s.focus -eq $edge.to_dev)
    HotNum $me.hotkey
  }
  Run @('pref', 'edgeMode', 'instant') | Out-Null
}
[U]::SetCursorPos(400, 400) | Out-Null
"end: $(Line)"
"fails=$fails"
