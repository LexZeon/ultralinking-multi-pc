# 像 AI 助手那样在这台 Windows 上干活：开自己的窗口、按坐标找窗口和控件、点击、打字、滚轮、快捷键、截图。
# 遮罩开着和没开各跑一遍，结果应该一样。只碰自己开的窗口，结束时把光标放回原处。
# 用法：powershell -File scripts/test/agent_windows.ps1 [-Masked] [-Hold 秒]（Masked：这一遍应该遮着；Hold：中间等一段，看窗口位置、分辨率、焦点变没变）
param([int]$Hold = 0, [switch]$Masked)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -AssemblyName System.Windows.Forms, System.Drawing, UIAutomationClient, UIAutomationTypes, WindowsBase
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class U {
  [StructLayout(LayoutKind.Sequential)] public struct P { public int X, Y; }
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(P p);
  [DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr h, uint f);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern IntPtr FindWindow(string c, string t);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, int d, UIntPtr e);
  [DllImport("user32.dll")] public static extern void keybd_event(byte k, byte s, uint f, UIntPtr e);
}
'@
[void][U]::SetProcessDPIAware()
$script:bad = 0
function Check($ok, $what) { if ($ok) { "ok   $what" } else { "FAIL $what"; $script:bad++ } }
function Pump($ms) { $t = [Diagnostics.Stopwatch]::StartNew(); while ($t.ElapsedMilliseconds -lt $ms) { [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 5 } }
function Center($c) { $r = $c.RectangleToScreen($c.ClientRectangle); New-Object U+P -Property @{ X = $r.X + [int]($r.Width / 2); Y = $r.Y + [int]($r.Height / 2) } }
function Click($c) { $p = Center $c; [void][U]::SetCursorPos($p.X, $p.Y); Pump 60; [U]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero); Pump 40; [U]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero); Pump 150 }
function Key([byte[]]$ks) { foreach ($k in $ks) { [U]::keybd_event($k, 0, [int]($k -eq 0x24), [UIntPtr]::Zero) }; Pump 20; [array]::Reverse($ks); foreach ($k in $ks) { [U]::keybd_event($k, 0, (2 + ($k -eq 0x24)), [UIntPtr]::Zero) }; Pump 30 }
function Shot($c) {
  $r = $c.RectangleToScreen($c.ClientRectangle)
  $b = New-Object Drawing.Bitmap $r.Width, $r.Height
  $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen($r.Location, [Drawing.Point]::Empty, $r.Size); $g.Dispose()
  $b.GetPixel(10, 10); $b.Dispose()
}

$old = [Windows.Forms.Cursor]::Position
$mask = [U]::FindWindow('UltraLinkingMask', [NullString]::Value) -ne [IntPtr]::Zero
Check ($mask -eq [bool]$Masked) "遮罩窗口$(if ($mask) { '在' } else { '不在' })"
$wa = [Windows.Forms.Screen]::PrimaryScreen.WorkingArea
$f = New-Object Windows.Forms.Form -Property @{ Text = 'UltraLinking agent test'; StartPosition = 'Manual'; Location = (New-Object Drawing.Point ($wa.X + 80), ($wa.Y + 80)); ClientSize = (New-Object Drawing.Size 520, 320); BackColor = [Drawing.Color]::FromArgb(0, 200, 0) }
$btn = New-Object Windows.Forms.Button -Property @{ Text = 'go'; Name = 'go'; Bounds = (New-Object Drawing.Rectangle 200, 60, 120, 50) }
$box = New-Object Windows.Forms.TextBox -Property @{ Bounds = (New-Object Drawing.Rectangle 100, 160, 320, 30) }
$f.Controls.AddRange(@($btn, $box))
$script:clicks = 0; $script:wheel = 0; $script:escs = 0
$btn.add_Click({ $script:clicks++ })
$f.add_MouseWheel({ $script:wheel += $_.Delta })
$box.add_KeyDown({ if ($_.KeyCode -eq 'Escape' -and $_.Shift) { $script:escs++ } })
try {
  $f.TopMost = $true; $f.Show(); Pump 600; $f.TopMost = $false; Pump 100
  $p = Center $btn
  $h = [U]::WindowFromPoint($p)
  Check ($h -eq $btn.Handle) '按坐标找到的窗口是测试窗口的按钮'
  $e = [Windows.Automation.AutomationElement]::FromPoint((New-Object Windows.Point $p.X, $p.Y))
  Check ($e.Current.Name -eq 'go') "按坐标找到的界面元素是按钮（$($e.Current.Name)）"
  Click $btn; Click $btn
  Check ($script:clicks -eq 2) "点两下按钮，收到 $($script:clicks) 下"
  Click $box
  Check ([U]::GetForegroundWindow() -eq $f.Handle) '点过之后测试窗口在前台、有焦点'
  foreach ($k in [Text.Encoding]::ASCII.GetBytes('HELLO123')) { Key @($k) }
  Check ($box.Text -eq 'hello123' -or $box.Text -eq 'HELLO123') "打字：$($box.Text)"
  Key @(0x10, 0x24); Key @(0x11, 0x58); Pump 100
  Check ($box.Text -eq '') '快捷键 Shift+Home、Ctrl+X'
  Key @(0x10, 0x1B)
  Check ($script:escs -eq 1) '程序合成的 Shift+Esc 照常给到程序'
  $p = Center $btn; [void][U]::SetCursorPos($p.X, $p.Y + 200); Pump 60; [U]::mouse_event(0x800, 0, 0, 120, [UIntPtr]::Zero); Pump 150
  Check ($script:wheel -ne 0) "滚轮 $($script:wheel)"
  $c = Shot $f
  Check ($c.G -gt 150 -and $c.R -lt 60) "截图里是测试窗口的绿色（$($c.R),$($c.G),$($c.B)）"
  $f.BackColor = [Drawing.Color]::FromArgb(0, 0, 220); Pump 300
  $c = Shot $f
  Check ($c.B -gt 150 -and $c.G -lt 60) "窗口变色后截图跟着变（$($c.R),$($c.G),$($c.B)）"
  if ($Hold -gt 0) {
    $was = "$($f.Bounds) $([Windows.Forms.Screen]::AllScreens | ForEach-Object { "$($_.DeviceName) $($_.Bounds)" })"
    Pump ($Hold * 1000)
    $now = "$($f.Bounds) $([Windows.Forms.Screen]::AllScreens | ForEach-Object { "$($_.DeviceName) $($_.Bounds)" })"
    Check ($was -eq $now) "$Hold 秒后窗口位置、屏幕和分辨率没变"
    if ($was -ne $now) { "info 之前 $was"; "info 之后 $now" }
    $n = $script:clicks; Click $btn
    Check ($script:clicks -eq $n + 1) "$Hold 秒后还点得动"
  }
  Check ($mask -eq ([U]::FindWindow('UltraLinkingMask', [NullString]::Value) -ne [IntPtr]::Zero)) '遮罩状态中途没变'
} finally {
  $f.Close(); [Windows.Forms.Cursor]::Position = $old
}
exit $script:bad
