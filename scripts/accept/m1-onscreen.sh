#!/usr/bin/env bash
# M1 on-screen acceptance (B6–B10). Run by the USER: needs a phone with the Bilibili app.
# Records only yes/no answers and selftest status lines (no credential values).
set -uo pipefail
cd "$(dirname "$0")/../.."
cargo build --release -p bilinux >/dev/null || { echo "build failed"; exit 1; }
bin=target/release/bilinux
res=()
ask() { local a; read -r -p "$2 [y/n] " a; [[ "$a" == y* ]] && res+=("PASS $1") || res+=("FAIL $1"); }
session() { "$bin" --api-selftest 2>/dev/null | grep -o 'session=[a-z]*' | head -1; }

echo "== 准备：先登出（如已登录）以从未登录状态开始"
"$bin" --api-selftest 2>/dev/null | grep '^selftest' || true
echo "当前 $(session)。如果是 session=yes，请启动 bilinux，点右上角头像进入账户页点'登出'，返回并关闭窗口，再继续。"
read -r -p "[Enter 继续] " _

echo "== B6 扫码登录：将打开首页。点右上角'登录'进入扫码页，用手机 B 站 App 扫码，先只扫不确认，看界面是否变为'已扫码'，再确认。完成后点左上角返回按钮回到首页。"
"$bin" 2>/tmp/bilinux-m1-b6.log
ask B6-login "二维码显示正常、扫码后提示已扫码、确认后显示了你的用户名？"

echo "== B7 重启保持登录"
s=$(session); echo "selftest: $s"
"$bin" 2>/tmp/bilinux-m1-b7.log
[[ "$s" == "session=yes" ]] && ask B7-persist "重新打开后首页右上角是头像，点进去直接显示资料（没有二维码）？" || res+=("FAIL B7-persist ($s)")

echo "== B10 凭据刷新（会让旧 cookie 失效；不想现在测可回答 n 跳过）"
read -r -p "现在执行强制刷新？[y/n] " a
if [[ "$a" == y* ]]; then
  "$bin" --api-selftest --force-cookie-refresh 2>/dev/null | grep -E '^selftest (refresh|nav)|^RESULT'
  out=$("$bin" --api-selftest 2>/dev/null)
  grep -q 'selftest nav ok login=yes' <<<"$out" && res+=("PASS B10-refresh") || res+=("FAIL B10-refresh")
else res+=("SKIP B10-refresh"); fi

echo "== B8 登出：打开 bilinux，点右上角头像进入账户页点'登出'，确认回到二维码后返回并关闭窗口"
"$bin" 2>/tmp/bilinux-m1-b8.log
n=$(secret-tool search --all app bilinux 2>/dev/null | grep -c '^\[' || true)
[[ "$n" == 0 && "$(session)" == "session=no" ]] && ask B8-logout "登出后界面回到二维码？" || res+=("FAIL B8-logout (keyring items=$n)")

echo "== B9 二维码过期：将以 20 秒过期时间打开，点'登录'进入扫码页，等待过期后点'刷新'"
BILINUX_QR_TTL=20 "$bin" 2>/tmp/bilinux-m1-b9.log
ask B9-expire "约 20 秒后显示'已过期'，点刷新后出现新二维码？"

printf '%s\n' "${res[@]}"
if printf '%s\n' "${res[@]}" | grep -q '^FAIL'; then echo "RESULT m1-onscreen FAIL"; exit 1; else echo "RESULT m1-onscreen PASS"; fi
