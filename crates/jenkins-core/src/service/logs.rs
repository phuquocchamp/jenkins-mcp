//! Log tails and search. Logs are streamed line by line through bounded
//! buffers; the console tail is read from a byte offset near the end.

use std::{collections::VecDeque, sync::LazyLock};

use futures_util::future::join_all;
use regex::Regex;

use super::{
    OUTPUT_CAP,
    stages::{SOURCE_PGV, StageView, descendants, first_failed, select_stage},
};
use crate::{
    Core, CoreError, Tier,
    jobpath::BuildRef,
    model::*,
    text::{Cleaner, Tail, cut_line, each_line},
};

const MAX_MATCH_CHARS: usize = 2000;
const NODE_FETCH_CONCURRENCY: usize = 4;
pub(crate) const MAX_HIGHLIGHTS: usize = 10;
const MAX_SEARCH_CONTEXT: usize = 50;
const DEFAULT_MAX_MATCHES: usize = 50;
const MAX_TAIL_WINDOW: u64 = 32 << 20;

static HIGHLIGHT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(\berror\b|\bfail(ed|ure)?\b|\bfatal\b|exception|exit code [1-9]|\bdenied\b|\brefused\b|\btimed out\b|\bnot (running|found)\b)").unwrap()
});

/// End of the concatenated logs of some flow nodes.
pub(crate) struct NodeTail {
    pub lines: Vec<String>,
    /// Lines in the nodes read.
    pub total: usize,
    /// Every node was read, so `total` is the whole length.
    pub full: bool,
    pub highlights: Vec<LogMatch>,
}

struct OneTail {
    lines: Vec<String>,
    total: usize,
    highlights: Vec<LogMatch>,
}

impl Core {
    pub async fn build_log(&self, input: &BuildLogIn) -> Result<BuildLogOut, CoreError> {
        let (path, r) =
            self.prepare(Tier::Read, &input.job, input.r#ref.as_ref(), BuildRef::Last)?;
        let n = self.client.resolve(&path, r).await?;
        let (want, capped) = self.lines_cap(input.lines);
        let clean = Cleaner { raw: input.raw };
        let mut out = BuildLogOut {
            job: path.clone(),
            number: n,
            stage: String::new(),
            text: String::new(),
            lines: 0,
            total_lines: None,
            step: String::new(),
            step_id: String::new(),
            source: String::new(),
            stripped: clean.stripped(),
            truncated: false,
            hint: None,
        };
        let stage = input.stage.as_deref().map(str::trim).unwrap_or("");
        let step = input.step.as_deref().map(str::trim).unwrap_or("");
        let (mut lines, total, full) = if !stage.is_empty() || !step.is_empty() {
            let (st, ids) = self.log_target(&path, n, stage, step).await?;
            let nt = self.tail_nodes(&path, n, &ids, want, clean, false).await?;
            out.stage = st.name.clone();
            out.source = "steps".into();
            if !step.is_empty() {
                out.source = "step".into();
                out.step_id = ids[0].clone();
                if let Some(fs) = st.failed_step.as_ref().filter(|fs| fs.id == ids[0]) {
                    out.step = fs.name.clone();
                }
            }
            (nt.lines, nt.total, nt.full)
        } else {
            let (t, source, full) = self.tail_console(&path, n, want, clean).await?;
            out.source = source.into();
            (t.lines(), t.total, full)
        };
        if full {
            out.total_lines = Some(total);
        }
        out.truncated = capped || !full || total > lines.len();
        // Keep the end within the output cap.
        let mut size: usize = lines.iter().map(|l| l.len() + 1).sum();
        if size > OUTPUT_CAP {
            let mut drop = 0;
            while size > OUTPUT_CAP && drop < lines.len() {
                size -= lines[drop].len() + 1;
                drop += 1;
            }
            lines.drain(..drop);
            out.truncated = true;
            out.hint = Some(
                "output capped at 64 KiB: narrow it with stage=, step=failed or log_search".into(),
            );
        }
        out.lines = lines.len();
        out.text = lines.join("\n");
        // Steps like `error` write no log of their own; the message is in the console.
        if out.lines == 0 && (!stage.is_empty() || !step.is_empty()) && out.hint.is_none() {
            out.hint = Some(format!(
                "this {} wrote no log; its error message is in build_get include_stages=true, \
                 or read the console with build_log job={path} ref={n} (no stage)",
                if step.is_empty() { "stage" } else { "step" },
            ));
        }
        Ok(out)
    }

    /// The stage (by name or id; with only `step`, the first failed stage)
    /// and the flow node ids to read, in order.
    async fn log_target(
        &self,
        path: &str,
        n: u64,
        sel: &str,
        step: &str,
    ) -> Result<(Stage, Vec<String>), CoreError> {
        let v = self.load_stages(path, n, false).await?;
        let mut st = if !sel.is_empty() {
            select_stage(&v.out.stages, sel, n)?.clone()
        } else {
            v.out
                .stages
                .iter()
                .find(|s| s.id == v.out.first_failed)
                .cloned()
                .ok_or_else(|| {
                    CoreError::not_found(format!("build {n} has no failed stage"))
                        .hint("pass stage to read a stage's log, or omit step to read the console")
                })?
        };
        if step.is_empty() {
            let ids = self.stage_node_ids(path, n, &v, &st).await?;
            return Ok((st, ids));
        }
        if !step.eq_ignore_ascii_case("failed") {
            return Ok((st, vec![step.to_owned()]));
        }
        if st.failed_step.is_none() {
            // A parent or parallel block: use the first failing nested stage.
            let inside = descendants(&v.out.stages, &st.id);
            let nested: Vec<Stage> = v
                .out
                .stages
                .iter()
                .filter(|s| inside.contains(&s.id))
                .cloned()
                .collect();
            let id = first_failed(&nested);
            if let Some(x) = v.out.stages.iter().find(|s| s.id == id) {
                st = x.clone();
            }
        }
        let Some(fs) = st.failed_step.clone() else {
            return Err(CoreError::not_found(format!("no failed step found in stage '{}' of build {n}", st.name))
                .hint("read the whole stage (omit step), or check build_get include_stages for first_failed"));
        };
        Ok((st, vec![fs.id]))
    }

    /// Flow nodes whose logs make up stage `st`.
    pub(crate) async fn stage_node_ids(
        &self,
        path: &str,
        n: u64,
        v: &StageView,
        st: &Stage,
    ) -> Result<Vec<String>, CoreError> {
        if let (SOURCE_PGV, Some(steps)) = (v.out.source.as_str(), &v.steps) {
            let inside = descendants(&v.out.stages, &st.id);
            return Ok(steps
                .iter()
                .filter(|s| inside.contains(&s.stage_id))
                .map(|s| s.id.clone())
                .collect());
        }
        let ids: Vec<String> = self
            .client
            .stage_nodes(path, n, &st.id)
            .await?
            .into_iter()
            .map(|nd| nd.id)
            .collect();
        Ok(if ids.is_empty() {
            vec![st.id.clone()]
        } else {
            ids
        })
    }

    /// Last `want` lines of the logs of `ids`, in order. Reads from the last
    /// node backwards, a few at a time, and stops once it has enough lines.
    pub(crate) async fn tail_nodes(
        &self,
        path: &str,
        n: u64,
        ids: &[String],
        want: usize,
        clean: Cleaner,
        highlights: bool,
    ) -> Result<NodeTail, CoreError> {
        let mut parts: Vec<Option<OneTail>> = (0..ids.len()).map(|_| None).collect();
        let (mut start, mut have) = (ids.len(), 0);
        while start > 0 && have < want {
            let lo = start.saturating_sub(NODE_FETCH_CONCURRENCY);
            let got = join_all(
                (lo..start).map(|i| self.read_node(path, n, &ids[i], want, clean, highlights)),
            )
            .await;
            for (k, r) in got.into_iter().enumerate() {
                let r = r?;
                have += r.total;
                parts[lo + k] = Some(r);
            }
            start = lo;
        }
        let mut lines = Vec::new();
        let mut hls = Vec::new();
        for p in parts.into_iter().flatten() {
            lines.extend(p.lines);
            hls.extend(p.highlights);
        }
        let skip = lines.len().saturating_sub(want);
        lines.drain(..skip);
        let skip = hls.len().saturating_sub(MAX_HIGHLIGHTS);
        hls.drain(..skip);
        Ok(NodeTail {
            lines,
            total: have,
            full: start == 0,
            highlights: hls,
        })
    }

    async fn read_node(
        &self,
        path: &str,
        n: u64,
        id: &str,
        want: usize,
        clean: Cleaner,
        hl: bool,
    ) -> Result<OneTail, CoreError> {
        let resp = self.client.node_log(path, n, id).await?;
        let mut t = Tail::new(want);
        let mut hls: VecDeque<LogMatch> = VecDeque::new();
        each_line(resp, |l| {
            let l = clean.line(&l);
            if hl && HIGHLIGHT.is_match(&l) {
                if hls.len() == MAX_HIGHLIGHTS {
                    hls.pop_front();
                }
                hls.push_back(LogMatch {
                    line: t.total + 1,
                    text: cut_line(&l, MAX_MATCH_CHARS),
                    before: vec![],
                    after: vec![],
                });
            }
            t.add(l);
            true
        })
        .await?;
        Ok(OneTail {
            total: t.total,
            lines: t.into_lines(),
            highlights: hls.into(),
        })
    }

    /// Last `want` console lines. With a known size it reads from an offset
    /// near the end (dropping the first, partial line) and widens the window
    /// until it has enough lines; otherwise it streams consoleText.
    /// Returns (tail, source, whole log read).
    pub(crate) async fn tail_console(
        &self,
        path: &str,
        n: u64,
        want: usize,
        clean: Cleaner,
    ) -> Result<(Tail, &'static str, bool), CoreError> {
        if let Ok(size) = self.client.console_size(path, n).await
            && size > 0
        {
            let mut window = (64u64 << 10).max(want as u64 * 512);
            while window <= MAX_TAIL_WINDOW {
                let start = size.saturating_sub(window);
                let Ok(resp) = self.client.console_from(path, n, start).await else {
                    break;
                };
                let mut t = Tail::new(want);
                let mut skip = start > 0;
                each_line(resp, |l| {
                    if std::mem::take(&mut skip) {
                        return true;
                    }
                    t.add(clean.line(&l));
                    true
                })
                .await?;
                if start == 0 || t.total >= want {
                    return Ok((t, "progressiveText", start == 0));
                }
                window *= 4;
            }
        }
        let resp = self.client.console(path, n).await?;
        let mut t = Tail::new(want);
        each_line(resp, |l| {
            t.add(clean.line(&l));
            true
        })
        .await?;
        Ok((t, "consoleText", true))
    }

    /// Scans the console line by line and stops once max_matches (and their
    /// trailing context) are collected or the output line cap is reached.
    pub async fn log_search(&self, input: &LogSearchIn) -> Result<LogSearchOut, CoreError> {
        let (path, r) =
            self.prepare(Tier::Read, &input.job, input.r#ref.as_ref(), BuildRef::Last)?;
        if input.pattern.is_empty() {
            return Err(CoreError::usage("pattern is required"));
        }
        let re = Regex::new(&input.pattern).map_err(|e| {
            CoreError::usage(format!("invalid pattern: {e}"))
                .hint("use RE2-style syntax, e.g. (?i)error|exception")
        })?;
        let ctx_n = input.context.unwrap_or(0).min(MAX_SEARCH_CONTEXT);
        let max_matches = input
            .max_matches
            .filter(|&m| m > 0)
            .unwrap_or(DEFAULT_MAX_MATCHES);
        let n = self.client.resolve(&path, r).await?;
        let resp = self.client.console(&path, n).await?;
        let clean = Cleaner { raw: input.raw };
        let mut sc = Search::new(re, ctx_n, max_matches, self.cfg.max_log_lines);
        each_line(resp, |l| sc.line(clean.line(&l))).await?;
        let mut out = LogSearchOut {
            job: path,
            number: n,
            pattern: input.pattern.clone(),
            truncated: sc.stopped || sc.capped,
            scanned_lines: sc.line_no,
            matches: sc.matches,
        };
        if matches_size(&out.matches) > OUTPUT_CAP {
            for m in &mut out.matches {
                m.before.clear();
                m.after.clear();
                m.text = cut_line(&m.text, 200);
            }
            out.truncated = true;
        }
        Ok(out)
    }
}

/// Scan state of log_search.
struct Search {
    re: Regex,
    ctx_n: usize,
    max_matches: usize,
    /// Max output lines (matches + context).
    budget: usize,
    line_no: usize,
    /// Last line already in the output (match or trailing context).
    last_shown: usize,
    emitted: usize,
    /// (line number, text) of the previous ctx_n lines.
    before: VecDeque<(usize, String)>,
    matches: Vec<LogMatch>,
    /// Indexes of matches still collecting trailing context.
    pending: Vec<usize>,
    stopped: bool,
    capped: bool,
}

impl Search {
    fn new(re: Regex, ctx_n: usize, max_matches: usize, budget: usize) -> Self {
        Self {
            re,
            ctx_n,
            max_matches,
            budget,
            line_no: 0,
            last_shown: 0,
            emitted: 0,
            before: VecDeque::new(),
            matches: vec![],
            pending: vec![],
            stopped: false,
            capped: false,
        }
    }

    fn done(&self) -> bool {
        self.matches.len() >= self.max_matches || self.capped
    }

    fn line(&mut self, l: String) -> bool {
        if self.done() && self.pending.is_empty() {
            self.stopped = true;
            return false;
        }
        self.line_no += 1;
        let text = cut_line(&l, MAX_MATCH_CHARS);

        let pending = std::mem::take(&mut self.pending);
        for i in pending {
            if self.emitted >= self.budget {
                self.capped = true;
                continue;
            }
            let m = &mut self.matches[i];
            m.after.push(text.clone());
            self.emitted += 1;
            self.last_shown = self.line_no;
            if m.after.len() < self.ctx_n {
                self.pending.push(i);
            }
        }

        if !self.done() && self.re.is_match(&l) {
            if self.emitted >= self.budget {
                self.capped = true;
            } else {
                // Leading context, without lines already shown with the previous match.
                let mut before: Vec<String> = self
                    .before
                    .iter()
                    .filter(|(no, _)| *no > self.last_shown)
                    .map(|(_, t)| t.clone())
                    .collect();
                let room = self.budget - self.emitted - 1;
                if before.len() > room {
                    before.drain(..before.len() - room);
                }
                self.emitted += 1 + before.len();
                self.matches.push(LogMatch {
                    line: self.line_no,
                    text: text.clone(),
                    before,
                    after: vec![],
                });
                self.last_shown = self.line_no;
                if self.ctx_n > 0 {
                    self.pending.push(self.matches.len() - 1);
                }
            }
        }
        if self.ctx_n > 0 {
            if self.before.len() == self.ctx_n {
                self.before.pop_front();
            }
            self.before.push_back((self.line_no, text));
        }
        true
    }
}

fn matches_size(ms: &[LogMatch]) -> usize {
    ms.iter()
        .map(|m| {
            m.text.len()
                + 16
                + m.before
                    .iter()
                    .chain(&m.after)
                    .map(|l| l.len() + 3)
                    .sum::<usize>()
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(lines: &[&str], pat: &str, ctx: usize, max: usize, budget: usize) -> Search {
        let mut sc = Search::new(Regex::new(pat).unwrap(), ctx, max, budget);
        for l in lines {
            if !sc.line((*l).into()) {
                break;
            }
        }
        sc
    }

    #[test]
    fn context_is_not_repeated() {
        let sc = run(&["a", "ERR 1", "b", "ERR 2", "c", "d"], "ERR", 1, 10, 100);
        assert_eq!(sc.matches.len(), 2);
        assert_eq!(sc.matches[0].before, ["a"]);
        assert_eq!(sc.matches[0].after, ["b"]);
        assert!(
            sc.matches[1].before.is_empty(),
            "b was shown as context already"
        );
        assert_eq!(sc.matches[1].after, ["c"]);
    }

    #[test]
    fn stops_after_max_matches() {
        let sc = run(&["x1", "x2", "x3", "x4"], "x", 0, 2, 100);
        assert_eq!(sc.matches.len(), 2);
        assert!(sc.stopped);
        assert_eq!(sc.line_no, 2);
    }

    #[test]
    fn budget_caps_output() {
        let sc = run(&["x", "x", "x", "x"], "x", 0, 10, 2);
        assert_eq!(sc.matches.len(), 2);
        assert!(sc.capped);
    }
}
