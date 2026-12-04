//! Tier and job allow/deny checks, applied before any request leaves the process.

use std::{fmt, str::FromStr};

use crate::{CoreError, config::Config};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Read = 1,
    Write = 2,
    Danger = 3,
}

impl FromStr for Tier {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, ()> {
        match s.to_ascii_lowercase().as_str() {
            "read" => Ok(Self::Read),
            "write" => Ok(Self::Write),
            "danger" => Ok(Self::Danger),
            _ => Err(()),
        }
    }
}

impl fmt::Display for Tier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Danger => "danger",
        })
    }
}

#[derive(Debug, Clone)]
pub struct Guard {
    tier: Tier,
    allow: Vec<String>,
    deny: Vec<String>,
}

impl Guard {
    pub fn new(cfg: &Config) -> Self {
        Self {
            tier: cfg.tier,
            allow: cfg.allow_jobs.iter().map(|g| fold(g)).collect(),
            deny: cfg.deny_jobs.iter().map(|g| fold(g)).collect(),
        }
    }

    pub fn tier(&self) -> Tier {
        self.tier
    }

    pub fn check_tier(&self, need: Tier) -> Result<(), CoreError> {
        if need > self.tier {
            return Err(CoreError::denied(format!(
                "operation requires tier {need}, the server runs with tier {}",
                self.tier
            ))
            .hint("a human must raise JENKINS_TIER in the MCP server config"));
        }
        Ok(())
    }

    pub fn check_job(&self, path: &str) -> Result<(), CoreError> {
        if self.allowed(path) {
            Ok(())
        } else {
            Err(denied_job(path))
        }
    }

    /// Deny wins; an empty allow list allows everything. Case-insensitive,
    /// because Jenkins resolves item names case-insensitively.
    pub fn allowed(&self, path: &str) -> bool {
        let t = fold(path);
        if self.deny.iter().any(|g| glob(g, &t)) {
            return false;
        }
        self.allow.is_empty() || self.allow.iter().any(|g| glob(g, &t))
    }

    /// `allowed`, or a folder on the way to an allowed job ("team-a" for
    /// "team-a/app/**"). Only for listing containers, never for actions.
    pub fn allowed_or_ancestor(&self, path: &str) -> bool {
        let t = fold(path);
        if self.deny.iter().any(|g| glob(g, &t)) {
            return false;
        }
        self.allowed(path) || self.allow.iter().any(|g| is_ancestor(g, &t))
    }
}

pub(crate) fn denied_job(path: &str) -> CoreError {
    CoreError::denied(format!("job '{path}' is not allowed"))
        .hint("JENKINS_ALLOWED_JOBS excludes it; ask the user to change the server config")
}

/// Java's case-insensitive order (upper then lower), as Jenkins uses for item names.
fn fold(s: &str) -> String {
    s.to_uppercase().to_lowercase()
}

/// Path glob: `*` and `?` within one segment, `**` for any number of segments.
fn glob(pattern: &str, path: &str) -> bool {
    let p: Vec<&str> = pattern.split('/').collect();
    let t: Vec<&str> = if path.is_empty() {
        vec![]
    } else {
        path.split('/').collect()
    };
    segs(&p, &t)
}

fn segs(p: &[&str], t: &[&str]) -> bool {
    match p.first() {
        None => t.is_empty(),
        Some(&"**") => (0..=t.len()).any(|i| segs(&p[1..], &t[i..])),
        Some(seg) => !t.is_empty() && wildcard(seg, t[0]) && segs(&p[1..], &t[1..]),
    }
}

fn wildcard(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

fn is_ancestor(pattern: &str, target: &str) -> bool {
    if target.is_empty() {
        return true;
    }
    let gs: Vec<&str> = pattern.split('/').collect();
    let ts: Vec<&str> = target.split('/').collect();
    for (i, seg) in ts.iter().enumerate() {
        match gs.get(i) {
            None => return false,
            Some(&"**") => return true,
            Some(g) if !wildcard(g, seg) => return false,
            _ => {}
        }
    }
    gs.len() > ts.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard(allow: &[&str], deny: &[&str]) -> Guard {
        Guard {
            tier: Tier::Write,
            allow: allow.iter().map(|g| fold(g)).collect(),
            deny: deny.iter().map(|g| fold(g)).collect(),
        }
    }

    #[test]
    fn globs() {
        assert!(glob("team-a/**", "team-a/app/main"));
        assert!(glob("team-a/**", "team-a"));
        assert!(glob("*/app", "x/app"));
        assert!(!glob("*/app", "x/y/app"));
        assert!(glob("lib?", "lib1"));
    }

    #[test]
    fn allow_deny_and_case() {
        let g = guard(&["team-a/**"], &["team-a/prod/**"]);
        assert!(g.allowed("Team-A/App"));
        assert!(!g.allowed("team-a/prod/deploy"));
        assert!(!g.allowed("team-b/app"));
        assert!(guard(&[], &[]).allowed("anything/at/all"));
    }

    #[test]
    fn ancestors_for_listing() {
        let g = guard(&["team-a/app/**"], &[]);
        assert!(!g.allowed("team-a"));
        assert!(g.allowed_or_ancestor("team-a"));
        assert!(g.allowed_or_ancestor(""));
        assert!(!g.allowed_or_ancestor("team-b"));
    }

    #[test]
    fn tiers() {
        let g = guard(&[], &[]);
        assert!(g.check_tier(Tier::Write).is_ok());
        assert!(g.check_tier(Tier::Danger).is_err());
    }
}
