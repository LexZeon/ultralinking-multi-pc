# 真机测试：在 Windows 上模拟「把鼠标推出最左边那块屏的左边」，再按 Ctrl+Alt+Esc 急停回来。
# 用 SendInput 发普通（不带 UltraLinking 标记的）事件，钩子会把它当成真人操作。
# 用法：powershell -ExecutionPolicy Bypass -File scripts\test\win-edge-push.ps1 [-Y 900]
param([int]$Y = 900, [int]$Pushes = 25, [int]$Forward = 20)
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
  public static void Move(int dx, int dy) { var a = new IN[1]; a[0].type = 0; a[0].mi.dx = dx; a[0].mi.dy = dy; a[0].mi.flags = 1; SendInput(1, a, Marshal.SizeOf(typeof(IN))); }
  // 和真键盘一样同时带键码和扫描码（只带扫描码时有的机器上钩子认不出）
  public static void Key(ushort vk, ushort sc, bool up) { var a = new IN[1]; a[0].type = 1; a[0].ki.vk = vk; a[0].ki.scan = sc; a[0].ki.flags = up ? 2u : 0u; SendInput(1, a, Marshal.SizeOf(typeof(IN))); }
  public static string Pos() { P p; GetCursorPos(out p); return p.x + "," + p.y; }
}
"@
$s = [System.Windows.Forms.Screen]::AllScreens | Sort-Object { $_.Bounds.X } | Select-Object -First 1
$b = $s.Bounds
$y = $b.Y + [Math]::Min($Y, $b.Height - 50)
[U]::SetCursorPos($b.X + 60, $y) | Out-Null
Start-Sleep -Milliseconds 100
"start  $([U]::Pos())  leftmost screen $($b.X),$($b.Y) $($b.Width)x$($b.Height)"
for ($i = 0; $i -lt $Pushes; $i++) { [U]::Move(-20, 0); Start-Sleep -Milliseconds 15 }
"after push  $([U]::Pos())"
for ($i = 0; $i -lt $Forward; $i++) { [U]::Move(-10, 3); Start-Sleep -Milliseconds 15 }
"after forward  $([U]::Pos())"
Start-Sleep -Milliseconds 300
# 急停：Ctrl+Alt+Esc
[U]::Key(0x11, 0x1D, $false); [U]::Key(0x12, 0x38, $false); [U]::Key(0x1B, 0x01, $false)
Start-Sleep -Milliseconds 50
[U]::Key(0x1B, 0x01, $true); [U]::Key(0x12, 0x38, $true); [U]::Key(0x11, 0x1D, $true)
Start-Sleep -Milliseconds 300
"after escape  $([U]::Pos())"
