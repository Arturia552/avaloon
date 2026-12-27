//! Unified SemVer 2.0.0 parsing and precedence comparison for desktop and mobile updaters.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

/// Error returned when parsing an invalid SemVer string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseVersionError;

impl fmt::Display for ParseVersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid semver version")
    }
}

impl std::error::Error for ParseVersionError {}

/// Parsed SemVer 2.0.0 core (`major.minor.patch`) and optional prerelease identifiers.
///
/// Build metadata (`+...`) is validated during parsing and ignored for equality and ordering.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SemVer {
    major: String,
    minor: String,
    patch: String,
    prerelease: Vec<String>,
}

impl SemVer {
    /// Parses a SemVer 2.0.0 string (`major.minor.patch[-prerelease][+build]`), trimming outer whitespace.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let (before_build, build) = match trimmed.split_once('+') {
            Some((head, tail)) => (head, Some(tail)),
            None => (trimmed, None),
        };
        if let Some(build) = build
            && (build.is_empty() || !build.split('.').all(is_valid_ident))
        {
            return None;
        }

        let (core, pre_raw) = match before_build.split_once('-') {
            Some((head, tail)) => (head, Some(tail)),
            None => (before_build, None),
        };

        let mut parts = core.split('.');
        let major = parts.next()?;
        let minor = parts.next()?;
        let patch = parts.next()?;
        if parts.next().is_some()
            || !is_canonical_digits(major)
            || !is_canonical_digits(minor)
            || !is_canonical_digits(patch)
        {
            return None;
        }

        let prerelease = match pre_raw {
            None => Vec::new(),
            Some(raw_pre) => {
                if raw_pre.is_empty() {
                    return None;
                }
                let mut idents = Vec::new();
                for part in raw_pre.split('.') {
                    if !is_valid_ident(part) {
                        return None;
                    }
                    if is_all_digits(part) && !is_canonical_digits(part) {
                        return None;
                    }
                    idents.push(part.to_owned());
                }
                idents
            }
        };

        Some(Self {
            major: major.to_owned(),
            minor: minor.to_owned(),
            patch: patch.to_owned(),
            prerelease,
        })
    }

    /// Returns the canonical major version segment.
    #[must_use]
    pub fn major(&self) -> &str {
        &self.major
    }

    /// Returns the canonical minor version segment.
    #[must_use]
    pub fn minor(&self) -> &str {
        &self.minor
    }

    /// Returns the canonical patch version segment.
    #[must_use]
    pub fn patch(&self) -> &str {
        &self.patch
    }

    /// Returns the prerelease identifiers, empty for stable releases.
    #[must_use]
    pub fn prerelease(&self) -> &[String] {
        &self.prerelease
    }

    /// Returns whether this version carries prerelease identifiers.
    #[must_use]
    pub fn is_prerelease(&self) -> bool {
        !self.prerelease.is_empty()
    }
}

impl FromStr for SemVer {
    type Err = ParseVersionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or(ParseVersionError)
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.prerelease.is_empty() {
            f.write_str("-")?;
            for (idx, part) in self.prerelease.iter().enumerate() {
                if idx > 0 {
                    f.write_str(".")?;
                }
                f.write_str(part)?;
            }
        }
        Ok(())
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        cmp_decimal_str(&self.major, &other.major)
            .then_with(|| cmp_decimal_str(&self.minor, &other.minor))
            .then_with(|| cmp_decimal_str(&self.patch, &other.patch))
            .then_with(|| cmp_prerelease(&self.prerelease, &other.prerelease))
    }
}

/// Parses a SemVer 2.0.0 string into [`SemVer`].
#[must_use]
pub fn parse_version(raw: &str) -> Option<SemVer> {
    SemVer::parse(raw)
}

/// Compares two SemVer strings by precedence, ignoring valid build metadata (`+...`).
///
/// Returns `None` if either string is not a valid SemVer 2.0.0 version.
#[must_use]
pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    Some(parse_version(a)?.cmp(&parse_version(b)?))
}

/// Compares two SemVer strings and returns `-1`, `0`, or `1` (`None` when either is invalid).
#[must_use]
pub fn compare_versions_signum(a: &str, b: &str) -> Option<i32> {
    compare_versions(a, b).map(|ord| match ord {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    })
}

fn is_all_digits(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
}

fn is_canonical_digits(part: &str) -> bool {
    is_all_digits(part) && (part.len() == 1 || !part.starts_with('0'))
}

fn is_valid_ident(part: &str) -> bool {
    !part.is_empty()
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn cmp_decimal_str(a: &str, b: &str) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn cmp_prerelease_ident(a: &str, b: &str) -> Ordering {
    match (is_all_digits(a), is_all_digits(b)) {
        (true, true) => cmp_decimal_str(a, b),
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.cmp(b),
    }
}

fn cmp_prerelease(a: &[String], b: &[String]) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => {
            for (lhs, rhs) in a.iter().zip(b.iter()) {
                let ord = cmp_prerelease_ident(lhs, rhs);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            a.len().cmp(&b.len())
        }
    }
}
