# 真机测试「键盘跟着最后一次真实点击走」的 Windows 一侧（对应用户报的 bug：
# 用 Windows 的鼠标点了 Mac 的界面，Mac 键盘的输入还在 Windows）。
# 用 SendInput 发普通（不带 UltraLinking 标记的）事件，钩子会把它当成真人操作。
# 步骤：自建一个测试文本框 → 真点一下、打 "a"（应留在本机）→ 鼠标推出最左屏左边到 Mac →
# 在 Mac 上点一下、打 "zq"（应到 Mac）→ 本机文本框仍只有 "a"。鼠标留在 Mac 上，测试窗口关掉。
# 用法：powershell -ExecutionPolicy Bypass -File scripts\test\win-kb-follow.ps1 [-Y 700] [-NoCross]
param([int]$Y = 700, [switch]$NoCross, [int]$MinIdle = 60000, [string]$JustType = '')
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
  static void M(int dx, int dy, uint f) { var a = new IN[1]; a[0].type = 0; a[0].mi.dx = dx; a[0].mi.dy = dy; a[0].mi.flags = f; SendInput(1, a, Marshal.SizeOf(typeof(IN))); }
  public static void Move(int dx, int dy) { M(dx, dy, 1); }
  public static void Down() { M(0, 0, 2); }
  public static void Up() { M(0, 0, 4); }
  public static void Key(ushort vk, ushort sc, bool up) { var a = new IN[1]; a[0].type = 1; a[0].ki.vk = vk; a[0].ki.scan = sc; a[0].ki.flags = up ? 2u : 0u; SendInput(1, a, Marshal.SizeOf(typeof(IN))); }
  public static string Pos() { P p; GetCursorPos(out p); return p.x + "," + p.y; }
}
"@
$exe = Join-Path $env:LOCALAPPDATA 'UltraLinking Multi PC\ultralinking.exe'
function Pump([int]$ms) { $t = [Diagnostics.Stopwatch]::StartNew(); while ($t.ElapsedMilliseconds -lt $ms) { [System.Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 10 } }
function Status {
  $o = Join-Path $env:TEMP 'ulpc-kbtest-status.json'
  Start-Process -FilePath $exe -ArgumentList 'status' -RedirectStandardOutput $o -NoNewWindow -Wait
  $j = Get-Content $o -Raw | ConvertFrom-Json
  Remove-Item $o -ErrorAction SilentlyContinue
  if ($j.status) { $j = $j.status }
  "focus=$($j.focus | ConvertTo-Json -Compress) controlledBy=$($j.controlledBy) keyboard=$($j.keyboard | ConvertTo-Json -Compress) edgeLast=$($j.edge.last | ConvertTo-Json -Compress)"
}
function Send-Letters([string]$s) {
  foreach ($c in $s.ToUpper().ToCharArray()) {
    $vk = [uint16][char]$c
    $sc = @{ A = 0x1E; Z = 0x2C; Q = 0x10; W = 0x11; X = 0x2D; K = 0x25; J = 0x24 }[[string]$c]
    [U]::Key($vk, $sc, $false); Pump 30; [U]::Key($vk, $sc, $true); Pump 30
  }
}
function Click { [U]::Down(); Pump 40; [U]::Up(); Pump 150 }

$idle = [U]::IdleMs()
"idle ${idle}ms"
if ($idle -lt $MinIdle) { "ABORT: someone used this computer in the last minute"; exit 2 }
"before: $(Status)"
if (-not $JustType) {
# 上次测试留下的「键鼠在别的电脑上」先收回，本机的点击才是点在本机
Start-Process -FilePath $exe -ArgumentList 'release' -NoNewWindow -Wait -RedirectStandardOutput (Join-Path $env:TEMP 'ulpc-kbtest-rel.json'); Start-Sleep -Milliseconds 300
"after release: $(Status)"
}

$s = [System.Windows.Forms.Screen]::AllScreens | Sort-Object { $_.Bounds.X } | Select-Object -First 1
$b = $s.Bounds
$f = New-Object System.Windows.Forms.Form
$f.Text = 'UltraLinking keyboard test'; $f.StartPosition = 'Manual'; $f.TopMost = $true
$f.SetBounds($b.X + 300, $b.Y + 200, 500, 200)
$tb = New-Object System.Windows.Forms.TextBox; $tb.Multiline = $true; $tb.Dock = 'Fill'
$f.Controls.Add($tb); $f.Show(); Pump 500

# 只打字、不点（反方向测试：Mac 上刚点过，本机键盘应该跟去 Mac，本机文本框收不到）
# 测试窗口由脚本切到前台（不是鼠标点的），万一键盘没跟走，字也只会打进这个测试框
if ($JustType) {
  $f.Activate(); $tb.Focus() | Out-Null; Pump 300
  "justType before: $(Status)"
  Send-Letters $JustType; Pump 500
  "justType '$JustType': textbox='$($tb.Text)' (should be empty)  $(Status)"
  $f.Close(); $f.Dispose(); "done"; exit 0
}

# 1) 本机真点一下，本机键盘打 "a"：应进本机文本框
[U]::SetCursorPos($b.X + 550, $b.Y + 300) | Out-Null; Pump 100
Click
Send-Letters 'a'; Pump 300
"1 local click+type: textbox='$($tb.Text)'  $(Status)"

if (-not $NoCross) {
  # 2) 鼠标推出最左屏左边，到 Mac
  [U]::SetCursorPos($b.X + 60, $b.Y + [Math]::Min($Y, $b.Height - 50)) | Out-Null; Pump 100
  for ($i = 0; $i -lt 25; $i++) { [U]::Move(-20, 0); Pump 15 }
  for ($i = 0; $i -lt 20; $i++) { [U]::Move(-10, 0); Pump 15 }
  Pump 300
  "2 crossed: pos=$([U]::Pos())  $(Status)"
  # 3) 在 Mac 上点一下（落在 Mac 右半边的测试文本窗口里），打 "zq"：应进 Mac，不进本机
  $t0 = [Diagnostics.Stopwatch]::StartNew()
  Click
  Send-Letters 'zq'; Pump 500
  "3 click on Mac + type: textbox='$($tb.Text)' (should still be 'a')  $(Status)"
}
$f.Close(); $f.Dispose()
"done"
