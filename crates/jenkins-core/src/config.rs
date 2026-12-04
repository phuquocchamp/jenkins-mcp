//! Configuration from environment variables, read once at start-up.

use std::{fmt, time::Duration};

use reqwest::Url;

use crate::{CoreError, guard::Tier};

pub const ENV_URL: &str = "JENKINS_URL";
pub const ENV_USER: &str = "JENKINS_USER";
pub const ENV_TOKEN: &str = "JENKINS_API_TOKEN";
pub const ENV_TIER: &str = "JENKINS_TIER";
pub const ENV_ALLOWED_JOBS: &str = "JENKINS_ALLOWED_JOBS";
pub const ENV_MAX_LOG_LINES: &str = "JENKINS_MAX_LOG_LINES";
pub const ENV_TIMEOUT: &str = "JENKINS_TIMEOUT_SECS";
pub const ENV_WATCH_MAX: &str = "JENKINS_WATCH_MAX_SECS";

const DEFAULT_TIMEOUT_SECS: u64 = 30;
const DEFAULT_MAX_LOG_LINES: usize = 2000;
const DEFAULT_WATCH_MAX_SECS: u64 = 1800;

/// A value that must never appear in logs or debug output.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    /// Base URL with a trailing slash, context path kept: `https://host/jenkins/`.
    pub base_url: Url,
    pub user: String,
    pub token: Secret,
    pub tier: Tier,
    /// Job globs; a leading `!` makes a deny glob.
    pub allow_jobs: Vec<String>,
    pub deny_jobs: Vec<String>,
    pub max_log_lines: usize,
    pub timeout: Duration,
    pub watch_max: Duration,
}

impl Config {
    pub fn from_env() -> Result<Self, CoreError> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Reads the configuration through `lookup` (used by tests).
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, CoreError> {
        let get = |k: &str| {
            lookup(k)
                .map(|v| v.trim().to_owned())
                // Claude Code passes `${VAR}` through literally when VAR is unset.
                .filter(|v| !v.is_empty() && !is_unexpanded(v))
        };
        let missing = |k: &str| CoreError::config(format!("{k} is not set or empty"));

        let base_url = parse_base_url(&get(ENV_URL).ok_or_else(|| missing(ENV_URL))?)?;
        let user = get(ENV_USER).ok_or_else(|| missing(ENV_USER))?;
        let token = Secret::new(get(ENV_TOKEN).ok_or_else(|| missing(ENV_TOKEN))?);
        let tier = match get(ENV_TIER) {
            None => Tier::Read,
            Some(v) => v.parse().map_err(|_| {
                CoreError::config(format!(
                    "{ENV_TIER} must be read, write or danger, got '{v}'"
                ))
            })?,
        };
        let (mut allow_jobs, mut deny_jobs) = (Vec::new(), Vec::new());
        for g in get(ENV_ALLOWED_JOBS).unwrap_or_default().split(',') {
            let g = g.trim().trim_matches('/');
            match g.strip_prefix('!') {
                _ if g.is_empty() => {}
                Some(d) => deny_jobs.push(d.trim().trim_matches('/').to_owned()),
                None => allow_jobs.push(g.to_owned()),
            }
        }
        Ok(Self {
            base_url,
            user,
            token,
            tier,
            allow_jobs,
            deny_jobs,
            max_log_lines: parse_num(
                get(ENV_MAX_LOG_LINES),
                ENV_MAX_LOG_LINES,
                DEFAULT_MAX_LOG_LINES,
            )?,
            timeout: Duration::from_secs(parse_num(
                get(ENV_TIMEOUT),
                ENV_TIMEOUT,
                DEFAULT_TIMEOUT_SECS,
            )?),
            watch_max: Duration::from_secs(parse_num(
                get(ENV_WATCH_MAX),
                ENV_WATCH_MAX,
                DEFAULT_WATCH_MAX_SECS,
            )?),
        })
    }
}

fn is_unexpanded(v: &str) -> bool {
    v.starts_with("${") && v.ends_with('}')
}

fn parse_num<T: std::str::FromStr + PartialOrd + From<u8>>(
    raw: Option<String>,
    key: &str,
    default: T,
) -> Result<T, CoreError> {
    match raw {
        None => Ok(default),
        Some(v) => match v.parse::<T>() {
            Ok(n) if n > T::from(0) => Ok(n),
            _ => Err(CoreError::config(format!(
                "{key} must be a positive integer, got '{v}'"
            ))),
        },
    }
}

/// `https` only; plain `http` is allowed for localhost (tests, local controllers).
fn parse_base_url(raw: &str) -> Result<Url, CoreError> {
    let mut url = Url::parse(raw)
        .map_err(|e| CoreError::config(format!("{ENV_URL} is not a valid URL: {e}")))?;
    let local = matches!(
        url.host_str(),
        Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
    );
    match url.scheme() {
        "https" => {}
        "http" if local => {}
        s => {
            return Err(CoreError::config(format!(
                "{ENV_URL} must use https (got {s})"
            )));
        }
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(CoreError::config(format!(
            "{ENV_URL} must not contain a query or fragment"
        )));
    }
    let path = url.path().trim_end_matches('/').to_owned();
    url.set_path(&format!("{path}/"));
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn cfg(pairs: &[(&str, &str)]) -> Result<Config, CoreError> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_lookup(|k| m.get(k).cloned())
    }

    const OK: [(&str, &str); 3] = [
        (ENV_URL, "https://ci.example.com/jenkins"),
        (ENV_USER, "jane"),
        (ENV_TOKEN, "secret-token"),
    ];

    #[test]
    fn defaults_and_normalisation() {
        let c = cfg(&OK).unwrap();
        assert_eq!(c.base_url.as_str(), "https://ci.example.com/jenkins/");
        assert_eq!(c.tier, Tier::Read);
        assert!(c.allow_jobs.is_empty() && c.deny_jobs.is_empty());
        assert_eq!(c.max_log_lines, 2000);
        assert_eq!(c.watch_max, Duration::from_secs(1800));
    }

    #[test]
    fn token_is_redacted() {
        let dbg = format!("{:?}", cfg(&OK).unwrap());
        assert!(
            !dbg.contains("secret-token") && dbg.contains("***"),
            "{dbg}"
        );
    }

    #[test]
    fn missing_and_unexpanded_values() {
        let e = cfg(&OK[..2]).unwrap_err().to_string();
        assert!(e.contains(ENV_TOKEN), "{e}");
        let mut p = OK.to_vec();
        p[2] = (ENV_TOKEN, "${JENKINS_API_TOKEN}");
        assert!(cfg(&p).unwrap_err().to_string().contains(ENV_TOKEN));
        p[2] = (ENV_TOKEN, "t");
        p.push((ENV_ALLOWED_JOBS, "${JENKINS_ALLOWED_JOBS}"));
        assert!(cfg(&p).unwrap().allow_jobs.is_empty());
    }

    #[test]
    fn tier_and_job_globs() {
        let mut p = OK.to_vec();
        p.push((ENV_TIER, "Write"));
        p.push((ENV_ALLOWED_JOBS, " team-a/** , !team-a/prod/** ,, shared/*"));
        let c = cfg(&p).unwrap();
        assert_eq!(c.tier, Tier::Write);
        assert_eq!(c.allow_jobs, ["team-a/**", "shared/*"]);
        assert_eq!(c.deny_jobs, ["team-a/prod/**"]);
        p[3] = (ENV_TIER, "admin");
        assert!(cfg(&p).is_err());
    }

    #[test]
    fn http_only_for_localhost() {
        let mut p = OK.to_vec();
        p[0] = (ENV_URL, "http://ci.example.com");
        assert!(cfg(&p).is_err());
        p[0] = (ENV_URL, "http://localhost:8080");
        assert_eq!(cfg(&p).unwrap().base_url.as_str(), "http://localhost:8080/");
    }
}
