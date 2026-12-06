# UltraLinking Multi PC 一键安装（Windows 10 1809+ / Windows 11）。在 PowerShell 里运行：
#   irm https://raw.githubusercontent.com/LexZeon/ultralinking-multi-pc/main/scripts/install.ps1 | iex
# 也可以在仓库里直接运行：powershell -ExecutionPolicy Bypass -c "gc -Raw -Encoding UTF8 scripts\install.ps1 | iex"
# 文件故意不带 BOM：带 BOM 时 irm | iex 第一行会报一个红色的「﻿# 不是命令」，看起来像装失败了。
# 所以别用 -File 运行（Windows PowerShell 5.1 会按本地编码读错中文），用上面这行。
#
# 先找 GitHub Releases 里的安装包；没有就从源码编译（用 winget 装缺的 Git、Node、Rust、C++ 编译工具）。
#
# 环境变量：
#   ULTRALINKING_REPO      仓库，默认 LexZeon/ultralinking-multi-pc
#   ULTRALINKING_REF       分支或标签，默认 main
#   ULTRALINKING_FROM_SOURCE=1   跳过安装包，强制从源码编译
#   ULTRALINKING_NO_LAUNCH=1     装完不自动打开
#   ULTRALINKING_RELEASE   指定某一版安装包（名字或标签里的一段，比如 build.16），测试用

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$Repo    = if ($env:ULTRALINKING_REPO) { $env:ULTRALINKING_REPO } else { 'LexZeon/ultralinking-multi-pc' }
$Ref     = if ($env:ULTRALINKING_REF)  { $env:ULTRALINKING_REF }  else { 'main' }
$Work    = if ($env:ULTRALINKING_HOME) { $env:ULTRALINKING_HOME } else { Join-Path $env:LOCALAPPDATA 'UltraLinking\build' }
$AppName = 'UltraLinking Multi PC'
# ARM64（如骁龙、N1X 笔记本）和 x64 用不同的安装包与编译组件
$IsArm = $env:PROCESSOR_ARCHITECTURE -eq 'ARM64' -or $env:PROCESSOR_ARCHITEW6432 -eq 'ARM64'

function Say($m)  { Write-Host "==> $m" -ForegroundColor Cyan }
function Fail($m) { Write-Host "xx $m" -ForegroundColor Red; exit 1 }
function Have($c) { [bool](Get-Command $c -ErrorAction SilentlyContinue) }
function Refresh-Path {
  $env:Path = [Environment]::GetEnvironmentVariable('Path','Machine') + ';' +
              [Environment]::GetEnvironmentVariable('Path','User') + ';' +
              (Join-Path $env:USERPROFILE '.cargo\bin')
}
function Winget-Install($id, $extra = @()) {
  if (-not (Have 'winget')) { Fail "缺少 winget（应用安装程序）。请先从 Microsoft Store 安装「应用安装程序」，或手动安装 $id。" }
  Say "安装 $id …"
  winget install --id $id -e --silent --accept-source-agreements --accept-package-agreements @extra | Out-Host
  Refresh-Path
}

# 从应用商店版的 AI 助手（比如 Claude 桌面版）里运行时，本脚本处在那个应用的「容器」里：
# 写到 AppData 的东西会被系统悄悄挪进那个应用的私有目录，装好的程序在外面就找不到了。
# 所以安装程序和启动程序都交给 WMI 去开：它开的进程在容器外，装到真正的位置。
function Start-Outside($cmd) {
  try {
    $r = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{ CommandLine = $cmd } -ErrorAction Stop
    if ($r.ReturnValue -eq 0) { return [int]$r.ProcessId }
  } catch {}
  return $null
}

function Wait-Pid($procId) {
  while (Get-Process -Id $procId -ErrorAction SilentlyContinue) { Start-Sleep -Milliseconds 300 }
}

function Run-Installer($exe) {
  Say "运行安装程序（当前用户，静默）…"
  Say '装完 Windows 会请求一次管理员确认，用来让你的其他电脑能连进来（防火墙放行）。请点「是」。'
  Get-Process -Name 'ultralinking', $AppName -ErrorAction SilentlyContinue | Stop-Process -Force
  # 以前在 AI 助手的容器里装过的话，那份副本会挡住真正的安装（命令行会先找到它），清掉
  @('Local\UltraLinking Multi PC', 'Roaming\dev.ultralinking.multipc', 'Local\dev.ultralinking.multipc') |
    ForEach-Object { Get-ChildItem (Join-Path $env:LOCALAPPDATA "Packages\*\LocalCache\$_") -Directory -ErrorAction SilentlyContinue } |
    ForEach-Object { Say "清理容器里的旧副本：$($_.FullName)"; Remove-Item $_.FullName -Recurse -Force -ErrorAction SilentlyContinue }
  $procId = Start-Outside "`"$exe`" /S"
  if ($procId) { Wait-Pid $procId } else { Start-Process -FilePath $exe -ArgumentList '/S' -Wait }

}

# GitHub Desktop 自带 git，但不放进 PATH：先用它，免得再装一份
function Find-Git {
  if (Have 'git') { return $true }
  $gd = Get-ChildItem (Join-Path $env:LOCALAPPDATA 'GitHubDesktop\app-*\resources\app\git\cmd\git.exe') -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1
  if ($gd) { $env:Path = "$($gd.DirectoryName);$env:Path"; return $true }
  return $false
}

# 仓库私有期间：用本机已登录的 GitHub 凭据（git 凭据管理器 / 环境变量）读 Release。公开后不需要
function Get-GitHubToken {
  foreach ($v in 'ULTRALINKING_TOKEN', 'GH_TOKEN', 'GITHUB_TOKEN') {
    $t = [Environment]::GetEnvironmentVariable($v); if ($t) { return $t }
  }
  if (-not (Find-Git)) { return $null }
  $in = [IO.Path]::GetTempFileName(); $out = [IO.Path]::GetTempFileName()
  try {
    [IO.File]::WriteAllText($in, "protocol=https`nhost=github.com`n`n")
    $git = (Get-Command git).Source
    $p = Start-Process -FilePath $git -ArgumentList '-c', 'credential.interactive=never', 'credential', 'fill' `
         -RedirectStandardInput $in -RedirectStandardOutput $out -NoNewWindow -Wait -PassThru
    $line = Get-Content $out | Where-Object { $_ -like 'password=*' } | Select-Object -First 1
    if ($line) { return $line.Substring(9) }
  } catch {} finally { Remove-Item $in, $out -ErrorAction SilentlyContinue }
  return $null
}

function Try-Release {
  if ($env:ULTRALINKING_FROM_SOURCE -eq '1') { return $false }
  try {
    Say "查找 $Repo 的安装包…"
    $h = @{ 'User-Agent' = 'ultralinking-installer'; 'Accept' = 'application/vnd.github+json' }
    $pattern = if ($IsArm) { '_arm64-setup\.exe$' } else { '_x64-setup\.exe$' }
    $asset = $null
    # 指定的版本去掉首尾空格（cmd 里 `set X=build.31 && ...` 会把空格带进来）
    $want = "$env:ULTRALINKING_RELEASE".Trim()
    try {
      if ($want) { throw 'skip latest' }
      $rel = Invoke-RestMethod "https://api.github.com/repos/$Repo/releases/latest" -Headers $h
      $asset = $rel.assets | Where-Object { $_.name -match $pattern } | Select-Object -First 1
    } catch {}
    if (-not $asset) {
      # 只有内测（预发布）版本，或私有仓库：在列表里找最新的一个。公开仓库不需要凭据；有凭据就带上（私有仓库和草稿要）
      $tok = Get-GitHubToken
      if ($tok) { $h['Authorization'] = "Bearer $tok" }
      $all = @()
      try {
        # 带凭据时列表里还有很多草稿：翻页找，最多 300 个
        foreach ($page in 1..3) {
          # PowerShell 5.1 会把整个数组当成一个对象送进管道，先展开
          $part = @(Invoke-RestMethod "https://api.github.com/repos/$Repo/releases?per_page=100&page=$page" -Headers $h | ForEach-Object { $_ })
          $all += $part
          if ($part.Count -lt 100) { break }
        }
      } catch {}
      if ($all.Count) {
        # 草稿在列表里不按时间排，自己按创建时间排，取最新的
        $rels = $all | Sort-Object { [datetime]$_.created_at } -Descending
        # 测试时可以指定某一版：ULTRALINKING_RELEASE=build.16（名字或标签里含这段即可）
        if ($want) { $rels = @($rels | Where-Object { $_.name -like "*$want*" -or $_.tag_name -like "*$want*" }) }
        foreach ($r in $rels) {
          $asset = $r.assets | Where-Object { $_.name -match $pattern } | Select-Object -First 1
          if ($asset) { Say "使用 $($r.name)"; break }
        }
      }
    }
    if (-not $asset -and $want) { Fail "没找到名字里含 $want 的安装包。" }
    # 没有安装包时不自动从源码编译（那要装 Node、Rust 和 C++ 编译工具）：要编译得明确设 ULTRALINKING_FROM_SOURCE=1
    if (-not $asset) { Fail '还没有可用的安装包。要从源码编译，设置 ULTRALINKING_FROM_SOURCE=1 再运行。' }
    # 下到「下载」文件夹（不在 AppData 里，容器外的安装程序才看得到），装完删掉
    $dl = Join-Path $env:USERPROFILE 'Downloads'
    if (-not (Test-Path $dl)) { $dl = $env:USERPROFILE }
    $tmp = Join-Path $dl $asset.name
    Say "下载 $($asset.name)（$([math]::Round($asset.size / 1MB, 1)) MB）"
    try {
      $url = $asset.browser_download_url
      if ($h.ContainsKey('Authorization')) {
        # 私有仓库：带凭据请求一次，拿到存储服务器的临时地址，再不带凭据下载
        $req = [Net.HttpWebRequest]::Create($asset.url)
        $req.AllowAutoRedirect = $false
        $req.UserAgent = 'ultralinking-installer'
        $req.Accept = 'application/octet-stream'
        $req.Headers['Authorization'] = $h['Authorization']
        $resp = $req.GetResponse()
        $url = $resp.Headers['Location']; $resp.Close()
        if (-not $url) { throw '没拿到下载地址' }
      }
      Invoke-WebRequest $url -OutFile $tmp -UseBasicParsing
    } catch {
      # 找到了安装包却下不下来：不要悄悄改成编译（那要装一堆开发工具），直接说清楚
      Fail "安装包下载失败：$($_.Exception.Message)。检查网络后重试；确实想从源码编译再设 ULTRALINKING_FROM_SOURCE=1。"
    }
    try { Run-Installer $tmp } catch { Fail "安装程序运行失败：$($_.Exception.Message)" }
    Remove-Item $tmp -ErrorAction SilentlyContinue
    return $true
  } catch {
    # 意外错误（不是「没有安装包」）：直接说清楚，不要悄悄去装开发工具编译
    Fail "查找安装包时出错：$($_.Exception.Message)。重试一次；确实想从源码编译再设 ULTRALINKING_FROM_SOURCE=1。"
  }
}

function Ensure-Toolchain {
  Refresh-Path
  if (-not (Find-Git))     { Winget-Install 'Git.Git' }
  $nodeOk = (Have 'node') -and ([int](node -p "process.versions.node.split('.')[0]") -ge 18)
  if (-not $nodeOk)        { Winget-Install 'OpenJS.NodeJS.LTS' }
  if (-not (Have 'cargo')) { Winget-Install 'Rustlang.Rustup'; rustup default stable | Out-Host }
  # Rust 在 Windows 上需要 MSVC 的 C++ 链接器；ARM64 电脑要 ARM64 版的
  $vcComponent = if ($IsArm) { 'Microsoft.VisualStudio.Component.VC.Tools.ARM64' } else { 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64' }
  $vsDir = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer"
  $vswhere = Join-Path $vsDir 'vswhere.exe'
  $hasVC = (Test-Path $vswhere) -and (& $vswhere -products * -requires $vcComponent -property installationPath)
  if (-not $hasVC) {
    $vsPath = if (Test-Path $vswhere) { & $vswhere -products * -property installationPath | Select-Object -First 1 }
    if ($vsPath) {
      # 已有 Visual Studio / Build Tools 但缺组件：winget 不会补，用 VS 安装程序加上
      Say "给现有的 Visual Studio 补装 C++ 编译组件 $vcComponent（会弹一次管理员确认）…"
      $p = Start-Process -FilePath (Join-Path $vsDir 'setup.exe') -Verb RunAs -Wait -PassThru -ArgumentList @(
        'modify', '--installPath', "`"$vsPath`"", '--add', $vcComponent, '--includeRecommended', '--quiet', '--norestart')
      if ($p.ExitCode -notin 0, 3010) { Fail "补装 C++ 编译组件失败（退出码 $($p.ExitCode)）。" }
    } else {
      Say '安装 C++ 编译工具（Visual Studio Build Tools，约 2 GB，会弹一次管理员确认）…'
      Winget-Install 'Microsoft.VisualStudio.2022.BuildTools' @('--override', "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --add $vcComponent --includeRecommended")
    }
  }
}

function Get-Source {
  # 从仓库里运行：-File 时看脚本位置，gc | iex 时看当前目录
  $here = if ($PSScriptRoot) { Split-Path $PSScriptRoot -Parent } elseif (Test-Path '.\src-tauri\tauri.conf.json') { (Get-Location).Path } else { $null }
  if ($here -and (Test-Path (Join-Path $here 'src-tauri\tauri.conf.json'))) { return $here }
  $src = Join-Path $Work 'src'
  if (Test-Path (Join-Path $src '.git')) {
    Say "更新源码 $src"
    git -C $src fetch --depth 1 origin $Ref | Out-Host
    git -C $src checkout -q FETCH_HEAD | Out-Host
  } else {
    Say "下载源码到 $src"
    New-Item -ItemType Directory -Force -Path $Work | Out-Null
    git clone --depth 1 --branch $Ref "https://github.com/$Repo.git" $src | Out-Host
  }
  return $src
}

function Build-From-Source {
  Ensure-Toolchain
  $src = Get-Source
  Push-Location $src
  try {
    Say '安装依赖…'
    npm install --no-audit --no-fund | Out-Host
    Say '编译（第一次大约 5 到 10 分钟）…'
    npx tauri build --bundles nsis | Out-Host
    if ($LASTEXITCODE -ne 0) { Fail '编译失败，见上面的输出。' }
    $setup = Get-ChildItem 'src-tauri\target\release\bundle\nsis\*-setup.exe' | Select-Object -First 1
    if (-not $setup) { Fail '编译完成但没找到安装程序。' }
    Run-Installer $setup.FullName
  } finally { Pop-Location }
}

if (-not (Try-Release)) { Build-From-Source }

$exe = @(
  (Join-Path $env:LOCALAPPDATA "$AppName\ultralinking.exe"),
  (Join-Path $env:LOCALAPPDATA "Programs\$AppName\ultralinking.exe")
) | Where-Object { Test-Path $_ } | Select-Object -First 1

if ($env:ULTRALINKING_NO_LAUNCH -ne '1' -and $exe) {
  if (-not (Start-Outside "`"$exe`"")) { Start-Process $exe }
  Say '已启动。看任务栏右下角的托盘图标（可能在 ^ 里）：单击打开排列面板，右键开关协同模式。'
} else {
  Say '已安装。在开始菜单里搜索 UltraLinking Multi PC 打开。'
}

# 给 AI 助手（以及照 AGENTS.md 安装的 agent）的一行：怎么把本软件接到助手上
if ($exe) {
  Say "想让 AI 助手（Claude、Cursor、Codex…）帮你连电脑：在面板侧栏点「连接 AI 助手」，或运行  & `"$exe`" mcp install auto"
  Write-Host "ULTRALINKING_BINARY=$exe"
}
