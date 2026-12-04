#!/usr/bin/env bash
# UltraLinking Multi PC 一键安装（macOS）。
#   curl -fsSL https://raw.githubusercontent.com/LexZeon/ultralinking-multi-pc/main/scripts/install.sh | bash
# 也可以在仓库里直接运行：./scripts/install.sh
#
# 先找 GitHub Releases 里的安装包；没有就从源码编译（自动装 Rust，Node 用已有的或 Homebrew 装）。
# 不需要 sudo：应用装到 /Applications（可写时）或 ~/Applications。
#
# 环境变量：
#   ULTRALINKING_REPO      仓库，默认 LexZeon/ultralinking-multi-pc
#   ULTRALINKING_REF       分支或标签，默认 main
#   ULTRALINKING_FROM_SOURCE=1   跳过安装包，强制从源码编译
#   ULTRALINKING_NO_LAUNCH=1     装完不自动打开
set -euo pipefail

REPO="${ULTRALINKING_REPO:-LexZeon/ultralinking-multi-pc}"
REF="${ULTRALINKING_REF:-main}"
APP_NAME="UltraLinking Multi PC"
WORK="${ULTRALINKING_HOME:-$HOME/.ultralinking}"

say()  { printf '\033[1m==>\033[0m %s\n' "$*"; }
fail() { printf '\033[31mxx\033[0m %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

case "$(uname -s)" in
  Darwin) ;;
  Linux)  fail "Linux 还不支持一键安装（原型只做了 macOS 和 Windows）。" ;;
  *)      fail "这个脚本用于 macOS。Windows 请在 PowerShell 里运行 scripts/install.ps1。" ;;
esac

ARCH="$(uname -m)"   # arm64 或 x86_64
DEST="/Applications"
[ -w "$DEST" ] || { DEST="$HOME/Applications"; mkdir -p "$DEST"; }

install_app() {  # $1 = 一个 .app 的路径
  say "安装到 $DEST/$APP_NAME.app"
  rm -rf "$DEST/$APP_NAME.app"
  cp -R "$1" "$DEST/$APP_NAME.app"
  xattr -dr com.apple.quarantine "$DEST/$APP_NAME.app" 2>/dev/null || true
}

try_release() {
  [ "${ULTRALINKING_FROM_SOURCE:-0}" = "1" ] && return 1
  have curl || return 1
  say "查找 $REPO 的安装包…"
  local json url
  json="$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" 2>/dev/null)" || return 1
  local want="aarch64"; [ "$ARCH" = "x86_64" ] && want="x64"
  url="$(printf '%s' "$json" | grep -o '"browser_download_url": *"[^"]*\.app\.tar\.gz"' \
        | sed 's/.*"\(http[^"]*\)"/\1/' | grep -i "$want" | head -1 || true)"
  [ -n "$url" ] || { say "还没有可用的安装包，改为从源码编译。"; return 1; }
  local tmp; tmp="$(mktemp -d)"
  say "下载 $url"
  curl -fsSL "$url" -o "$tmp/app.tar.gz"
  tar -xzf "$tmp/app.tar.gz" -C "$tmp"
  local app; app="$(find "$tmp" -maxdepth 2 -name '*.app' | head -1)"
  [ -n "$app" ] || return 1
  install_app "$app"
}

ensure_toolchain() {
  xcode-select -p >/dev/null 2>&1 || {
    xcode-select --install 2>/dev/null || true
    fail "需要先装 Xcode 命令行工具：已弹出安装窗口，装好后重新运行本命令。"
  }
  if ! have cargo; then
    if [ -x "$HOME/.cargo/bin/cargo" ]; then
      export PATH="$HOME/.cargo/bin:$PATH"
    else
      say "安装 Rust（rustup，装在你的用户目录）…"
      curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal
      export PATH="$HOME/.cargo/bin:$PATH"
    fi
  fi
  if ! have node || [ "$(node -p 'process.versions.node.split(".")[0]')" -lt 18 ]; then
    if have brew; then
      say "安装 Node.js（Homebrew）…"
      brew install node
    else
      fail "需要 Node.js 18 或更高版本：请从 https://nodejs.org 安装后重新运行。"
    fi
  fi
}

get_source() {
  # 已经在仓库里运行时直接用当前仓库
  local here; here="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" 2>/dev/null && pwd || true)"
  if [ -n "$here" ] && [ -f "$here/../src-tauri/tauri.conf.json" ]; then
    SRC="$(cd "$here/.." && pwd)"; return
  fi
  have git || fail "需要 git（装 Xcode 命令行工具后就有）。"
  SRC="$WORK/src"
  if [ -d "$SRC/.git" ]; then
    say "更新源码 $SRC"
    git -C "$SRC" fetch --depth 1 origin "$REF" && git -C "$SRC" checkout -q FETCH_HEAD
  else
    say "下载源码到 $SRC"
    mkdir -p "$WORK"
    git clone --depth 1 --branch "$REF" "https://github.com/$REPO.git" "$SRC"
  fi
}

build_from_source() {
  ensure_toolchain
  get_source
  cd "$SRC"
  say "安装依赖…"
  npm install --no-audit --no-fund
  say "编译（第一次大约 3 到 6 分钟）…"
  npx tauri build --bundles app
  local app; app="$(find src-tauri/target/release/bundle/macos -maxdepth 1 -name '*.app' | head -1)"
  [ -n "$app" ] || fail "编译完成但没找到 .app。"
  install_app "$app"
}

try_release || build_from_source

pkill -x ultralinking 2>/dev/null || pkill -f "$APP_NAME.app/Contents/MacOS" 2>/dev/null || true
if [ "${ULTRALINKING_NO_LAUNCH:-0}" != "1" ]; then
  open "$DEST/$APP_NAME.app"
  say "已启动。看菜单栏右上角的图标：点一下打开排列面板，右键（或按住 Control 点）开关协同模式。"
else
  say "已安装：$DEST/$APP_NAME.app"
fi
