#!/usr/bin/env bash
# UltraLinking Multi PC 一键安装（macOS）。
#   curl -fsSL https://raw.githubusercontent.com/LexZeon/ultralinking-multi-pc/main/scripts/install.sh | bash
# 也可以在仓库里直接运行：bash scripts/install.sh
#
# 先找 GitHub Releases 里的安装包；没有就从源码编译（自动装 Rust，Node 用已有的或 Homebrew 装）。
# 不需要 sudo：应用装到 /Applications（可写时）或 ~/Applications。
#
# 环境变量：
#   ULTRALINKING_REPO      仓库，默认 LexZeon/ultralinking-multi-pc
#   ULTRALINKING_REF       分支或标签，默认 main
#   ULTRALINKING_FROM_SOURCE=1   跳过安装包，强制从源码编译
#   ULTRALINKING_NO_LAUNCH=1     装完不自动打开
#   ULTRALINKING_RELEASE   指定某一版安装包（名字或标签里的一段，比如 build.25），测试用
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

# 本机固定签名：源码编译出来的应用默认是临时签名，每次重新编译都会变，macOS 就认不出
# 之前给过的「辅助功能」授权。这里在用户目录建一个只给本机用的签名证书（单独的钥匙串、
# 不碰登录钥匙串、不要密码弹窗），以后每次都用它签，授权就一直有效。
SIGN_NAME="UltraLinking Local Signing"
SIGN_DIR="$HOME/Library/Application Support/dev.ultralinking.multipc/signing"
SIGN_KC="$SIGN_DIR/signing.keychain-db"

ensure_signing() {
  have security && have codesign && have openssl || return 1
  mkdir -p "$SIGN_DIR"; chmod 700 "$SIGN_DIR"
  local pass_file="$SIGN_DIR/keychain.pass"
  if [ ! -f "$SIGN_KC" ] || [ ! -f "$pass_file" ]; then
    say "创建本机签名证书（只做一次）…"
    rm -f "$SIGN_KC"
    (umask 077; LC_ALL=C tr -dc 'A-Za-z0-9' </dev/urandom | head -c 32 > "$pass_file")
    local pass tmp; pass="$(cat "$pass_file")"; tmp="$(mktemp -d)"
    cat > "$tmp/cfg" <<CFG
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $SIGN_NAME
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
CFG
    openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -config "$tmp/cfg" \
      -keyout "$tmp/key.pem" -out "$tmp/cert.pem" >/dev/null 2>&1 || { rm -rf "$tmp"; return 1; }
    # -legacy：macOS 的 security 读不了 OpenSSL 3 默认的加密方式；LibreSSL 没有这个参数
    openssl pkcs12 -export -legacy -inkey "$tmp/key.pem" -in "$tmp/cert.pem" -out "$tmp/id.p12" -passout "pass:$pass" >/dev/null 2>&1 \
      || openssl pkcs12 -export -inkey "$tmp/key.pem" -in "$tmp/cert.pem" -out "$tmp/id.p12" -passout "pass:$pass" >/dev/null 2>&1 \
      || { rm -rf "$tmp"; return 1; }
    security create-keychain -p "$pass" "$SIGN_KC" >/dev/null 2>&1 || { rm -rf "$tmp"; return 1; }
    security set-keychain-settings "$SIGN_KC" >/dev/null 2>&1 || true
    security unlock-keychain -p "$pass" "$SIGN_KC" >/dev/null 2>&1
    security import "$tmp/id.p12" -k "$SIGN_KC" -P "$pass" -T /usr/bin/codesign >/dev/null 2>&1 || { rm -rf "$tmp"; return 1; }
    security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$pass" "$SIGN_KC" >/dev/null 2>&1 || true
    rm -rf "$tmp"
  fi
  security unlock-keychain -p "$(cat "$pass_file")" "$SIGN_KC" >/dev/null 2>&1
}

local_sign() {  # $1 = .app
  # 已经是正式签名（有 Team ID）的安装包就不动
  codesign -dv "$1" 2>&1 | grep -q 'TeamIdentifier=[A-Z0-9]\{10\}' && return 0
  # 自签证书在系统看来「不受信任」（find-identity -v 列不出来），但 codesign 带 --keychain 照样能签；
  # 用 SHA-1 指定证书，避免按名字找不到。签完必须是「证书」型签名要求，否则明说，不悄悄退回临时签名
  local sha=""
  if ensure_signing; then
    sha="$(security find-certificate -a -c "$SIGN_NAME" -Z "$SIGN_KC" 2>/dev/null | awk '/SHA-1 hash:/{print $3; exit}')"
  fi
  if [ -n "$sha" ] && codesign --force --deep --keychain "$SIGN_KC" --sign "$sha" --identifier dev.ultralinking.multipc "$1" 2>"$SIGN_DIR/codesign.log" \
     && [[ "$(codesign -d -r- "$1" 2>&1)" == *"certificate leaf"* ]]; then
    say "已用本机固定签名签好（以后更新，辅助功能和屏幕录制授权都不会失效）"
    return 0
  fi
  say "警告：本机固定签名没成功（详情 $SIGN_DIR/codesign.log），用的是临时签名：更新后要在「辅助功能」里重新勾选一次"
  return 1
}

# 以前装的是临时签名（授权绑在那个版本上），换成固定签名后旧授权条目对不上：装之前清掉，
# 新版第一次打开时干干净净地弹一次授权框，以后更新就不用再管了。只动本应用自己的条目
old_is_local_signed() {  # $1 = 已装的 .app
  [ -d "$1" ] && [[ "$(codesign -d -r- "$1" 2>&1 || true)" == *"certificate leaf"* ]]
}

install_app() {  # $1 = 一个 .app 的路径
  say "安装到 $DEST/$APP_NAME.app"
  local was_stable=0
  old_is_local_signed "$DEST/$APP_NAME.app" && was_stable=1
  rm -rf "$DEST/$APP_NAME.app"
  cp -R "$1" "$DEST/$APP_NAME.app"
  xattr -dr com.apple.quarantine "$DEST/$APP_NAME.app" 2>/dev/null || true
  if local_sign "$DEST/$APP_NAME.app" && [ "$was_stable" = 0 ]; then
    for svc in Accessibility ScreenCapture; do
      /usr/bin/tccutil reset "$svc" dev.ultralinking.multipc >/dev/null 2>&1 || true
    done
    say "签名方式换了：第一次打开时请在「辅助功能」（看实时画面还要「屏幕录制」）里重新打开一次，以后更新都不用再开"
  fi
}

# 仓库私有期间：用本机已登录的 GitHub 凭据（git 凭据管理器 / 环境变量）读 Release。公开后不需要
github_token() {
  for v in ULTRALINKING_TOKEN GH_TOKEN GITHUB_TOKEN; do
    eval "t=\${$v:-}"; [ -n "$t" ] && { printf '%s' "$t"; return; }
  done
  have git || return 0
  printf 'protocol=https\nhost=github.com\n\n' | GIT_TERMINAL_PROMPT=0 git -c credential.interactive=never credential fill 2>/dev/null \
    | sed -n 's/^password=//p' | head -1
}

# 在 Release 的 JSON（单个或列表）里按发布时间从新到旧，找第一个本机能用的 .app.tar.gz。
# 打印「API 地址 版本名」（私有仓库要用 API 地址下载）。$3 不为空时只看名字或标签里含这段的版本。
# 用系统自带的 JavaScript（osascript）解析，不依赖 jq / python。
pick_asset() {  # $1 = JSON 文件，$2 = 架构词，$3 = 版本筛选
  osascript -l JavaScript - "$1" "$2" "${3:-}" <<'JS' 2>/dev/null || true
function run(argv) {
  const s = $.NSString.stringWithContentsOfFileEncodingError(argv[0], $.NSUTF8StringEncoding, null);
  if (!s) return "";
  let d; try { d = JSON.parse(s.js); } catch (e) { return ""; }
  if (!Array.isArray(d)) d = [d];
  const want = argv[1], only = argv[2] || "";
  d.sort((a, b) => String(b.created_at || "").localeCompare(String(a.created_at || "")));
  for (const r of d) {
    if (only && !(String(r.name || "").includes(only) || String(r.tag_name || "").includes(only))) continue;
    for (const a of (r.assets || [])) {
      const n = String(a.name || "").toLowerCase();
      if (n.endsWith(".app.tar.gz") && (n.includes(want) || n.includes("universal"))) return a.url + " " + (r.name || r.tag_name || "");
    }
  }
  return "";
}
JS
}

try_release() {
  [ "${ULTRALINKING_FROM_SOURCE:-0}" = "1" ] && return 1
  have curl || return 1
  say "查找 $REPO 的安装包…"
  local want="aarch64"; [ "$ARCH" = "x86_64" ] && want="x64"
  local only="${ULTRALINKING_RELEASE:-}" json found="" url auth=()
  only="$(printf '%s' "$only" | tr -d '[:space:]')"
  json="$(mktemp)"
  # 正式版：公开的 latest。指定了某一版（测试用）就跳过，直接去列表里找
  if [ -z "$only" ]; then
    curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" -o "$json" 2>/dev/null && found="$(pick_asset "$json" "$want")"
  fi
  if [ -z "$found" ]; then
    # 私有仓库，或者只有内测（草稿 / 预发布）版本：带上凭据，在列表里找最新的（或指定的）一个
    local tok; tok="$(github_token)"
    [ -n "$tok" ] && auth=(-H "Authorization: Bearer $tok")
    curl -fsSL ${auth[@]+"${auth[@]}"} "https://api.github.com/repos/$REPO/releases?per_page=100" -o "$json" 2>/dev/null \
      && found="$(pick_asset "$json" "$want" "$only")"
  fi
  rm -f "$json"
  if [ -z "$found" ] && [ -n "$only" ]; then fail "没找到名字里含 $only 的安装包。"; fi
  url="${found%% *}"
  [ -n "$found" ] && say "使用 ${found#* }"
  [ -n "$url" ] || { say "还没有可用的安装包，改为从源码编译。"; return 1; }
  local tmp; tmp="$(mktemp -d)"
  say "下载安装包…"
  curl -fsSL ${auth[@]+"${auth[@]}"} -H "Accept: application/octet-stream" "$url" -o "$tmp/app.tar.gz" || return 1
  tar -xzf "$tmp/app.tar.gz" -C "$tmp" || return 1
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
  # 旧进程刚被结束时 open 偶尔报 -600（系统还没收拾完）：等一下，失败再试几次
  for i in 1 2 3 4 5; do
    sleep 1
    open "$DEST/$APP_NAME.app" 2>/dev/null && break
  done
  say "已启动。看菜单栏右上角的图标：点一下打开排列面板，右键（或按住 Control 点）开关协同模式。"
else
  say "已安装：$DEST/$APP_NAME.app"
fi

# 给 AI 助手（以及照 AGENTS.md 安装的 agent）的一行：怎么把本软件接到助手上
BIN="$DEST/$APP_NAME.app/Contents/MacOS/ultralinking"
if [ -x "$BIN" ]; then
  say "想让 AI 助手（Claude、Cursor、Codex…）帮你连电脑：在面板侧栏点「连接 AI 助手」，或运行  \"$BIN\" mcp install auto"
  echo "ULTRALINKING_BINARY=$BIN"
fi
