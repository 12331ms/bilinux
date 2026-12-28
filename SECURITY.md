# 安全政策 / Security Policy

## 报告安全漏洞

如果你发现了涉及凭据泄露、鉴权绕过、远程代码执行或本地安全边界的问题，**请勿提交公开 Issue**。

请通过 GitHub 仓库的 **Security → Advisories → Report a vulnerability**（GitHub Security Advisories）私密提交报告，并在报告中尽量包含：

- 影响版本或 commit
- 复现步骤与环境（发行版、合成器、GPU、`libmpv` 版本）
- 潜在影响范围（请移除所有真实账号凭据）

## 提交公开 Issue / 日志时的隐私提醒

粘贴任何日志或截图前，请务必确认**不包含**以下信息：

- `SESSDATA`、`bili_jct`、`DedeUserID`、`DedeUserID__ckMd5`、`refresh_token`、`qrcode_key`
- 带签名的完整取流 URL 或包含 `auth_key` 的字幕 URL
- 带有个人标识参数的完整网页链接或头像 URL

## 项目现有的安全措施

- 登录凭据通过 `oo7` 写入系统 Secret Service（`gnome-keyring` / `kwallet6`），不落明文文件。
- 认证 Cookie 在 HTTPS 上附加 `Secure`（`SESSDATA` 另附 `HttpOnly`），拒绝 HTTPS→HTTP 降级重定向。
- `crates/player/src/log.rs` 与 `crates/bili-api` 统一脱敏 mpv 日志、错误消息、URL 与凭据类型的 `Display` / `Debug` 输出，详见 [docs/architecture/log-redaction.md](./docs/architecture/log-redaction.md)。
- 游客模式配置损坏或不可读时默认保持 fail-closed 游客状态。
