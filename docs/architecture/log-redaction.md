# 日志脱敏

> 范围：任何可能输出凭据、取流 URL、cookie 的地方：mpv 日志 `redact`、`Debug`/`Display` 实现、`bili_api` 请求日志、依赖库日志桥接、`serde_json` 错误。硬性要求。

## 适用场景

- 新增日志字段、`Debug`/`Display` 实现、错误信息。
- 改 `crates/player/src/log.rs` 的 `redact`。
- 新增 HTTP / 钥匙环相关依赖。
- 改 `--api-selftest` / `--vod-selftest` 的输出。

## 必须

### mpv 日志 `redact`

每条消息先过 `redact`，顺序不能改（有单元测试覆盖 `research/mpv-integration.md` §3.2）：

1. 行首（可带空白）的 `Cookie:` / `Set-Cookie:` / `Authorization:`，以及 `header='…'` / `header="…"` 嵌入形式 → 值换成 `<redacted>`。只匹配行首，避免误伤 `Set property: … -> 1`。
2. `Set property: http-header-fields|user-agent|referrer|cookies-file=…` 和 `change-list` 里对 `http-header-fields` 的 `value=`。
3. `edl://` 里的 URL。
4. `http(s)://` URL：只保留到主机名，路径和查询串换成 `/…`。
5. 无 scheme 的 `//host/…` 与 `key=value` 形态的 query（`upsig=`、`e=` 等）。
6. 残留的凭据样式 `SESSDATA=` 等键值。

### 已实现的措施

- `player::Error` 只带选项 / 属性 / 命令名，不带值和参数；`PlayerOptions::extra` 的值从不记录。
- `StreamSource` / `Selection` / `PlayUrl` / `DashItem` / `SubtitleTrack` 的 `Debug` 不打印 URL；`--vod-selftest` 只打印数字和枚举，`--sub-selftest` 只打印语言、数字和本地路径。字幕正文（`subtitle_url` 带 `auth_key`）由 bili-api 下载后写成本地 SRT 交给 mpv，URL 不经过 mpv（见 字幕接口）。
- 凭据用 `bili_api::Secret` / `QrKey` 包起来，手写 `Debug`/`Display` 输出 `<redacted>`，没有 `Deref`；`Session` 的 `Debug` 隐藏全部字段。
- target `bili_api` 的请求日志在 `debug` 只记 `op`、HTTP 状态、`code`。
- 取流相关日志只记录主机名和 `codecid` / `qn`。
- 图片缓存（`app/src/cover_cache.rs`）的淘汰 / 下载失败日志只记主机名（`url_host`），不记完整图片 URL：头像 URL 能定位用户（如直播醒目留言发送者，2026-11-25）。

### 依赖库日志

- 依赖库的日志经 `tracing-log` 桥接进来，其中 `cookie_store` 在 `debug` 打印每条非 Secure 的 `Set-Cookie` **连同值**（`bili_jct`、`DedeUserID__ckMd5`、`buvid3`）。所以 `init_tracing()` 无论 `BILINUX_LOG` 如何都把 `cookie_store`、`reqwest`、`hyper`、`hyper_util`、`h2`、`tungstenite`、`tokio_tungstenite`（trace 打印 WS 帧内容，含直播弹幕 auth 的 token；debug 打印 WS URL）限制在 `info`（`app/src/main.rs` 的 `CAPPED_TARGETS`）。
- 新增 HTTP / 钥匙环相关依赖时先查它的 debug/trace 输出，必要时加进 `CAPPED_TARGETS`。
- `serde_json` 的错误信息会引用出错的字符串值，`bili-api` 统一用 `Error::decode_json` 把引号内的内容替换成 `…`。

## 禁止

任何级别日志里不得出现：

- cookie 值：`SESSDATA`、`bili_jct`、`DedeUserID__ckMd5`、`buvid3`、`bili_ticket`
- `refresh_token`、二维码登录的 `qrcode_key`
- 完整的取流 URL（查询参数里带签名）
- 图片 / 头像的完整 URL（只记主机名）

另外禁止：

- 调整 `redact` 步骤顺序，或把行首匹配放宽成任意位置。
- `bili_api` 请求日志记 URL query、header、cookie、响应体；`trace` 级输出凭据。
- 给凭据类型加 `Deref` 或派生 `Debug`。

## 验证

- `player` 单元测试：URL 脱敏（含无 scheme query / EDL / 请求头）。
- `scripts/accept/m1.sh` B4：`--api-selftest` 在 `BILINUX_LOG=trace` 下跑完，日志里不得出现 `SESSDATA=` 后跟值等模式。
- `scripts/accept/m2.sh` C4：扫描 `upsig=` / `mid=` / `e=` / `SESSDATA` 等。

## 相关

- 日志
- 错误类型
- 登录与会话
- 点播取流与选流
- 测试（fixture 脱敏）
