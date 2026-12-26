use std::cmp::Ordering;
use std::fmt;

/// A Semantic Version (major.minor.patch[-pre]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl Version {
    pub fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
            pre: None,
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        if s.chars().any(|c| c.is_control()) {
            return Err(format!("invalid semver `{}`: control characters are not allowed", s));
        }
        let trimmed = s.trim();
        let trimmed = trimmed.strip_prefix('v').unwrap_or(trimmed);
        // Validate and strip build metadata (+...)
        let core_and_pre = match trimmed.split_once('+') {
            Some((before_plus, build_meta)) => {
                validate_semver_suffix(build_meta, "build metadata", s)?;
                before_plus
            }
            None => trimmed,
        };
        let (core, pre) = match core_and_pre.split_once('-') {
            Some((c, p)) => {
                validate_semver_suffix(p, "prerelease", s)?;
                (c, Some(p.to_string()))
            }
            None => (core_and_pre, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        if parts.is_empty() || parts.len() > 3 {
            return Err(format!("invalid semver `{}`", s));
        }
        for part in &parts {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("invalid semver `{}`", s));
            }
        }
        let major = parts[0]
            .parse::<u64>()
            .map_err(|_| format!("invalid major version in `{}`", s))?;
        let minor = if parts.len() >= 2 {
            parts[1]
                .parse::<u64>()
                .map_err(|_| format!("invalid minor version in `{}`", s))?
        } else {
            0
        };
        let patch = if parts.len() == 3 {
            parts[2]
                .parse::<u64>()
                .map_err(|_| format!("invalid patch version in `{}`", s))?
        } else {
            0
        };
        Ok(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

fn validate_semver_suffix(suffix: &str, kind: &str, full: &str) -> Result<(), String> {
    if suffix.is_empty() {
        return Err(format!("empty {} segment in semver `{}`", kind, full));
    }
    if suffix.contains("..") || suffix.contains('/') || suffix.contains('\\') {
        return Err(format!(
            "invalid {} segment in semver `{}`: path traversal characters are not allowed",
            kind, full
        ));
    }
    for ident in suffix.split('.') {
        if ident.is_empty() {
            return Err(format!(
                "empty dot-separated identifier in {} segment of semver `{}`",
                kind, full
            ));
        }
        if !ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(format!(
                "invalid character in {} segment of semver `{}`: only ASCII alphanumerics, `.`, and `-` are allowed",
                kind, full
            ));
        }
    }
    Ok(())
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{}", pre)?;
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Comparator {
    Any,
    Exact(u64, Option<u64>, Option<u64>),
    Greater(Version),
    GreaterEq(Version),
    Less(Version),
    LessEq(Version),
    Caret(u64, Option<u64>, Option<u64>),
    Tilde(u64, Option<u64>, Option<u64>),
}

impl Comparator {
    fn matches(&self, v: &Version) -> bool {
        match self {
            Comparator::Any => true,
            Comparator::Exact(maj, min, pat) => {
                v.major == *maj
                    && min.map_or(true, |m| v.minor == m)
                    && pat.map_or(true, |p| v.patch == p)
            }
            Comparator::Greater(bound) => v > bound,
            Comparator::GreaterEq(bound) => v >= bound,
            Comparator::Less(bound) => v < bound,
            Comparator::LessEq(bound) => v <= bound,
            Comparator::Caret(maj, min, pat) => {
                let low = Version::new(*maj, min.unwrap_or(0), pat.unwrap_or(0));
                if v < &low {
                    return false;
                }
                if *maj > 0 {
                    v.major == *maj
                } else if let Some(m) = min {
                    if *m > 0 {
                        v.major == 0 && v.minor == *m
                    } else if let Some(p) = pat {
                        v.major == 0 && v.minor == 0 && v.patch == *p
                    } else {
                        v.major == 0 && v.minor == 0
                    }
                } else {
                    v.major == 0
                }
            }
            Comparator::Tilde(maj, min, pat) => {
                let low = Version::new(*maj, min.unwrap_or(0), pat.unwrap_or(0));
                if v < &low {
                    return false;
                }
                match min {
                    Some(m) => v.major == *maj && v.minor == *m,
                    None => v.major == *maj,
                }
            }
        }
    }
}

/// A SemVer version requirement (e.g. `^1.2`, `~1.2.3`, `>=1.0, <2.0`, `*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionReq {
    raw: String,
    comparators: Vec<Comparator>,
}

impl VersionReq {
    pub fn parse(s: &str) -> Result<Self, String> {
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed == "*" {
            return Ok(Self {
                raw: if trimmed.is_empty() {
                    "*".to_string()
                } else {
                    trimmed.to_string()
                },
                comparators: vec![Comparator::Any],
            });
        }
        let mut comparators = Vec::new();
        for part in trimmed.split(',') {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            comparators.push(parse_comparator(p)?);
        }
        if comparators.is_empty() {
            return Err(format!("empty version requirement `{}`", s));
        }
        Ok(Self {
            raw: trimmed.to_string(),
            comparators,
        })
    }

    pub fn matches(&self, version: &Version) -> bool {
        self.comparators.iter().all(|c| c.matches(version))
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }
}

impl fmt::Display for VersionReq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

fn parse_partial_triplet(s: &str) -> Result<(u64, Option<u64>, Option<u64>), String> {
    let clean = s.trim().strip_prefix('v').unwrap_or(s.trim());
    let parts: Vec<&str> = clean.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return Err(format!("invalid version constraint `{}`", s));
    }
    let maj = parts[0]
        .parse::<u64>()
        .map_err(|_| format!("invalid major version in `{}`", s))?;
    let min = if parts.len() >= 2 && parts[1] != "*" && parts[1] != "x" {
        Some(
            parts[1]
                .parse::<u64>()
                .map_err(|_| format!("invalid minor version in `{}`", s))?,
        )
    } else {
        None
    };
    let pat = if parts.len() == 3 && parts[2] != "*" && parts[2] != "x" {
        Some(
            parts[2]
                .parse::<u64>()
                .map_err(|_| format!("invalid patch version in `{}`", s))?,
        )
    } else {
        None
    };
    Ok((maj, min, pat))
}

fn parse_comparator(s: &str) -> Result<Comparator, String> {
    if s == "*" {
        return Ok(Comparator::Any);
    }
    if let Some(rest) = s.strip_prefix(">=") {
        return Ok(Comparator::GreaterEq(Version::parse(rest)?));
    }
    if let Some(rest) = s.strip_prefix("<=") {
        return Ok(Comparator::LessEq(Version::parse(rest)?));
    }
    if let Some(rest) = s.strip_prefix('>') {
        return Ok(Comparator::Greater(Version::parse(rest)?));
    }
    if let Some(rest) = s.strip_prefix('<') {
        return Ok(Comparator::Less(Version::parse(rest)?));
    }
    if let Some(rest) = s.strip_prefix('=') {
        let (maj, min, pat) = parse_partial_triplet(rest)?;
        return Ok(Comparator::Exact(maj, min, pat));
    }
    if let Some(rest) = s.strip_prefix('^') {
        let (maj, min, pat) = parse_partial_triplet(rest)?;
        return Ok(Comparator::Caret(maj, min, pat));
    }
    if let Some(rest) = s.strip_prefix('~') {
        let (maj, min, pat) = parse_partial_triplet(rest)?;
        return Ok(Comparator::Tilde(maj, min, pat));
    }
    if s.contains('*') || s.contains('x') {
        let (maj, min, pat) = parse_partial_triplet(s)?;
        return Ok(Comparator::Exact(maj, min, pat));
    }
    // Bare version string like "1.2.3" behaves as caret "^1.2.3" (Cargo convention)
    let (maj, min, pat) = parse_partial_triplet(s)?;
    Ok(Comparator::Caret(maj, min, pat))
}

/// Returns true if a string looks like a SemVer constraint rather than a filesystem path.
pub fn looks_like_version_req(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    if t == "*"
        || t.starts_with('^')
        || t.starts_with('~')
        || t.starts_with('=')
        || t.starts_with('>')
        || t.starts_with('<')
    {
        return VersionReq::parse(t).is_ok();
    }
    // Bare semver like "1.2" or "1.2.3" (no slashes, starts with digit)
    if !t.contains('/') && !t.contains('\\') && t.as_bytes()[0].is_ascii_digit() {
        return VersionReq::parse(t).is_ok();
    }
    false
}

/// Parses a package specifier like `http-client@^1.2` or `http-client` into `(name, Option<req>)`.
pub fn parse_pkg_spec(spec: &str) -> Result<(String, Option<String>), String> {
    if let Some((name, req)) = spec.split_once('@') {
        let name = name.trim();
        let req = req.trim();
        if name.is_empty() {
            return Err(format!("missing package name in specifier `{}`", spec));
        }
        if req.is_empty() {
            return Err(format!("missing version constraint after `@` in `{}`", spec));
        }
        VersionReq::parse(req)?;
        Ok((name.to_string(), Some(req.to_string())))
    } else {
        let name = spec.trim();
        if name.is_empty() {
            return Err("package name cannot be empty".to_string());
        }
        Ok((name.to_string(), None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_caret_and_ranges() {
        let req = VersionReq::parse("^1.2").unwrap();
        assert!(req.matches(&Version::parse("1.2.0").unwrap()));
        assert!(req.matches(&Version::parse("1.9.4").unwrap()));
        assert!(!req.matches(&Version::parse("1.1.9").unwrap()));
        assert!(!req.matches(&Version::parse("2.0.0").unwrap()));

        let range = VersionReq::parse(">=1.0.0, <2.0.0").unwrap();
        assert!(range.matches(&Version::parse("1.5.0").unwrap()));
        assert!(!range.matches(&Version::parse("2.0.0").unwrap()));

        let tilde = VersionReq::parse("~1.2.3").unwrap();
        assert!(tilde.matches(&Version::parse("1.2.9").unwrap()));
        assert!(!tilde.matches(&Version::parse("1.3.0").unwrap()));
    }

    #[test]
    fn pkg_spec_parsing() {
        let (name, req) = parse_pkg_spec("http-client@^1.2").unwrap();
        assert_eq!(name, "http-client");
        assert_eq!(req.as_deref(), Some("^1.2"));
    }

    #[test]
    fn semver_rejects_traversal_and_invalid_suffixes() {
        let valid = [
            "0.1.0",
            "v1.2.3",
            "1.0.0-alpha.1",
            "1.0.0-rc.1+build.42",
            "1.0.0-beta-2+sha-deadbeef",
        ];
        for v in valid {
            assert!(Version::parse(v).is_ok(), "expected valid semver `{}`", v);
        }

        let invalid = [
            "1.0.0-../../pwn",
            "1.0.0+../../pwn",
            "1.0.0-a/b",
            "1.0.0-a\\b",
            "1.0.0+a/b",
            "1.0.0+a\\b",
            "1.0.0-a..b",
            "1.0.0+a..b",
            "1.0.0-",
            "1.0.0+",
            "1.0.0-.alpha",
            "1.0.0-alpha.",
            "1.0.0+.build",
            "1.0.0+build.",
            "1.0.0-alpha+build+extra",
            "1.0.0-alpha\n",
            "1.0.0\r\n",
            "+1.0.0",
            "1.0.0-alpha beta",
        ];
        for v in invalid {
            assert!(
                Version::parse(v).is_err(),
                "expected semver `{}` to be rejected",
                v
            );
        }
    }
}
