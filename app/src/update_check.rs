//! Manual update checking via GitHub Releases, SemVer comparison, release note
//! cleanup, and install-channel / distribution-aware update guidance.

use std::cmp::Ordering;
use std::fmt;
use std::time::Duration;

use serde::Deserialize;

pub const GITHUB_OWNER: &str = "12331ms";
pub const GITHUB_REPO: &str = "bilinux";
pub const DEFAULT_API_BASE: &str = "https://api.github.com";
pub const DEFAULT_WEB_BASE: &str = "https://github.com";
pub const RELEASES_PAGE_URL: &str = "https://github.com/12331ms/bilinux/releases";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const EMPTY_NOTES_FALLBACK: &str = "请前往发布页查看完整更新说明。";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreId {
    Num(u64),
    Alpha(String),
}

impl fmt::Display for PreId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Num(n) => write!(f, "{n}"),
            Self::Alpha(s) => f.write_str(s),
        }
    }
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.cmp(b),
            (Self::Num(_), Self::Alpha(_)) => Ordering::Less,
            (Self::Alpha(_), Self::Num(_)) => Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreId>,
}

impl Version {
    /// Parse a SemVer 2.0.0 string with an optional single leading `v`/`V`
    /// and optional `+build` metadata (ignored for comparison and display).
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let without_v = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        let without_build = match without_v.split_once('+') {
            Some((left, build)) => {
                if build.is_empty() {
                    return None;
                }
                left
            }
            None => without_v,
        };
        let (core, pre_raw) = match without_build.split_once('-') {
            Some((left, right)) => (left, Some(right)),
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parse_numeric_part(parts.next()?)?;
        let minor = parse_numeric_part(parts.next()?)?;
        let patch = parse_numeric_part(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        let mut pre = Vec::new();
        if let Some(pre_str) = pre_raw {
            if pre_str.is_empty() {
                return None;
            }
            for ident in pre_str.split('.') {
                if ident.is_empty()
                    || !ident
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                {
                    return None;
                }
                if ident.bytes().all(|b| b.is_ascii_digit()) {
                    pre.push(PreId::Num(ident.parse::<u64>().ok()?));
                } else {
                    pre.push(PreId::Alpha(ident.to_owned()));
                }
            }
        }
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("valid CARGO_PKG_VERSION")
    }
}

fn parse_numeric_part(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse::<u64>().ok()
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)) {
            Ordering::Equal => match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    for (a, b) in self.pre.iter().zip(other.pre.iter()) {
                        match a.cmp(b) {
                            Ordering::Equal => continue,
                            ord => return ord,
                        }
                    }
                    self.pre.len().cmp(&other.pre.len())
                }
            },
            ord => ord,
        }
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            f.write_str("-")?;
            for (idx, id) in self.pre.iter().enumerate() {
                if idx > 0 {
                    f.write_str(".")?;
                }
                write!(f, "{id}")?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: Version,
    pub tag: String,
    pub html_url: String,
    pub notes: String,
    pub assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate {
        current: Version,
        latest: Version,
    },
    Available {
        current: Version,
        release: ReleaseInfo,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateCheckError {
    Timeout,
    Network,
    RateLimited,
    NoRelease,
    HttpStatus(u16),
    InvalidResponse,
}

impl UpdateCheckError {
    pub fn user_message(&self) -> String {
        match self {
            Self::Timeout => "检查更新超时，请检查网络连接".to_owned(),
            Self::Network => "检查更新失败，请检查网络连接".to_owned(),
            Self::RateLimited => "GitHub 接口请求受限，请稍后再试".to_owned(),
            Self::NoRelease => "暂未找到已发布版本".to_owned(),
            Self::HttpStatus(code) => format!("检查更新失败（HTTP {code}）"),
            Self::InvalidResponse => "检查更新失败：版本信息格式无效".to_owned(),
        }
    }
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// Extract clean plain-text release notes from a GitHub Release Markdown body.
///
/// Strips everything from the first horizontal rule (`---` / `***` / `___`)
/// onwards (the packaging footer generated by `release.yml`), removes a
/// leading redundant `# bilinux ...` heading, and flattens basic Markdown syntax
/// into plain text suitable for a non-markup `gtk4::Label`.
pub fn extract_release_notes(body: &str) -> String {
    let normalized = body.replace("\r\n", "\n").replace('\r', "\n");
    let mut raw_lines = Vec::new();
    for line in normalized.lines() {
        let trimmed = line.trim();
        if matches!(trimmed, "---" | "***" | "___") {
            break;
        }
        raw_lines.push(line);
    }

    let mut lines: Vec<String> = Vec::new();
    let mut skipped_leading_title = false;
    let mut prev_blank = true;

    for line in raw_lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !prev_blank {
                lines.push(String::new());
                prev_blank = true;
            }
            continue;
        }

        if !skipped_leading_title && lines.is_empty() && is_redundant_title_heading(trimmed) {
            skipped_leading_title = true;
            continue;
        }
        skipped_leading_title = true;

        let cleaned = clean_markdown_line(trimmed);
        if cleaned.is_empty() {
            continue;
        }
        lines.push(cleaned);
        prev_blank = false;
    }

    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }

    let out = lines.join("\n");
    if out.is_empty() {
        EMPTY_NOTES_FALLBACK.to_owned()
    } else {
        out
    }
}

fn is_redundant_title_heading(trimmed: &str) -> bool {
    let stripped = trimmed.trim_start_matches('#');
    if stripped.len() == trimmed.len() || !stripped.starts_with(char::is_whitespace) {
        return false;
    }
    stripped.trim().to_ascii_lowercase().starts_with("bilinux")
}

fn clean_markdown_line(trimmed: &str) -> String {
    let content = if let Some(rest) = strip_heading_prefix(trimmed) {
        rest.to_owned()
    } else if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
    {
        format!("• {}", rest.trim_start())
    } else {
        trimmed.to_owned()
    };
    strip_inline_markdown(&content).trim().to_owned()
}

fn strip_heading_prefix(trimmed: &str) -> Option<&str> {
    let stripped = trimmed.trim_start_matches('#');
    if stripped.len() == trimmed.len() || !stripped.starts_with(char::is_whitespace) {
        return None;
    }
    Some(stripped.trim())
}

fn strip_inline_markdown(input: &str) -> String {
    let mut no_links = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open_bracket) = rest.find('[') {
        no_links.push_str(&rest[..open_bracket]);
        let after_bracket = &rest[open_bracket + 1..];
        if let Some(mid) = after_bracket.find("](") {
            let label = &after_bracket[..mid];
            let after_mid = &after_bracket[mid + 2..];
            if let Some(close_paren) = after_mid.find(')') {
                no_links.push_str(label);
                rest = &after_mid[close_paren + 1..];
                continue;
            }
        }
        no_links.push('[');
        rest = after_bracket;
    }
    no_links.push_str(rest);
    no_links.replace("**", "").replace('`', "")
}

fn user_agent() -> String {
    format!("bilinux/{}", env!("CARGO_PKG_VERSION"))
}

fn map_reqwest_err(err: &reqwest::Error) -> UpdateCheckError {
    if err.is_timeout() {
        UpdateCheckError::Timeout
    } else {
        UpdateCheckError::Network
    }
}

fn fallback_release_url(web_base: &str, tag: &str) -> String {
    if web_base == DEFAULT_WEB_BASE {
        format!("{RELEASES_PAGE_URL}/tag/{tag}")
    } else {
        format!("{web_base}/{GITHUB_OWNER}/{GITHUB_REPO}/releases/tag/{tag}")
    }
}

pub async fn check_for_updates() -> Result<UpdateCheckOutcome, UpdateCheckError> {
    check_for_updates_with(&Version::current(), DEFAULT_API_BASE, DEFAULT_WEB_BASE).await
}

pub async fn check_for_updates_with(
    current: &Version,
    api_base: &str,
    web_base: &str,
) -> Result<UpdateCheckOutcome, UpdateCheckError> {
    let api_base = api_base.trim_end_matches('/');
    let web_base = web_base.trim_end_matches('/');

    let client = reqwest::Client::builder()
        .user_agent(user_agent())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| UpdateCheckError::Network)?;

    let url = format!("{api_base}/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest");
    let response = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .map_err(|err| {
            let mapped = map_reqwest_err(&err);
            tracing::debug!(error = ?mapped, "update check request failed");
            mapped
        })?;

    let status = response.status();
    tracing::debug!(status = status.as_u16(), "update check response");

    let release = if status == reqwest::StatusCode::OK {
        let gh: GhRelease = response.json().await.map_err(|_| {
            tracing::debug!("update check response JSON decode failed");
            UpdateCheckError::InvalidResponse
        })?;
        release_from_api(gh, web_base)?
    } else if status == reqwest::StatusCode::FORBIDDEN
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        fetch_latest_via_redirect(web_base).await?
    } else if status == reqwest::StatusCode::NOT_FOUND {
        return Err(UpdateCheckError::NoRelease);
    } else {
        return Err(UpdateCheckError::HttpStatus(status.as_u16()));
    };

    tracing::debug!(tag = %release.tag, "update check resolved latest tag");

    if release.version > *current {
        Ok(UpdateCheckOutcome::Available {
            current: current.clone(),
            release,
        })
    } else {
        Ok(UpdateCheckOutcome::UpToDate {
            current: current.clone(),
            latest: release.version,
        })
    }
}

fn release_from_api(gh: GhRelease, web_base: &str) -> Result<ReleaseInfo, UpdateCheckError> {
    let tag = gh.tag_name.trim().to_owned();
    let version = Version::parse(&tag).ok_or(UpdateCheckError::InvalidResponse)?;
    let html_url = if gh.html_url.starts_with("https://") || gh.html_url.starts_with(web_base) {
        gh.html_url
    } else {
        fallback_release_url(web_base, &tag)
    };
    let default_prefix =
        format!("{DEFAULT_WEB_BASE}/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/");
    let web_prefix = format!("{web_base}/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/");
    let assets = gh
        .assets
        .into_iter()
        .filter(|asset| {
            asset.browser_download_url.starts_with(&default_prefix)
                || asset.browser_download_url.starts_with(&web_prefix)
        })
        .map(|asset| ReleaseAsset {
            name: asset.name,
            download_url: asset.browser_download_url,
        })
        .collect();
    let notes = extract_release_notes(gh.body.as_deref().unwrap_or(""));
    Ok(ReleaseInfo {
        version,
        tag,
        html_url,
        notes,
        assets,
    })
}

async fn fetch_latest_via_redirect(web_base: &str) -> Result<ReleaseInfo, UpdateCheckError> {
    let client = reqwest::Client::builder()
        .user_agent(user_agent())
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| UpdateCheckError::Network)?;

    let url = format!("{web_base}/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest");
    let response = client.get(url).send().await.map_err(|err| {
        let mapped = map_reqwest_err(&err);
        tracing::debug!(error = ?mapped, "update check redirect fallback failed");
        mapped
    })?;

    let status = response.status();
    tracing::debug!(status = status.as_u16(), "update check redirect response");
    if !status.is_redirection() {
        return Err(UpdateCheckError::RateLimited);
    }

    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .ok_or(UpdateCheckError::NoRelease)?;

    let after_marker = location
        .split_once("/releases/tag/")
        .map(|(_, rest)| rest)
        .ok_or(UpdateCheckError::NoRelease)?;
    let tag = after_marker
        .split(['?', '#', '/'])
        .next()
        .unwrap_or("")
        .trim();
    if tag.is_empty() {
        return Err(UpdateCheckError::NoRelease);
    }
    let version = Version::parse(tag).ok_or(UpdateCheckError::InvalidResponse)?;
    Ok(ReleaseInfo {
        version,
        tag: tag.to_owned(),
        html_url: fallback_release_url(web_base, tag),
        notes: extract_release_notes(""),
        assets: Vec::new(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallChannel {
    Aur,
    AurBin,
    AptRepo,
    DnfRepo,
    ArchPkgbuild,
    ArchPkg,
    Deb,
    Rpm,
    Unknown,
}

impl InstallChannel {
    pub fn current() -> Self {
        Self::from_env(option_env!("BILINUX_UPDATE_CHANNEL"))
    }

    fn from_env(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("aur") => Self::Aur,
            Some("aur-bin") => Self::AurBin,
            Some("apt-repo") => Self::AptRepo,
            Some("dnf-repo") => Self::DnfRepo,
            Some("arch-pkgbuild") => Self::ArchPkgbuild,
            Some("arch-pkg") => Self::ArchPkg,
            Some("deb") => Self::Deb,
            Some("rpm") => Self::Rpm,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConfiguredRepos {
    pub apt: bool,
    pub dnf: bool,
}

pub fn detect_configured_repos() -> ConfiguredRepos {
    use std::path::Path;
    ConfiguredRepos {
        apt: Path::new("/etc/apt/sources.list.d/bilinux.sources").exists()
            || Path::new("/etc/apt/sources.list.d/bilinux.list").exists(),
        dnf: Path::new("/etc/yum.repos.d/bilinux.repo").exists(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DistroInfo {
    pub id: String,
    pub id_like: Vec<String>,
    pub version_id: String,
    pub ubuntu_codename: String,
}

impl DistroInfo {
    pub fn is_arch_family(&self) -> bool {
        matches!(
            self.id.as_str(),
            "arch" | "cachyos" | "endeavouros" | "manjaro" | "garuda" | "artix"
        ) || self.id_like.iter().any(|s| s == "arch")
    }
}

pub fn parse_os_release(content: &str) -> DistroInfo {
    let mut info = DistroInfo::default();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, raw_val)) = trimmed.split_once('=') else {
            continue;
        };
        let val = unquote_os_release(raw_val.trim()).to_ascii_lowercase();
        match key.trim() {
            "ID" => info.id = val,
            "ID_LIKE" => {
                info.id_like = val.split_ascii_whitespace().map(str::to_owned).collect();
            }
            "VERSION_ID" => info.version_id = val,
            "UBUNTU_CODENAME" => info.ubuntu_codename = val,
            _ => {}
        }
    }
    info
}

fn unquote_os_release(val: &str) -> &str {
    if val.len() >= 2
        && ((val.starts_with('"') && val.ends_with('"'))
            || (val.starts_with('\'') && val.ends_with('\'')))
    {
        &val[1..val.len() - 1]
    } else {
        val
    }
}

pub fn detect_distro() -> DistroInfo {
    std::fs::read_to_string("/etc/os-release")
        .map(|content| parse_os_release(&content))
        .unwrap_or_default()
}

fn contains_token_not_followed_by_digit(haystack: &str, needle: &str) -> bool {
    let mut search = haystack;
    while let Some(idx) = search.find(needle) {
        let end = idx + needle.len();
        let next_is_digit = search[end..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit());
        if !next_is_digit {
            return true;
        }
        search = &search[end..];
    }
    false
}

fn match_arch_asset<'a>(arch: &str, assets: &'a [ReleaseAsset]) -> Option<&'a ReleaseAsset> {
    if arch != "x86_64" {
        return None;
    }
    assets.iter().find(|asset| {
        let name = asset.name.to_ascii_lowercase();
        name.starts_with("bilinux-") && name.ends_with("-x86_64.pkg.tar.zst")
    })
}

pub fn match_release_asset<'a>(
    distro: &DistroInfo,
    arch: &str,
    assets: &'a [ReleaseAsset],
) -> Option<&'a ReleaseAsset> {
    if arch != "x86_64" {
        return None;
    }

    if distro.is_arch_family() {
        return match_arch_asset(arch, assets);
    }

    if distro.id == "ubuntu" {
        if distro.version_id.is_empty() {
            return None;
        }
        let needle = format!("ubuntu{}", distro.version_id);
        return assets.iter().find(|asset| {
            let name = asset.name.to_ascii_lowercase();
            name.ends_with("amd64.deb") && contains_token_not_followed_by_digit(&name, &needle)
        });
    }

    if distro.id == "debian" {
        let major = distro.version_id.split('.').next().unwrap_or("");
        if major.is_empty() {
            return None;
        }
        let needle = format!("debian{major}");
        return assets.iter().find(|asset| {
            let name = asset.name.to_ascii_lowercase();
            name.ends_with("amd64.deb") && contains_token_not_followed_by_digit(&name, &needle)
        });
    }

    if distro.id == "fedora" || distro.id_like.iter().any(|s| s == "fedora") {
        if distro.version_id.is_empty() {
            return None;
        }
        let needle = format!("fc{}", distro.version_id);
        return assets.iter().find(|asset| {
            let name = asset.name.to_ascii_lowercase();
            name.ends_with("x86_64.rpm") && contains_token_not_followed_by_digit(&name, &needle)
        });
    }

    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateGuidance {
    pub hint: String,
    pub command: Option<String>,
    pub primary_label: String,
    pub primary_url: String,
    pub release_page_url: Option<String>,
}

pub fn build_guidance(
    channel: InstallChannel,
    distro: &DistroInfo,
    repos: ConfiguredRepos,
    arch: &str,
    release: &ReleaseInfo,
) -> UpdateGuidance {
    match channel {
        InstallChannel::Aur => UpdateGuidance {
            hint: "当前通过 AUR 安装，可使用 AUR 助手更新：".to_owned(),
            command: Some("yay -Syu bilinux".to_owned()),
            primary_label: "前往发布页".to_owned(),
            primary_url: release.html_url.clone(),
            release_page_url: None,
        },
        InstallChannel::AurBin => UpdateGuidance {
            hint: "当前通过 AUR（预编译包）安装，可使用 AUR 助手更新：".to_owned(),
            command: Some("yay -Syu bilinux-bin".to_owned()),
            primary_label: "前往发布页".to_owned(),
            primary_url: release.html_url.clone(),
            release_page_url: None,
        },
        InstallChannel::AptRepo => apt_repo_guidance(release),
        InstallChannel::DnfRepo => dnf_repo_guidance(release),
        InstallChannel::ArchPkgbuild | InstallChannel::ArchPkg => {
            arch_pkg_or_fallback(arch, release)
        }
        InstallChannel::Deb | InstallChannel::Rpm | InstallChannel::Unknown => {
            if repos.apt && !distro.is_arch_family() {
                return apt_repo_guidance(release);
            }
            if repos.dnf && !distro.is_arch_family() {
                return dnf_repo_guidance(release);
            }
            if distro.is_arch_family() {
                return arch_pkg_or_fallback(arch, release);
            }
            if let Some(asset) = match_release_asset(distro, arch, &release.assets) {
                let name_lower = asset.name.to_ascii_lowercase();
                if name_lower.ends_with(".deb") {
                    return UpdateGuidance {
                        hint: format!(
                            "已匹配当前系统安装包：{}，下载后在下载目录执行以下命令安装：",
                            asset.name
                        ),
                        command: Some(format!("sudo apt install ./{}", asset.name)),
                        primary_label: "下载 .deb 安装包".to_owned(),
                        primary_url: asset.download_url.clone(),
                        release_page_url: Some(release.html_url.clone()),
                    };
                }
                if name_lower.ends_with(".rpm") {
                    return UpdateGuidance {
                        hint: format!(
                            "已匹配当前系统安装包：{}，下载后在下载目录执行以下命令安装：",
                            asset.name
                        ),
                        command: Some(format!("sudo dnf install ./{}", asset.name)),
                        primary_label: "下载 .rpm 安装包".to_owned(),
                        primary_url: asset.download_url.clone(),
                        release_page_url: Some(release.html_url.clone()),
                    };
                }
            }
            UpdateGuidance {
                hint: "请前往 GitHub Releases 下载适用于当前系统的安装包或源码。".to_owned(),
                command: None,
                primary_label: "前往发布页".to_owned(),
                primary_url: release.html_url.clone(),
                release_page_url: None,
            }
        }
    }
}

fn apt_repo_guidance(release: &ReleaseInfo) -> UpdateGuidance {
    UpdateGuidance {
        hint: "当前通过 APT 软件源安装，可使用系统包管理器更新：".to_owned(),
        command: Some("sudo apt update && sudo apt upgrade".to_owned()),
        primary_label: "前往发布页".to_owned(),
        primary_url: release.html_url.clone(),
        release_page_url: None,
    }
}

fn dnf_repo_guidance(release: &ReleaseInfo) -> UpdateGuidance {
    UpdateGuidance {
        hint: "当前通过 DNF 软件源安装，可使用系统包管理器更新：".to_owned(),
        command: Some("sudo dnf upgrade bilinux".to_owned()),
        primary_label: "前往发布页".to_owned(),
        primary_url: release.html_url.clone(),
        release_page_url: None,
    }
}

fn arch_pkg_or_fallback(arch: &str, release: &ReleaseInfo) -> UpdateGuidance {
    if let Some(asset) = match_arch_asset(arch, &release.assets) {
        return UpdateGuidance {
            hint: format!(
                "已匹配 Arch 预编译安装包：{}，下载后在下载目录执行以下命令安装：",
                asset.name
            ),
            command: Some(format!("sudo pacman -U ./{}", asset.name)),
            primary_label: "下载 Arch 安装包".to_owned(),
            primary_url: asset.download_url.clone(),
            release_page_url: Some(release.html_url.clone()),
        };
    }
    arch_guidance(release)
}

fn arch_guidance(release: &ReleaseInfo) -> UpdateGuidance {
    UpdateGuidance {
        hint: "Arch 系可通过 AUR 或最新 PKGBUILD（makepkg -si）更新。".to_owned(),
        command: None,
        primary_label: "前往发布页".to_owned(),
        primary_url: release.html_url.clone(),
        release_page_url: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn sample_assets(ver: &str) -> Vec<ReleaseAsset> {
        let base =
            format!("{DEFAULT_WEB_BASE}/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/v{ver}");
        vec![
            ReleaseAsset {
                name: format!("bilinux_{ver}-1.ubuntu24.04_amd64.deb"),
                download_url: format!("{base}/bilinux_{ver}-1.ubuntu24.04_amd64.deb"),
            },
            ReleaseAsset {
                name: format!("bilinux_{ver}-1.ubuntu26.04_amd64.deb"),
                download_url: format!("{base}/bilinux_{ver}-1.ubuntu26.04_amd64.deb"),
            },
            ReleaseAsset {
                name: format!("bilinux_{ver}-1.debian13_amd64.deb"),
                download_url: format!("{base}/bilinux_{ver}-1.debian13_amd64.deb"),
            },
            ReleaseAsset {
                name: format!("bilinux-{ver}-1.fc42.x86_64.rpm"),
                download_url: format!("{base}/bilinux-{ver}-1.fc42.x86_64.rpm"),
            },
            ReleaseAsset {
                name: format!("bilinux-{ver}-1-x86_64.pkg.tar.zst"),
                download_url: format!("{base}/bilinux-{ver}-1-x86_64.pkg.tar.zst"),
            },
        ]
    }

    fn sample_release(ver: &str) -> ReleaseInfo {
        ReleaseInfo {
            version: Version::parse(ver).unwrap(),
            tag: format!("v{ver}"),
            html_url: format!("{RELEASES_PAGE_URL}/tag/v{ver}"),
            notes: "• 修复已知问题".to_owned(),
            assets: sample_assets(ver),
        }
    }

    #[test]
    fn semver_parse_display_and_ordering() {
        let v = Version::parse("v1.2.3").unwrap();
        assert_eq!(v.to_string(), "1.2.3");
        assert_eq!(Version::parse(" V1.2.3+build.42 ").unwrap(), v);
        assert_eq!(
            Version::parse("1.2.3-rc.1").unwrap().to_string(),
            "1.2.3-rc.1"
        );
        assert!(Version::parse("0.2.3").unwrap() > Version::parse("0.2.2").unwrap());
        assert!(Version::parse("1.0.0").unwrap() > Version::parse("1.0.0-rc.1").unwrap());
        assert!(
            Version::parse("1.0.0-alpha.2").unwrap() < Version::parse("1.0.0-alpha.10").unwrap()
        );
        assert!(Version::parse("1.0.0-1").unwrap() < Version::parse("1.0.0-alpha").unwrap());
        assert!(Version::parse("1.0.0-alpha").unwrap() < Version::parse("1.0.0-alpha.1").unwrap());
        assert_eq!(
            Version::parse("1.0.0+exp.sha").unwrap(),
            Version::parse("1.0.0").unwrap()
        );
        for bad in ["", "1.2", "1.2.3.4", "vv1.2.3", "1.2.x", "1.2.3-", "1.2.3+"] {
            assert!(Version::parse(bad).is_none(), "expected None for {bad:?}");
        }
    }

    #[test]
    fn extract_release_notes_cleans_markdown_and_strips_footer() {
        let body = "\
## bilinux v0.3.0

### 新增功能
- 支持 **手动检查更新**，详见 [文档](https://example.com/docs)
* 优化 `libmpv` 初始化速度


### 修复
- 修复若干问题

---

### 预编译安装包
- Ubuntu 24.04
";
        let notes = extract_release_notes(body);
        assert_eq!(
            notes,
            "新增功能\n• 支持 手动检查更新，详见 文档\n• 优化 libmpv 初始化速度\n\n修复\n• 修复若干问题"
        );
        assert_eq!(extract_release_notes(""), EMPTY_NOTES_FALLBACK);
        assert_eq!(
            extract_release_notes("## bilinux v0.3.0\n\n---\nfooter"),
            EMPTY_NOTES_FALLBACK
        );
    }

    #[test]
    fn parse_os_release_and_match_assets() {
        let assets = sample_assets("0.3.0");

        let ubuntu24 = parse_os_release(
            "ID=ubuntu\nVERSION_ID=\"24.04\"\nUBUNTU_CODENAME=noble\nID_LIKE=debian\n",
        );
        assert_eq!(ubuntu24.ubuntu_codename, "noble");
        assert_eq!(
            match_release_asset(&ubuntu24, "x86_64", &assets).map(|a| a.name.as_str()),
            Some("bilinux_0.3.0-1.ubuntu24.04_amd64.deb")
        );
        assert!(match_release_asset(&ubuntu24, "aarch64", &assets).is_none());

        let ubuntu26 = parse_os_release("ID=ubuntu\nVERSION_ID=\"26.04\"\n");
        assert_eq!(
            match_release_asset(&ubuntu26, "x86_64", &assets).map(|a| a.name.as_str()),
            Some("bilinux_0.3.0-1.ubuntu26.04_amd64.deb")
        );

        let ubuntu22 = parse_os_release("ID=ubuntu\nVERSION_ID=\"22.04\"\n");
        assert!(match_release_asset(&ubuntu22, "x86_64", &assets).is_none());

        let debian13 = parse_os_release("ID=debian\nVERSION_ID=\"13.1\"\n");
        assert_eq!(
            match_release_asset(&debian13, "x86_64", &assets).map(|a| a.name.as_str()),
            Some("bilinux_0.3.0-1.debian13_amd64.deb")
        );

        let debian1 = parse_os_release("ID=debian\nVERSION_ID=\"1\"\n");
        assert!(match_release_asset(&debian1, "x86_64", &assets).is_none());

        let fedora42 = parse_os_release("ID=fedora\nVERSION_ID=42\n");
        assert_eq!(
            match_release_asset(&fedora42, "x86_64", &assets).map(|a| a.name.as_str()),
            Some("bilinux-0.3.0-1.fc42.x86_64.rpm")
        );

        let cachyos = parse_os_release("# comment\nID=cachyos\nID_LIKE=\"arch\"\n");
        assert!(cachyos.is_arch_family());
        assert_eq!(
            match_release_asset(&cachyos, "x86_64", &assets).map(|a| a.name.as_str()),
            Some("bilinux-0.3.0-1-x86_64.pkg.tar.zst")
        );
        assert!(match_release_asset(&cachyos, "aarch64", &assets).is_none());
    }

    #[test]
    fn build_guidance_covers_channels_and_fallbacks() {
        let release = sample_release("0.3.0");
        let mut release_no_arch = release.clone();
        release_no_arch
            .assets
            .retain(|a| !a.name.ends_with(".pkg.tar.zst"));
        let unknown_distro = DistroInfo::default();
        let no_repos = ConfiguredRepos::default();
        let apt_repo = ConfiguredRepos {
            apt: true,
            dnf: false,
        };
        let dnf_repo = ConfiguredRepos {
            apt: false,
            dnf: true,
        };
        let ubuntu24 = parse_os_release("ID=ubuntu\nVERSION_ID=\"24.04\"\n");
        let fedora42 = parse_os_release("ID=fedora\nVERSION_ID=42\n");
        let arch = parse_os_release("ID=arch\n");

        assert_eq!(
            InstallChannel::from_env(Some("aur-bin")),
            InstallChannel::AurBin
        );
        assert_eq!(
            InstallChannel::from_env(Some("arch-pkg")),
            InstallChannel::ArchPkg
        );
        assert_eq!(
            InstallChannel::from_env(Some("other")),
            InstallChannel::Unknown
        );

        let aur = build_guidance(
            InstallChannel::Aur,
            &unknown_distro,
            no_repos,
            "x86_64",
            &release,
        );
        assert_eq!(aur.command.as_deref(), Some("yay -Syu bilinux"));
        assert_eq!(aur.release_page_url, None);

        let aur_bin = build_guidance(
            InstallChannel::AurBin,
            &unknown_distro,
            no_repos,
            "x86_64",
            &release,
        );
        assert_eq!(aur_bin.command.as_deref(), Some("yay -Syu bilinux-bin"));

        let apt = build_guidance(
            InstallChannel::AptRepo,
            &ubuntu24,
            no_repos,
            "x86_64",
            &release,
        );
        assert_eq!(
            apt.command.as_deref(),
            Some("sudo apt update && sudo apt upgrade")
        );

        let apt_override_deb =
            build_guidance(InstallChannel::Deb, &ubuntu24, apt_repo, "x86_64", &release);
        assert_eq!(
            apt_override_deb.command.as_deref(),
            Some("sudo apt update && sudo apt upgrade")
        );
        assert_eq!(apt_override_deb.release_page_url, None);

        let apt_override_unknown = build_guidance(
            InstallChannel::Unknown,
            &ubuntu24,
            apt_repo,
            "x86_64",
            &release,
        );
        assert_eq!(
            apt_override_unknown.command.as_deref(),
            Some("sudo apt update && sudo apt upgrade")
        );

        let dnf = build_guidance(
            InstallChannel::DnfRepo,
            &fedora42,
            no_repos,
            "x86_64",
            &release,
        );
        assert_eq!(dnf.command.as_deref(), Some("sudo dnf upgrade bilinux"));

        let dnf_override_rpm =
            build_guidance(InstallChannel::Rpm, &fedora42, dnf_repo, "x86_64", &release);
        assert_eq!(
            dnf_override_rpm.command.as_deref(),
            Some("sudo dnf upgrade bilinux")
        );
        assert_eq!(dnf_override_rpm.release_page_url, None);

        let dnf_override_unknown = build_guidance(
            InstallChannel::Unknown,
            &fedora42,
            dnf_repo,
            "x86_64",
            &release,
        );
        assert_eq!(
            dnf_override_unknown.command.as_deref(),
            Some("sudo dnf upgrade bilinux")
        );

        let arch_pkg = build_guidance(InstallChannel::ArchPkg, &arch, no_repos, "x86_64", &release);
        assert_eq!(arch_pkg.primary_label, "下载 Arch 安装包");
        assert_eq!(
            arch_pkg.command.as_deref(),
            Some("sudo pacman -U ./bilinux-0.3.0-1-x86_64.pkg.tar.zst")
        );
        assert_eq!(
            arch_pkg.release_page_url.as_deref(),
            Some(release.html_url.as_str())
        );

        let pkgbuild_with_pkg = build_guidance(
            InstallChannel::ArchPkgbuild,
            &unknown_distro,
            no_repos,
            "x86_64",
            &release,
        );
        assert_eq!(pkgbuild_with_pkg.primary_label, "下载 Arch 安装包");

        let pkgbuild_fallback = build_guidance(
            InstallChannel::ArchPkgbuild,
            &unknown_distro,
            no_repos,
            "x86_64",
            &release_no_arch,
        );
        assert_eq!(pkgbuild_fallback.command, None);
        assert!(pkgbuild_fallback.hint.contains("PKGBUILD"));

        let arch_fallback = build_guidance(
            InstallChannel::Unknown,
            &arch,
            no_repos,
            "x86_64",
            &release_no_arch,
        );
        assert_eq!(arch_fallback.command, None);
        assert!(arch_fallback.hint.contains("AUR"));

        let deb = build_guidance(InstallChannel::Deb, &ubuntu24, no_repos, "x86_64", &release);
        assert_eq!(deb.primary_label, "下载 .deb 安装包");
        assert_eq!(
            deb.command.as_deref(),
            Some("sudo apt install ./bilinux_0.3.0-1.ubuntu24.04_amd64.deb")
        );
        assert_eq!(
            deb.release_page_url.as_deref(),
            Some(release.html_url.as_str())
        );

        let rpm = build_guidance(InstallChannel::Rpm, &fedora42, no_repos, "x86_64", &release);
        assert_eq!(rpm.primary_label, "下载 .rpm 安装包");
        assert_eq!(
            rpm.command.as_deref(),
            Some("sudo dnf install ./bilinux-0.3.0-1.fc42.x86_64.rpm")
        );
        assert_eq!(
            rpm.release_page_url.as_deref(),
            Some(release.html_url.as_str())
        );

        let fallback = build_guidance(
            InstallChannel::Unknown,
            &unknown_distro,
            no_repos,
            "x86_64",
            &release,
        );
        assert_eq!(fallback.primary_label, "前往发布页");
        assert_eq!(fallback.command, None);
        assert_eq!(fallback.release_page_url, None);
    }

    #[tokio::test]
    async fn api_available_filters_assets_and_cleans_notes() {
        let server = MockServer::start().await;
        let web_base = server.uri();
        let valid_dl = format!(
            "{web_base}/{GITHUB_OWNER}/{GITHUB_REPO}/releases/download/v0.3.0/bilinux_0.3.0-1.ubuntu24.04_amd64.deb"
        );
        let payload = serde_json::json!({
            "tag_name": "v0.3.0",
            "html_url": format!("{web_base}/{GITHUB_OWNER}/{GITHUB_REPO}/releases/tag/v0.3.0"),
            "body": "## bilinux v0.3.0\n\n- 新增检查更新\n\n---\n\nignored footer",
            "assets": [
                {
                    "name": "bilinux_0.3.0-1.ubuntu24.04_amd64.deb",
                    "browser_download_url": valid_dl,
                },
                {
                    "name": "evil.deb",
                    "browser_download_url": "https://evil.example/evil.deb",
                }
            ]
        });

        Mock::given(method("GET"))
            .and(path(format!(
                "/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest"
            )))
            .and(header("accept", "application/vnd.github+json"))
            .and(header(
                "user-agent",
                format!("bilinux/{}", env!("CARGO_PKG_VERSION")),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(payload))
            .mount(&server)
            .await;

        let current = Version::parse("0.2.2").unwrap();
        let outcome = check_for_updates_with(&current, &server.uri(), &web_base)
            .await
            .unwrap();
        match outcome {
            UpdateCheckOutcome::Available {
                current: c,
                release,
            } => {
                assert_eq!(c, current);
                assert_eq!(release.version, Version::parse("0.3.0").unwrap());
                assert_eq!(release.notes, "• 新增检查更新");
                assert_eq!(release.assets.len(), 1);
                assert_eq!(
                    release.assets[0].name,
                    "bilinux_0.3.0-1.ubuntu24.04_amd64.deb"
                );
            }
            other => panic!("expected Available, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn api_up_to_date_when_current_matches_or_newer() {
        let server = MockServer::start().await;
        let payload = serde_json::json!({
            "tag_name": "v0.2.2",
            "html_url": format!("{RELEASES_PAGE_URL}/tag/v0.2.2"),
            "body": "",
            "assets": []
        });

        Mock::given(method("GET"))
            .and(path(format!(
                "/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest"
            )))
            .respond_with(ResponseTemplate::new(200).set_body_json(payload))
            .mount(&server)
            .await;

        let current = Version::parse("0.2.3").unwrap();
        let outcome = check_for_updates_with(&current, &server.uri(), &server.uri())
            .await
            .unwrap();
        assert_eq!(
            outcome,
            UpdateCheckOutcome::UpToDate {
                current,
                latest: Version::parse("0.2.2").unwrap(),
            }
        );
    }

    #[tokio::test]
    async fn api_rate_limit_falls_back_to_redirect() {
        let server = MockServer::start().await;
        let web_base = server.uri();

        Mock::given(method("GET"))
            .and(path(format!(
                "/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest"
            )))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path(format!(
                "/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest"
            )))
            .respond_with(ResponseTemplate::new(302).insert_header(
                "location",
                format!("{web_base}/{GITHUB_OWNER}/{GITHUB_REPO}/releases/tag/v0.4.0?from=nav"),
            ))
            .mount(&server)
            .await;

        let current = Version::parse("0.2.2").unwrap();
        let outcome = check_for_updates_with(&current, &server.uri(), &web_base)
            .await
            .unwrap();
        match outcome {
            UpdateCheckOutcome::Available { release, .. } => {
                assert_eq!(release.version, Version::parse("0.4.0").unwrap());
                assert_eq!(release.tag, "v0.4.0");
                assert_eq!(
                    release.html_url,
                    format!("{web_base}/{GITHUB_OWNER}/{GITHUB_REPO}/releases/tag/v0.4.0")
                );
                assert!(release.assets.is_empty());
            }
            other => panic!("expected Available via redirect, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn api_404_and_500_map_to_expected_errors() {
        let server_404 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!(
                "/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest"
            )))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server_404)
            .await;
        let current = Version::parse("0.2.2").unwrap();
        assert_eq!(
            check_for_updates_with(&current, &server_404.uri(), &server_404.uri()).await,
            Err(UpdateCheckError::NoRelease)
        );

        let server_500 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!(
                "/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest"
            )))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server_500)
            .await;
        assert_eq!(
            check_for_updates_with(&current, &server_500.uri(), &server_500.uri()).await,
            Err(UpdateCheckError::HttpStatus(500))
        );
    }
}
