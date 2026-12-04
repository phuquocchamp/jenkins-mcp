//! Job paths, build refs and their URL forms.

use std::fmt;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use reqwest::Url;

use crate::CoreError;

/// Same set as Go's `url.PathEscape`, so `%` becomes `%25` and a branch
/// job "feature%2Ffoo" is addressed as `feature%252Ffoo`.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'$')
    .remove(b'&')
    .remove(b'+')
    .remove(b':')
    .remove(b'=')
    .remove(b'@');

pub(crate) fn escape(seg: &str) -> String {
    utf8_percent_encode(seg, SEGMENT).to_string()
}

/// A build: a positive number or one of the permalinks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildRef {
    Number(u64),
    Last,
    LastFailed,
    LastSuccessful,
    LastCompleted,
}

impl BuildRef {
    /// Accepts "42", "#42" and the permalink names, case-insensitively
    /// ("last", "lastFailedBuild", ...).
    pub fn parse(s: &str) -> Result<Self, CoreError> {
        let s = s.trim().trim_start_matches('#');
        if let Ok(n) = s.parse::<i64>() {
            return match n {
                n if n > 0 => Ok(Self::Number(n as u64)),
                _ => Err(CoreError::usage(format!("invalid build number '{s}'"))),
            };
        }
        Ok(match s.to_ascii_lowercase().as_str() {
            "" | "last" | "lastbuild" => Self::Last,
            "lastfailed" | "lastfailedbuild" => Self::LastFailed,
            "lastsuccessful" | "lastsuccessfulbuild" => Self::LastSuccessful,
            "lastcompleted" | "lastcompletedbuild" => Self::LastCompleted,
            _ => {
                return Err(CoreError::usage(format!("invalid build ref '{s}'")).hint(
                    "use a build number or last, lastFailed, lastSuccessful, lastCompleted",
                ));
            }
        })
    }

    pub fn number(self) -> Option<u64> {
        match self {
            Self::Number(n) => Some(n),
            _ => None,
        }
    }

    /// URL path segment: "42", "lastBuild", "lastFailedBuild", ...
    pub fn segment(self) -> String {
        match self {
            Self::Number(n) => n.to_string(),
            Self::Last => "lastBuild".into(),
            Self::LastFailed => "lastFailedBuild".into(),
            Self::LastSuccessful => "lastSuccessfulBuild".into(),
            Self::LastCompleted => "lastCompletedBuild".into(),
        }
    }
}

impl fmt::Display for BuildRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(n) => write!(f, "{n}"),
            Self::Last => f.write_str("last"),
            Self::LastFailed => f.write_str("lastFailed"),
            Self::LastSuccessful => f.write_str("lastSuccessful"),
            Self::LastCompleted => f.write_str("lastCompleted"),
        }
    }
}

/// Trims slashes and space and rejects empty, "." and ".." segments. Names are
/// as Jenkins stores them (a branch "feature/foo" is the job "feature%2Ffoo").
pub fn normalize_job_path(s: &str) -> Result<String, CoreError> {
    let s = s.trim().trim_matches('/');
    if s.is_empty() {
        return Err(CoreError::usage("job path is empty"));
    }
    if s.split('/').any(|seg| matches!(seg, "" | "." | "..")) {
        return Err(CoreError::usage(format!("invalid job path '{s}'")));
    }
    Ok(s.to_owned())
}

/// "a/b" -> "/job/a/job/b/" (escaped, never to be unescaped); "" -> "/".
pub fn job_url_path(path: &str) -> String {
    if path.is_empty() {
        return "/".into();
    }
    let mut out = String::new();
    for seg in path.split('/') {
        out.push_str("/job/");
        out.push_str(&escape(seg));
    }
    out.push('/');
    out
}

/// Parses a job path, a "/job/a/job/b" path or a full Jenkins URL (any context
/// prefix). Returns the job path and the build ref right after the last job
/// segment, if any. URL segments are unescaped once.
pub fn parse_job_input(s: &str) -> Result<(String, Option<BuildRef>), CoreError> {
    let s = s.trim();
    let raw = if s.starts_with("http://") || s.starts_with("https://") {
        Url::parse(s)
            .map_err(|_| CoreError::usage(format!("invalid Jenkins URL '{s}'")))?
            .path()
            .to_owned()
    } else if s.trim_start_matches('/').starts_with("job/") {
        s.to_owned()
    } else {
        return Ok((normalize_job_path(s)?, None));
    };

    let segs: Vec<&str> = raw.trim_matches('/').split('/').collect();
    let (mut names, mut r) = (Vec::new(), None);
    let mut i = 0;
    while i < segs.len() {
        if segs[i] == "job" && i + 1 < segs.len() {
            let name = percent_decode_str(segs[i + 1])
                .decode_utf8()
                .map_err(|_| CoreError::usage(format!("invalid job segment '{}'", segs[i + 1])))?;
            names.push(name.into_owned());
            r = None;
            i += 2;
            continue;
        }
        if !names.is_empty() {
            if !segs[i].is_empty() {
                r = BuildRef::parse(segs[i]).ok();
            }
            if r.is_some() {
                break;
            }
        }
        i += 1;
    }
    if names.is_empty() {
        return Err(CoreError::usage(format!("no /job/ segment in '{s}'")));
    }
    Ok((normalize_job_path(&names.join("/"))?, r))
}

/// Host of a pasted URL, to refuse URLs of another controller.
pub(crate) fn url_host(s: &str) -> Option<String> {
    let s = s.trim();
    if !(s.starts_with("http://") || s.starts_with("https://")) {
        return None;
    }
    Url::parse(s).ok()?.host_str().map(str::to_ascii_lowercase)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs() {
        assert_eq!(BuildRef::parse("42").unwrap(), BuildRef::Number(42));
        assert_eq!(BuildRef::parse("#7").unwrap(), BuildRef::Number(7));
        assert_eq!(
            BuildRef::parse("lastFailedBuild").unwrap(),
            BuildRef::LastFailed
        );
        assert_eq!(BuildRef::parse("").unwrap(), BuildRef::Last);
        assert!(BuildRef::parse("0").is_err());
        assert!(BuildRef::parse("-3").is_err());
        assert!(BuildRef::parse("nope").is_err());
        assert_eq!(BuildRef::LastSuccessful.segment(), "lastSuccessfulBuild");
    }

    #[test]
    fn paths() {
        assert_eq!(normalize_job_path(" /a/b/ ").unwrap(), "a/b");
        for bad in ["", "/", "a//b", "a/../b", "."] {
            assert!(normalize_job_path(bad).is_err(), "{bad}");
        }
        assert_eq!(job_url_path(""), "/");
        assert_eq!(job_url_path("a/b"), "/job/a/job/b/");
        assert_eq!(
            job_url_path("proj/feature%2Ffoo"),
            "/job/proj/job/feature%252Ffoo/"
        );
        assert_eq!(job_url_path("my job"), "/job/my%20job/");
    }

    #[test]
    fn inputs() {
        assert_eq!(parse_job_input("a/b").unwrap(), ("a/b".into(), None));
        assert_eq!(
            parse_job_input("/job/a/job/b/").unwrap(),
            ("a/b".into(), None)
        );
        assert_eq!(
            parse_job_input("https://h/jenkins/job/a/job/feature%252Ffoo/42/console").unwrap(),
            ("a/feature%2Ffoo".into(), Some(BuildRef::Number(42)))
        );
        assert_eq!(
            parse_job_input("https://h/job/a/lastFailedBuild/").unwrap(),
            ("a".into(), Some(BuildRef::LastFailed))
        );
        assert_eq!(
            parse_job_input("https://h/job/a/job/b/").unwrap(),
            ("a/b".into(), None)
        );
        assert!(parse_job_input("https://h/view/all/").is_err());
        assert_eq!(
            url_host("https://CI.example.com/job/a").as_deref(),
            Some("ci.example.com")
        );
        assert_eq!(url_host("a/b"), None);
    }
}
