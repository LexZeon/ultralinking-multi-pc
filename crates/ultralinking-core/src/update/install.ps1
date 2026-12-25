# UltraLinking Multi PC self-update (written and started by the app; ASCII only on purpose).
# Waits for the app to exit, backs up the install folder, runs the NSIS installer silently,
# starts the new version and waits for it to report healthy (file "ok" = new tag).
# No report in 90 s: restore the backup and start the old version again.
param([int]$AppPid, [string]$Setup, [string]$Exe, [string]$Dir, [string]$Tag, [string]$Check = '1')
$ErrorActionPreference = 'Continue'
$log = Join-Path $Dir 'update.log'
function Now { [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() }
function L($m) { Add-Content -LiteralPath $log -Value ("{0} {1}" -f (Now), $m) -Encoding UTF8 }
function Result($ok, $why) {
  $j = @{ tag = $Tag; ok = $ok; reason = $why; t = (Now) } | ConvertTo-Json -Compress
  Set-Content -LiteralPath (Join-Path $Dir 'result.json') -Value $j -Encoding UTF8
  L "result ok=$ok reason=$why"
}
function Running { @(Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.Path -and ($_.Path -ieq $Exe) }) }
function Stop-App { Running | Stop-Process -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 500 }
# The app itself runs without arguments; the same exe with arguments is the command line or the MCP server
# (an assistant may call it at any moment, and an MCP server stays up): those must not stop the new app from starting
function AppRunning {
  $name = Split-Path $Exe -Leaf
  foreach ($p in @(Get-CimInstance Win32_Process -Filter "Name='$name'" -ErrorAction SilentlyContinue)) {
    if (-not $p.ExecutablePath -or $p.ExecutablePath -ine $Exe) { continue }
    $c = "$($p.CommandLine)".Trim()
    if ($c.StartsWith('"' + $Exe + '"', 'OrdinalIgnoreCase')) { $rest = $c.Substring($Exe.Length + 2) }
    elseif ($c.StartsWith($Exe, 'OrdinalIgnoreCase')) { $rest = $c.Substring($Exe.Length) }
    elseif ($c.StartsWith('"')) { $i = $c.IndexOf('"', 1); $rest = if ($i -gt 0) { $c.Substring($i + 1) } else { '' } }
    else { $i = $c.IndexOf(' '); $rest = if ($i -gt 0) { $c.Substring($i) } else { '' } }
    # Flags (autostart and the like) are still the app; a word such as mcp / devices is the command line
    $words = @($rest.Trim() -split '\s+' | Where-Object { $_ -and -not $_.StartsWith('-') })
    if ($words.Count -eq 0) { return $true }
  }
  return $false
}
function Launch {
  if (AppRunning) { return }
  try { Start-Process -FilePath $Exe -WorkingDirectory (Split-Path $Exe) } catch { L "launch failed: $_" }
}

# Only one copy at a time (a stale lock older than 10 minutes is from a copy that died)
$lock = Join-Path $Dir 'lock'
$old = Get-Item -LiteralPath $lock -ErrorAction SilentlyContinue
if ($old -and $old.LastWriteTime -lt (Get-Date).AddMinutes(-10)) { Remove-Item -LiteralPath $lock -Force -ErrorAction SilentlyContinue }
try { $fs = [IO.File]::Open($lock, 'CreateNew', 'Write', 'None'); $fs.Close() } catch { L "another update is running, exit"; exit 0 }
L "start tag=$Tag pid=$AppPid setup=$Setup exe=$Exe check=$Check"
$until = (Get-Date).AddSeconds(20)
while ((Get-Process -Id $AppPid -ErrorAction SilentlyContinue) -and (Get-Date) -lt $until) { Start-Sleep -Milliseconds 300 }
Stop-Process -Id $AppPid -Force -ErrorAction SilentlyContinue
Stop-App

$inst = Split-Path $Exe
$bak = Join-Path $Dir 'backup'
Remove-Item -LiteralPath $bak -Recurse -Force -ErrorAction SilentlyContinue
try {
  Copy-Item -LiteralPath $inst -Destination $bak -Recurse -Force -ErrorAction Stop
} catch {
  L "backup failed: $_"
  Result $false 'backup'
  Remove-Item -LiteralPath $lock -Force -ErrorAction SilentlyContinue
  Launch
  exit 1
}

$ok = $false
$why = 'install'
# A command-line call that started after Stop-App can hold the exe open: stop it and try once more
foreach ($try in 1, 2) {
  try {
    $p = Start-Process -FilePath $Setup -ArgumentList '/S' -Wait -PassThru -ErrorAction Stop
    L "installer exit $($p.ExitCode)"
    $ok = ($p.ExitCode -eq 0) -and (Test-Path -LiteralPath $Exe)
  } catch { L "installer failed: $_" }
  if ($ok) { break }
  if ($try -eq 1) {
    $busy = @(Running | ForEach-Object { $_.Id }) -join ','
    L "installer retry (still running: $busy)"
    Stop-App
    Start-Sleep -Seconds 1
  }
}

if ($ok) {
  Remove-Item -LiteralPath (Join-Path $Dir 'ok') -Force -ErrorAction SilentlyContinue
  Start-Sleep -Seconds 1
  Launch
  if ($Check -eq '1') {
    $ok = $false
    $why = 'noHealth'
    $until = (Get-Date).AddSeconds(90)
    while ((Get-Date) -lt $until) {
      Start-Sleep -Seconds 1
      $m = Get-Content -LiteralPath (Join-Path $Dir 'ok') -Raw -ErrorAction SilentlyContinue
      if ($m -and $m.Trim() -eq $Tag) { $ok = $true; break }
    }
  }
}

if ($ok) {
  Result $true 'ok'
  Remove-Item -LiteralPath $Setup -Force -ErrorAction SilentlyContinue
  Remove-Item -LiteralPath $lock -Force -ErrorAction SilentlyContinue
  exit 0
}

L "rolling back"
Stop-App
try {
  Copy-Item -Path (Join-Path $bak '*') -Destination $inst -Recurse -Force -ErrorAction Stop
  Result $false $why
} catch {
  L "restore failed: $_"
  Result $false 'rollback'
}
Remove-Item -LiteralPath $lock -Force -ErrorAction SilentlyContinue
Launch
exit 1
