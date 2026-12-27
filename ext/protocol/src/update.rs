//! Shared GitHub Releases update constants, tag validation, and download URL security checks.

use crate::version::{SemVer, parse_version};
use anyhow::{Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use std::fmt;
use url::Url;

/// GitHub organization/user owning the official Avalonz release repository.
pub const GITHUB_RELEASE_OWNER: &str = "Arturia552";
/// GitHub repository name hosting official Avalonz releases.
pub const GITHUB_RELEASE_REPO: &str = "avaloon";
/// Fixed update manifest URL for Windows desktop releases.
pub const WINDOWS_UPDATE_MANIFEST_URL: &str =
    "https://github.com/Arturia552/avaloon/releases/download/windows-latest/update.json";
/// Fixed update manifest URL for Android APK releases.
pub const ANDROID_UPDATE_MANIFEST_URL: &str =
    "https://github.com/Arturia552/avaloon/releases/download/android-latest/update.json";
/// Expected Windows installer asset file name.
pub const WINDOWS_INSTALLER_NAME: &str = "Avalonz-setup.exe";
/// Expected Android APK asset file name.
pub const ANDROID_APK_NAME: &str = "Avalonz.apk";
/// Maximum HTTP redirect hops allowed when fetching release manifests or installers.
pub const MAX_RELEASE_REDIRECTS: usize = 5;

const GITHUB_HOST: &str = "github.com";
const ALLOWED_REDIRECT_CDN_HOSTS: &[&str] = &[
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

/// Supported release distribution platforms for in-app updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReleasePlatform {
    /// Windows desktop installer (`Avalonz-setup.exe`).
    Windows,
    /// Android APK package (`Avalonz.apk`).
    Android,
}

impl ReleasePlatform {
    /// Returns the lowercase manifest platform identifier (`"windows"` or `"android"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Android => "android",
        }
    }

    /// Returns the fixed `update.json` manifest URL for this platform.
    #[must_use]
    pub const fn manifest_url(self) -> &'static str {
        match self {
            Self::Windows => WINDOWS_UPDATE_MANIFEST_URL,
            Self::Android => ANDROID_UPDATE_MANIFEST_URL,
        }
    }

    /// Returns the expected release asset file name for this platform.
    #[must_use]
    pub const fn artifact_name(self) -> &'static str {
        match self {
            Self::Windows => WINDOWS_INSTALLER_NAME,
            Self::Android => ANDROID_APK_NAME,
        }
    }
}

impl fmt::Display for ReleasePlatform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Parses a strict three-segment stable SemVer string (`major.minor.patch`).
///
/// Rejects prerelease identifiers (`-...`), build metadata (`+...`), leading zeros,
/// and leading or trailing whitespace.
#[must_use]
pub fn parse_stable_version(raw: &str) -> Option<SemVer> {
    if raw.is_empty() || raw.contains(['-', '+']) || raw != raw.trim() {
        return None;
    }
    let parsed = parse_version(raw)?;
    (!parsed.is_prerelease() && raw == parsed.to_string()).then_some(parsed)
}

/// Validates that `tag` matches `windows-v<version>` for a strict stable `version`.
///
/// # Errors
/// Returns an error if `version` is not a strict `major.minor.patch` version or
/// `tag` does not exactly equal `windows-v<version>`.
pub fn validate_windows_tag(tag: &str, version: &str) -> Result<()> {
    ensure!(
        parse_stable_version(version).is_some(),
        "Windows 版本号无效"
    );
    let expected = format!("windows-v{version}");
    ensure!(tag == expected, "Windows 发布标签与版本不匹配");
    Ok(())
}

/// Validates that `tag` matches `android-v<version>+<build>` for a strict stable `version`
/// and Android `versionCode` `build` in `1..=i32::MAX`.
///
/// # Errors
/// Returns an error if `version` is not a strict `major.minor.patch` version, `build` is
/// outside `1..=i32::MAX`, or `tag` does not exactly equal `android-v<version>+<build>`.
pub fn validate_android_tag(tag: &str, version: &str, build: u32) -> Result<()> {
    ensure!(
        parse_stable_version(version).is_some(),
        "Android 版本号无效"
    );
    ensure!(is_valid_android_build(build), "Android 构建号无效");
    let expected = format!("android-v{version}+{build}");
    ensure!(tag == expected, "Android 发布标签与版本或构建号不匹配");
    Ok(())
}

/// Validates a Windows installer HTTPS download URL against `expected_version` and `expected_tag`.
///
/// Requires `https://github.com/Arturia552/avaloon/releases/download/windows-v<ver>/Avalonz-setup.exe`
/// with no explicit port, userinfo, query, fragment, path traversal, or encoded separators/dots.
///
/// # Errors
/// Returns an error if the version, tag, or URL fails any format or consistency check.
pub fn validate_windows_installer_url(
    raw_url: &str,
    expected_version: &str,
    expected_tag: &str,
) -> Result<Url> {
    validate_windows_tag(expected_tag, expected_version)?;
    let (url, tag_segment, asset_name) = parse_initial_release_download_url(raw_url)?;
    ensure!(
        tag_segment == expected_tag && asset_name == WINDOWS_INSTALLER_NAME,
        "Windows 安装包地址与版本或标签不匹配"
    );
    Ok(url)
}

/// Validates an Android APK HTTPS download URL and returns `(url, version, build)`.
///
/// Requires `https://github.com/Arturia552/avaloon/releases/download/android-v<ver>%2B<build>/Avalonz.apk`
/// (supporting `%2B`, `%2b`, or literal `+` between version and build) with no explicit port,
/// userinfo, query, fragment, path traversal, or encoded separators/dots. When any `expected_*`
/// argument is `Some`, it must match the version, build, or canonical tag extracted from `raw_url`.
///
/// # Errors
/// Returns an error if the URL, extracted version/build, asset name, or any expected value is invalid.
pub fn validate_android_apk_url(
    raw_url: &str,
    expected_version: Option<&str>,
    expected_build: Option<u32>,
    expected_tag: Option<&str>,
) -> Result<(Url, String, u32)> {
    let (url, tag_segment, asset_name) = parse_initial_release_download_url(raw_url)?;
    ensure!(asset_name == ANDROID_APK_NAME, "Android 安装包文件名无效");
    let (version, build) = parse_android_url_tag_segment(tag_segment)?;
    if let Some(expected) = expected_version {
        ensure!(
            parse_stable_version(expected).is_some() && version == expected,
            "Android 安装包地址与版本号不匹配"
        );
    }
    if let Some(expected) = expected_build {
        ensure!(
            is_valid_android_build(expected) && build == expected,
            "Android 安装包地址与构建号不匹配"
        );
    }
    if let Some(expected) = expected_tag {
        validate_android_tag(expected, &version, build)?;
    }
    Ok((url, version, build))
}

/// Validates an HTTP redirect target URL when downloading release manifests or installers.
///
/// Allows HTTPS URLs on the default port (`443`) with no userinfo, fragment, or path traversal,
/// restricted to `github.com` under `/Arturia552/avaloon/releases/download/` or GitHub's signed
/// release CDN hosts (`release-assets.githubusercontent.com`, `objects.githubusercontent.com`,
/// `github-releases.githubusercontent.com`). Signed CDN query parameters are permitted.
///
/// # Errors
/// Returns an error if `next` violates scheme, host, port, userinfo, fragment, or path rules.
pub fn validate_release_redirect_url(next: &Url) -> Result<()> {
    ensure!(
        !next
            .as_str()
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace()),
        "重定向地址包含非法字符"
    );
    ensure!(next.scheme() == "https", "重定向地址必须使用 HTTPS");
    ensure!(
        next.port().is_none() && next.port_or_known_default() == Some(443),
        "重定向地址仅允许默认 HTTPS 端口"
    );
    ensure!(
        next.username().is_empty() && next.password().is_none(),
        "重定向地址不得包含用户信息"
    );
    ensure!(next.fragment().is_none(), "重定向地址不得包含锚点");
    validate_safe_path(next.path())?;

    let host = next
        .host_str()
        .ok_or_else(|| anyhow!("重定向地址缺少主机"))?;
    if host == GITHUB_HOST {
        let mut segments = next.path()[1..].split('/');
        let valid_repo_download = segments.next() == Some(GITHUB_RELEASE_OWNER)
            && segments.next() == Some(GITHUB_RELEASE_REPO)
            && segments.next() == Some("releases")
            && segments.next() == Some("download")
            && segments.next().is_some()
            && segments.next().is_some();
        ensure!(valid_repo_download, "重定向地址不在允许的仓库发布路径内");
        return Ok(());
    }
    ensure!(
        ALLOWED_REDIRECT_CDN_HOSTS.contains(&host),
        "重定向目标域名未在白名单内"
    );
    Ok(())
}

fn is_valid_android_build(build: u32) -> bool {
    i32::try_from(build).is_ok_and(|value| value >= 1)
}

fn parse_android_build(raw: &str) -> Option<u32> {
    if raw.is_empty() || raw.starts_with('0') || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let build: u32 = raw.parse().ok()?;
    is_valid_android_build(build).then_some(build)
}

fn has_forbidden_path_encoding(path: &str) -> bool {
    let bytes = path.as_bytes();
    for idx in 0..bytes.len() {
        if bytes[idx] == b'%'
            && let Some([hi, lo]) = bytes
                .get(idx + 1..idx + 3)
                .and_then(|slice| <[u8; 2]>::try_from(slice).ok())
        {
            let pair = [hi.to_ascii_lowercase(), lo.to_ascii_lowercase()];
            if matches!(&pair, b"2e" | b"2f" | b"5c" | b"00") {
                return true;
            }
        }
    }
    false
}

fn validate_safe_path(path: &str) -> Result<()> {
    ensure!(
        path.len() > 1
            && path.starts_with('/')
            && !path.contains('\\')
            && !path
                .bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
            && !has_forbidden_path_encoding(path),
        "下载地址路径无效"
    );
    for segment in path[1..].split('/') {
        ensure!(
            !segment.is_empty() && segment != "." && segment != "..",
            "下载地址包含非法路径段"
        );
    }
    Ok(())
}

fn parse_initial_release_download_url(raw_url: &str) -> Result<(Url, &str, &str)> {
    ensure!(
        !raw_url.is_empty()
            && !raw_url.contains('\\')
            && !raw_url
                .bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace()),
        "安装包地址无效"
    );
    let (raw_scheme, after_scheme) = raw_url
        .split_once("://")
        .ok_or_else(|| anyhow!("安装包地址无效"))?;
    ensure!(
        raw_scheme.eq_ignore_ascii_case("https"),
        "安装包地址必须使用 HTTPS"
    );
    let auth_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let raw_authority = &after_scheme[..auth_end];
    let raw_tail = &after_scheme[auth_end..];
    ensure!(
        !raw_authority.is_empty()
            && !raw_authority.contains('@')
            && !raw_authority.contains(':'),
        "安装包地址不得包含用户信息或端口"
    );
    ensure!(
        !raw_tail.contains('?') && !raw_tail.contains('#'),
        "安装包地址不得包含查询参数或锚点"
    );
    validate_safe_path(raw_tail)?;

    let url = Url::parse(raw_url).map_err(|_| anyhow!("安装包地址无效"))?;
    ensure!(
        url.scheme() == "https"
            && url.host_str() == Some(GITHUB_HOST)
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "安装包地址无效"
    );
    ensure!(url.path() == raw_tail, "安装包地址路径无效");

    let mut segments = raw_tail[1..].split('/');
    let valid_prefix = segments.next() == Some(GITHUB_RELEASE_OWNER)
        && segments.next() == Some(GITHUB_RELEASE_REPO)
        && segments.next() == Some("releases")
        && segments.next() == Some("download");
    let tag_segment = segments.next();
    let asset_name = segments.next();
    ensure!(
        valid_prefix && segments.next().is_none(),
        "安装包地址与仓库发布路径不匹配"
    );
    let tag_segment = tag_segment.ok_or_else(|| anyhow!("安装包地址缺少发布标签"))?;
    let asset_name = asset_name.ok_or_else(|| anyhow!("安装包地址缺少产物文件名"))?;
    Ok((url, tag_segment, asset_name))
}

fn parse_android_url_tag_segment(tag_segment: &str) -> Result<(String, u32)> {
    let rest = tag_segment
        .strip_prefix("android-v")
        .ok_or_else(|| anyhow!("Android 安装包地址标签前缀无效"))?;
    let (version, build_raw) = rest
        .split_once("%2B")
        .or_else(|| rest.split_once("%2b"))
        .or_else(|| rest.split_once('+'))
        .ok_or_else(|| anyhow!("Android 安装包地址缺少构建号"))?;
    ensure!(
        parse_stable_version(version).is_some(),
        "Android 安装包地址版本号无效"
    );
    let build =
        parse_android_build(build_raw).ok_or_else(|| anyhow!("Android 安装包地址构建号无效"))?;
    Ok((version.to_owned(), build))
}

#[cfg(test)]
mod tests {
    use crate::{
        ANDROID_APK_NAME, ANDROID_UPDATE_MANIFEST_URL, GITHUB_RELEASE_OWNER, GITHUB_RELEASE_REPO,
        MAX_RELEASE_REDIRECTS, ReleasePlatform, WINDOWS_INSTALLER_NAME,
        WINDOWS_UPDATE_MANIFEST_URL, compare_versions, parse_stable_version, parse_version,
        validate_android_apk_url, validate_android_tag, validate_release_redirect_url,
        validate_windows_installer_url, validate_windows_tag,
    };
    use std::cmp::Ordering;
    use url::Url;

    const MAX_ANDROID_BUILD: u32 = i32::MAX.unsigned_abs();

    #[test]
    fn constants_and_platform_metadata_match_release_contract() {
        assert_eq!(GITHUB_RELEASE_OWNER, "Arturia552");
        assert_eq!(GITHUB_RELEASE_REPO, "avaloon");
        assert_eq!(
            WINDOWS_UPDATE_MANIFEST_URL,
            "https://github.com/Arturia552/avaloon/releases/download/windows-latest/update.json"
        );
        assert_eq!(
            ANDROID_UPDATE_MANIFEST_URL,
            "https://github.com/Arturia552/avaloon/releases/download/android-latest/update.json"
        );
        assert_eq!(WINDOWS_INSTALLER_NAME, "Avalonz-setup.exe");
        assert_eq!(ANDROID_APK_NAME, "Avalonz.apk");
        assert_eq!(MAX_RELEASE_REDIRECTS, 5);

        assert_eq!(ReleasePlatform::Windows.as_str(), "windows");
        assert_eq!(ReleasePlatform::Windows.to_string(), "windows");
        assert_eq!(
            ReleasePlatform::Windows.manifest_url(),
            WINDOWS_UPDATE_MANIFEST_URL
        );
        assert_eq!(
            ReleasePlatform::Windows.artifact_name(),
            WINDOWS_INSTALLER_NAME
        );

        assert_eq!(ReleasePlatform::Android.as_str(), "android");
        assert_eq!(ReleasePlatform::Android.to_string(), "android");
        assert_eq!(
            ReleasePlatform::Android.manifest_url(),
            ANDROID_UPDATE_MANIFEST_URL
        );
        assert_eq!(ReleasePlatform::Android.artifact_name(), ANDROID_APK_NAME);

        let win_json = serde_json::to_string(&ReleasePlatform::Windows).unwrap();
        let android_json = serde_json::to_string(&ReleasePlatform::Android).unwrap();
        assert_eq!(win_json, "\"windows\"");
        assert_eq!(android_json, "\"android\"");
        assert_eq!(
            serde_json::from_str::<ReleasePlatform>(&win_json).unwrap(),
            ReleasePlatform::Windows
        );
        assert_eq!(
            serde_json::from_str::<ReleasePlatform>(&android_json).unwrap(),
            ReleasePlatform::Android
        );

        assert!(validate_release_redirect_url(&Url::parse(WINDOWS_UPDATE_MANIFEST_URL).unwrap()).is_ok());
        assert!(validate_release_redirect_url(&Url::parse(ANDROID_UPDATE_MANIFEST_URL).unwrap()).is_ok());
    }

    #[test]
    fn parse_stable_version_accepts_strict_three_part_and_rejects_extras() {
        for valid in ["0.0.0", "0.2.41", "0.2.59", "10.20.30"] {
            let parsed = parse_stable_version(valid).expect("valid stable version");
            assert_eq!(parsed.to_string(), valid);
            assert!(!parsed.is_prerelease());
            assert_eq!(Some(parsed), parse_version(valid));
        }
        assert_eq!(compare_versions("0.2.40", "0.2.41"), Some(Ordering::Less));

        for invalid in [
            "",
            " 0.2.41",
            "0.2.41 ",
            "\t0.2.41\n",
            "0.2.41\u{00A0}",
            "0. 2.41",
            "0.2.41-alpha.1",
            "0.2.41-0",
            "0.2.41+61",
            "0.2.41-rc.1+61",
            "v0.2.41",
            "0.2",
            "0.2.41.1",
            "01.2.41",
            "0.02.41",
            "0.2.041",
            "0.2.",
            ".2.41",
        ] {
            assert!(
                parse_stable_version(invalid).is_none(),
                "expected rejection for version {invalid:?}"
            );
        }
    }

    #[test]
    fn validate_platform_tags_enforce_format_and_android_build_bounds() {
        assert!(validate_windows_tag("windows-v0.2.41", "0.2.41").is_ok());
        assert!(validate_windows_tag("windows-v0.0.0", "0.0.0").is_ok());
        for (tag, version) in [
            ("windows-v0.2.42", "0.2.41"),
            ("windows-latest", "0.2.41"),
            ("android-v0.2.41+1", "0.2.41"),
            ("Windows-v0.2.41", "0.2.41"),
            ("windows-v0.2.41+1", "0.2.41"),
            ("windows-v0.2.41-rc.1", "0.2.41-rc.1"),
            ("windows-v0.2.41 ", "0.2.41"),
            ("windows-v0.2.41", " 0.2.41"),
            ("v0.2.41", "0.2.41"),
        ] {
            assert!(
                validate_windows_tag(tag, version).is_err(),
                "expected windows tag rejection for ({tag:?}, {version:?})"
            );
        }

        assert!(validate_android_tag("android-v0.2.59+1", "0.2.59", 1).is_ok());
        assert!(validate_android_tag("android-v0.2.59+61", "0.2.59", 61).is_ok());
        assert!(
            validate_android_tag(
                &format!("android-v0.2.59+{MAX_ANDROID_BUILD}"),
                "0.2.59",
                MAX_ANDROID_BUILD,
            )
            .is_ok()
        );
        for (tag, version, build) in [
            ("android-v0.2.59+0", "0.2.59", 0),
            ("android-v0.2.59+2147483648", "0.2.59", MAX_ANDROID_BUILD + 1),
            ("android-v0.2.59+4294967295", "0.2.59", u32::MAX),
            ("android-v0.2.59+061", "0.2.59", 61),
            ("android-v0.2.59%2B61", "0.2.59", 61),
            ("android-v0.2.59", "0.2.59", 61),
            ("android-latest", "0.2.59", 61),
            ("windows-v0.2.59", "0.2.59", 61),
            ("android-v0.2.60+61", "0.2.59", 61),
            ("android-v0.2.59+62", "0.2.59", 61),
            ("android-v0.2.59-rc.1+61", "0.2.59-rc.1", 61),
            ("android-v0.2.59+61", "0.2.59 ", 61),
        ] {
            assert!(
                validate_android_tag(tag, version, build).is_err(),
                "expected android tag rejection for ({tag:?}, {version:?}, {build})"
            );
        }
    }

    #[test]
    fn validate_windows_installer_url_enforces_strict_origin_path_and_consistency() {
        let valid = "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe";
        let parsed = validate_windows_installer_url(valid, "0.2.41", "windows-v0.2.41").unwrap();
        assert_eq!(parsed.as_str(), valid);

        assert!(validate_windows_installer_url(valid, "0.2.42", "windows-v0.2.42").is_err());
        assert!(validate_windows_installer_url(valid, "0.2.41", "windows-v0.2.42").is_err());
        assert!(validate_windows_installer_url(valid, "0.2.41-rc.1", "windows-v0.2.41-rc.1").is_err());

        for bad in [
            "http://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://github.com:443/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://github.com:8443/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://user@github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://user:pass@github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://@github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://:@github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://github.com./Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://evil.example/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://release-assets.githubusercontent.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://github.com/arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://github.com/Arturia552/other/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe?download=1",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe?",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe#top",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe#",
            "https://github.com/Arturia552/avaloon/releases/download/foo/../windows-v0.2.41/Avalonz-setup.exe",
            "https://github.com/Arturia552/avaloon/releases/download/foo/%2e%2e/windows-v0.2.41/Avalonz-setup.exe",
            "https://github.com/Arturia552/avaloon/releases/download/./windows-v0.2.41/Avalonz-setup.exe",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41%2fAvalonz-setup.exe",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41%2FAvalonz-setup.exe",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup%2eexe",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup%2Eexe",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41%5cAvalonz-setup.exe",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41\\Avalonz-setup.exe",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/sub/Avalonz-setup.exe",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/windows-latest/Avalonz-setup.exe",
            " https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/\tAvalonz-setup.exe",
        ] {
            assert!(
                validate_windows_installer_url(bad, "0.2.41", "windows-v0.2.41").is_err(),
                "expected rejection for windows URL {bad:?}"
            );
        }
    }

    #[test]
    fn validate_android_apk_url_supports_encoded_plus_and_checks_consistency() {
        let encoded =
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk";
        let (url, version, build) = validate_android_apk_url(
            encoded,
            Some("0.2.59"),
            Some(61),
            Some("android-v0.2.59+61"),
        )
        .unwrap();
        assert_eq!(url.as_str(), encoded);
        assert_eq!(version, "0.2.59");
        assert_eq!(build, 61);

        let (url_none, version_none, build_none) =
            validate_android_apk_url(encoded, None, None, None).unwrap();
        assert_eq!(url_none.as_str(), encoded);
        assert_eq!(version_none, "0.2.59");
        assert_eq!(build_none, 61);

        for variant in [
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2b61/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59+61/Avalonz.apk",
        ] {
            let (_, ver, bld) = validate_android_apk_url(
                variant,
                Some("0.2.59"),
                Some(61),
                Some("android-v0.2.59+61"),
            )
            .unwrap();
            assert_eq!(ver, "0.2.59");
            assert_eq!(bld, 61);
        }

        let max_url = format!(
            "https://github.com/Arturia552/avaloon/releases/download/android-v1.0.0%2B{MAX_ANDROID_BUILD}/Avalonz.apk"
        );
        assert_eq!(
            validate_android_apk_url(&max_url, None, None, None)
                .unwrap()
                .2,
            MAX_ANDROID_BUILD
        );

        assert!(validate_android_apk_url(encoded, Some("0.2.60"), None, None).is_err());
        assert!(validate_android_apk_url(encoded, None, Some(62), None).is_err());
        assert!(validate_android_apk_url(encoded, None, Some(0), None).is_err());
        assert!(validate_android_apk_url(encoded, None, None, Some("android-v0.2.59+62")).is_err());
        assert!(validate_android_apk_url(encoded, None, None, Some("android-v0.2.59%2B61")).is_err());

        for bad in [
            "http://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk",
            "https://github.com:443/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk",
            "https://github.com:8443/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk",
            "https://user@github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk",
            "https://@github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk?sig=1",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk#frag",
            "https://github.com/Arturia552/avaloon/releases/download/x/../android-v0.2.59%2B61/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/./android-v0.2.59%2B61/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61%2fAvalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz%2eapk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61%5cAvalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B0/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B061/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B2147483648/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59-rc.1%2B61/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%252B61/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61+2/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59+61%2B2/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-latest/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.59/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz-setup.exe",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/sub/Avalonz.apk",
            "https://objects.githubusercontent.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk",
        ] {
            assert!(
                validate_android_apk_url(bad, None, None, None).is_err(),
                "expected rejection for android URL {bad:?}"
            );
        }
    }

    #[test]
    fn validate_release_redirect_url_enforces_allowlist_https_port_and_safe_path() {
        for allowed in [
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk",
            "https://release-assets.githubusercontent.com/github-production-release-asset/123456/asset-id?sp=r&sv=2018-11-09&rsct=application%2Foctet-stream&sig=abc%2Fdef%2B123%3D",
            "https://objects.githubusercontent.com/github-production-release-asset-2e65be/123456/asset-uuid?X-Amz-Signature=deadbeef",
            "https://github-releases.githubusercontent.com/123456/asset-uuid?X-Amz-Signature=deadbeef",
            "https://objects.githubusercontent.com:443/123456/asset-uuid?sig=ok",
        ] {
            let url = Url::parse(allowed).unwrap();
            assert!(
                validate_release_redirect_url(&url).is_ok(),
                "expected allowed redirect URL {allowed:?}"
            );
        }

        for rejected in [
            "http://objects.githubusercontent.com/123456/asset-uuid",
            "http://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://objects.githubusercontent.com:8443/123456/asset-uuid",
            "https://github.com:8443/Arturia552/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://release-assets.githubusercontent.com:80/123456/asset-uuid",
            "https://user@objects.githubusercontent.com/123456/asset-uuid",
            "https://user:pass@objects.githubusercontent.com/123456/asset-uuid",
            "https://:pass@objects.githubusercontent.com/123456/asset-uuid",
            "https://objects.githubusercontent.com/123456/asset-uuid#frag",
            "https://objects.githubusercontent.com/123456/asset-uuid#",
            "https://evil.example/123456/asset-uuid",
            "https://raw.githubusercontent.com/Arturia552/avaloon/main/nsh.json",
            "https://api.github.com/repos/Arturia552/avaloon/releases",
            "https://sub.objects.githubusercontent.com/123456/asset-uuid",
            "https://objects.githubusercontent.com.evil.example/123456/asset-uuid",
            "https://objects.githubusercontent.com./123456/asset-uuid",
            "https://github.com/other/avaloon/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://github.com/Arturia552/other/releases/download/windows-v0.2.41/Avalonz-setup.exe",
            "https://github.com/Arturia552/avaloon/releases/tag/windows-v0.2.41",
            "https://github.com/Arturia552/avaloon/releases/download/",
            "https://github.com/Arturia552/avaloon/releases/download",
            "https://github.com/Arturia552/avaloon/releases/download/only-tag",
            "https://objects.githubusercontent.com/",
            "https://objects.githubusercontent.com",
            "https://objects.githubusercontent.com/a/..%2fb",
            "https://objects.githubusercontent.com/a/%2e%2e%2fb",
            "https://objects.githubusercontent.com/a/foo%2Ebar",
            "https://objects.githubusercontent.com/a/b%2fc",
            "https://objects.githubusercontent.com/a/b%2Fc",
            "https://objects.githubusercontent.com/a/b%5cc",
            "https://objects.githubusercontent.com/a/b%5Cc",
            "https://objects.githubusercontent.com/a/%2e%2e%5cb",
            "https://objects.githubusercontent.com/a/b%00c",
            "https://objects.githubusercontent.com/a//b",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/%2e%2e/Avalonz-setup.exe",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.41/..%2fAvalonz-setup.exe",
        ] {
            let url = Url::parse(rejected).unwrap();
            assert!(
                validate_release_redirect_url(&url).is_err(),
                "expected rejected redirect URL {rejected:?}"
            );
        }

        let base = Url::parse(WINDOWS_UPDATE_MANIFEST_URL).unwrap();
        let escaped = base
            .join("../../../../../other/repo/releases/download/v1/evil.exe")
            .unwrap();
        assert!(validate_release_redirect_url(&escaped).is_err());
    }
}
