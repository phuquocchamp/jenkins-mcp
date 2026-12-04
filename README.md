[![Release](https://img.shields.io/github/v/release/phuquocchamp/jenkins-mcp?logo=github)](https://github.com/phuquocchamp/jenkins-mcp/releases)
[![CI](https://github.com/phuquocchamp/jenkins-mcp/actions/workflows/ci.yml/badge.svg)](https://github.com/phuquocchamp/jenkins-mcp/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/Rust-1.91+_·_2024_edition-CE422B?logo=rust&logoColor=white)](https://www.rust-lang.org)
[![MCP](https://img.shields.io/badge/MCP-rmcp_3.x_·_stdio-6E56CF)](https://modelcontextprotocol.io)
[![Claude Code](https://img.shields.io/badge/Claude_Code-plugin-D97757?logo=anthropic&logoColor=white)](https://code.claude.com)
[![Jenkins](https://img.shields.io/badge/Jenkins-Pipeline-D24939?logo=jenkins&logoColor=white)](https://www.jenkins.io)

<a id="readme-top"></a>

<div align="center">

# jenkins-mcp

**Jenkins for AI agents: diagnose, watch, trigger.**

Ask Claude *"why did the last master build fail?"* and get the failing stage and step, the error lines, failed tests and the commits in that build, in one call.

[**Install**](#-installation) · [**Tools**](#-tools) · [**Watching builds**](#-watching-builds) · [**Release**](#release)

</div>

---

<details>
  <summary>Table of Contents</summary>
  <ol>
    <li>
      <a href="#-about-the-project">About The Project</a>
      <ul>
        <li><a href="#-the-problem">The Problem</a></li>
        <li><a href="#-the-approach">The Approach</a></li>
        <li><a href="#%EF%B8%8F-architecture">Architecture</a></li>
        <li><a href="#-built-with">Built With</a></li>
      </ul>
    </li>
    <li><a href="#%EF%B8%8F-project-structure">Project Structure</a></li>
    <li>
      <a href="#-getting-started">Getting Started</a>
      <ul>
        <li><a href="#-prerequisites">Prerequisites</a></li>
        <li><a href="#-installation">Installation</a></li>
        <li><a href="#%EF%B8%8F-configuration">Configuration</a></li>
        <li><a href="#-other-ways-to-install">Other Ways To Install</a></li>
      </ul>
    </li>
    <li><a href="#-usage">Usage</a></li>
    <li><a href="#-tools">Tools</a></li>
    <li><a href="#-watching-builds">Watching Builds</a></li>
    <li><a href="#-development">Development</a></li>
    <li><a href="#%EF%B8%8F-roadmap">Roadmap</a></li>
    <li><a href="#-contact">Contact</a></li>
  </ol>
</details>

## 📖 About The Project

`jenkins-mcp` is a Rust [MCP](https://modelcontextprotocol.io) server plus a Claude skill (`jenkins-mcp`), shipped together as a Claude Code plugin. It is the Rust port of the `jk` Go CLI, phase 1: the shared core and the MCP server. A CLI on the same core comes later.

### 🧩 The Problem

Finding out why a pipeline failed means opening Blue Ocean or the stage view, finding the red stage, opening the right step, and scrolling a long console log. Following a build you just started means refreshing the page. An agent with raw API access does the same thing with more calls: it downloads whole logs, polls in a loop, and nothing stops it from triggering or stopping jobs it should not touch.

### 🧭 The Approach

- **One call to diagnose.** `build_diagnose` returns the first failing stage and step, the end of that step's log with error highlights, failed tests and SCM changes.
- **The server watches, not the model.** `build_watch` polls Jenkins itself, sends MCP progress, and returns as soon as a stage fails, even while the build still runs, with the diagnosis inside.
- **Tiers.** `JENKINS_TIER=read` (default) registers only read tools; `write` adds `build_trigger`; `danger` adds `build_stop`. Tools above the tier do not exist for the model.
- **Human confirmation.** `build_stop` asks the person through an MCP elicitation dialog, and fails closed. The model cannot approve its own stop.
- **Scoped.** `JENKINS_ALLOWED_JOBS` takes globs with `!` denies, checked before any request is sent.
- **Small output.** ANSI codes and timestamps are stripped; every result is capped at 64 KiB.
- **No ports, no daemon.** Claude Code starts the server as a child process over stdio. Settings come from environment variables only; the token never appears in output or logs.

### 🏗️ Architecture

```mermaid
flowchart LR
    U([You]) -->|question| C[Claude Code]
    S["skill: jenkins-mcp<br/>which tool, in which order,<br/>how to follow a build"] -.->|guides| C
    C <-->|"JSON-RPC over stdio<br/>progress · elicitation"| M["jenkins-mcp<br/>rmcp 3.x, 11 tools"]
    M -->|calls| K["jenkins-core<br/>config · tier + job guard ·<br/>stages · logs · watch"]
    K -->|"HTTPS + Basic auth (API token)"| J[(Jenkins REST,<br/>Pipeline Graph View)]
```

A `build_trigger` followed by `build_watch` runs through these steps:

1. `build_trigger` checks the tier and the job allowlist, rejects unknown parameters and invalid choices, and returns the queue id with a `next` hint.
2. `build_watch` polls the queue item until the build starts, then the build and its stages.
3. Each poll sends an MCP progress notification. In Claude Code a call longer than about two minutes moves to the background.
4. When a stage fails, or the build ends, the server diagnoses the build and returns one structured result.

### 🧱 Built With

| Layer | Choice |
|---|---|
| MCP server | Rust 2024 edition, [`rmcp`](https://crates.io/crates/rmcp) 3.x over stdio, `tokio` |
| Jenkins client | `reqwest` with rustls, `serde`; no MCP dependency, so a CLI can reuse it |
| Pipeline data | Pipeline Graph View (`stages/tree`, `allSteps`), falling back to `wfapi` |
| Agent guidance | Claude skill `jenkins-mcp` (tool order, watch loop, safety rules) |
| Distribution | Claude Code plugin + marketplace, POSIX launcher, GitHub Releases |
| Tests | Unit tests, [`wiremock`](https://crates.io/crates/wiremock) HTTP mocks, stdio smoke and elicitation scripts |
| CI | GitHub Actions: fmt, clippy, tests, shellcheck; builds for macOS, Linux (musl) and Windows on each `v*` tag |

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## 🗂️ Project Structure

```
jenkins-mcp/
├── .claude-plugin/
│   ├── plugin.json            # Plugin manifest: version, MCP server registration
│   └── marketplace.json       # Lets `claude plugin marketplace add phuquocchamp/jenkins-mcp` find the plugin
├── crates/
│   ├── jenkins-mcp/           # Thin MCP adapter: tools, progress, elicitation, error mapping; logs to stderr only
│   └── jenkins-core/          # All Jenkins logic: env config, tier + job guard, REST client, stages, logs, diagnose, watch
├── launcher/
│   └── jenkins-mcp-launch     # Plugin entry point: finds or downloads the release binary, verifies sha256
├── skills/
│   └── jenkins-mcp/           # Claude skill: which tools to call, how to follow a build, safety rules
├── scripts/
│   ├── mcp_smoke.py           # Handshake and tool list per tier over stdio
│   └── elicit_test.py         # build_stop confirmation round trip against a stub Jenkins
├── .github/workflows/         # ci.yml (fmt, clippy, tests, scripts, shellcheck), release.yml (tag → binaries)
└── CHANGELOG.md
```

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## 🚀 Getting Started

### ✅ Prerequisites

* [Claude Code](https://code.claude.com)
* A Jenkins user and its API token (*your name → Security → API Token → Add new token*)
* macOS or Linux for the one-step plugin install. On Windows, see [Other Ways To Install](#-other-ways-to-install).
* While the repository is private: the [GitHub CLI](https://cli.github.com) logged in (`gh auth login`) with access to it. The launcher uses it to download the release binary.

### 📦 Installation

1. Set your settings, e.g. in `~/.zshrc.local`, then open a new terminal:
   ```sh
   export JENKINS_URL=https://jenkins.example.com
   export JENKINS_USER=your.id
   export JENKINS_API_TOKEN=...              # your own token
   export JENKINS_TIER=read                  # optional: read | write | danger
   export JENKINS_ALLOWED_JOBS='team-a/**'   # optional: default is every job your user can see
   ```

2. Install the plugin. It brings the `jenkins` server and the `jenkins-mcp` skill:
   ```sh
   claude plugin marketplace add phuquocchamp/jenkins-mcp
   claude plugin install jenkins-mcp@jenkins-mcp --scope user    # or --scope project
   ```
   Inside a session, `/plugin install jenkins-mcp --marketplace phuquocchamp/jenkins-mcp` does both steps (Claude Code 2.1.275 or later).

3. Start `claude` from a terminal that has `JENKINS_*` set, and check the connection:
   ```sh
   claude mcp list
   # plugin:jenkins-mcp:jenkins: … ✔ Connected
   ```

The first start downloads the server binary that matches the plugin version from [GitHub Releases](https://github.com/phuquocchamp/jenkins-mcp/releases), checks its sha256, and caches it in `~/.cache/jenkins-mcp/<version>/`. This takes a few seconds, once.

**Update:** `claude plugin update jenkins-mcp@jenkins-mcp`. A new plugin version fetches its matching binary.

**Troubleshoot:** if the server does not connect, read its log in `/mcp`. Settings and token problems show there, for example `JENKINS_URL is not set or empty` or `UNAUTHORIZED`. Outside Claude, `jenkins-mcp --check` prints the user, tier, job globs and tools.

### ⚙️ Configuration

| Variable | Required | Default | Meaning |
|---|---|---|---|
| `JENKINS_URL` | yes | | Controller base URL, https (http only for localhost) |
| `JENKINS_USER` | yes | | Jenkins user id that owns the token |
| `JENKINS_API_TOKEN` | yes | | API token; never logged or returned |
| `JENKINS_TIER` | no | `read` | `read`, `write` (+ `build_trigger`), `danger` (+ `build_stop`) |
| `JENKINS_ALLOWED_JOBS` | no | every job | Comma-separated job globs: `*` one segment, `**` any depth, `!` prefix denies. Example: `team-a/**,!team-a/prod/**` |
| `JENKINS_MAX_LOG_LINES` | no | `2000` | Upper limit of log lines per call |
| `JENKINS_TIMEOUT_SECS` | no | `30` | HTTP timeout per request |
| `JENKINS_WATCH_MAX_SECS` | no | `1800` | Longest single `build_watch` call |
| `RUST_LOG` | no | `jenkins_mcp=info,jenkins_core=info` | Log filter; logs go to stderr |
| `JENKINS_MCP_BIN` | no | | Plugin only: run this binary instead of the release download |

Settings reach the server through `${...}` expansion in [`plugin.json`](.claude-plugin/plugin.json). A missing required `${VAR}` shows as `Missing environment variables` in `claude mcp list`. No secret is stored in the plugin. Its `timeout` (one hour) lets a `build_watch` call run to its limit.

The plugin starts the server through [`launcher/jenkins-mcp-launch`](launcher/jenkins-mcp-launch), which picks the binary in this order:

1. `$JENKINS_MCP_BIN`, if set.
2. The cached release binary for this plugin version, downloaded first if it is missing: with `curl`, or with `gh release download` when the repository is private. Builds exist for macOS (arm64, x64) and Linux (x64, arm64, static musl).
3. `jenkins-mcp` on `PATH`, only if the download fails or there is no build for the platform.

To keep the token out of dotfiles on macOS, store it in the Keychain:

```sh
security add-generic-password -a "$USER" -s jenkins-api-token -w   # prompts for the token
# in ~/.zshrc.local
export JENKINS_API_TOKEN="$(security find-generic-password -a "$USER" -s jenkins-api-token -w 2>/dev/null)"
```

### 🧰 Other Ways To Install

**Without the plugin.** Install the binary yourself, from a [release asset](https://github.com/phuquocchamp/jenkins-mcp/releases) or from source with Rust (`rustup`), then register it:

```sh
cargo install --git https://github.com/phuquocchamp/jenkins-mcp jenkins-mcp   # → ~/.cargo/bin/jenkins-mcp
jenkins-mcp --check
# ok: https://jenkins.example.com/ as your.id (Your Name)
# tier: read
# jobs: all
# tools: build_diagnose, build_get, build_log, build_watch, job_get, job_list, log_search, test_failed, whoami
claude mcp add --scope user jenkins \
  -e 'JENKINS_URL=${JENKINS_URL}' -e 'JENKINS_USER=${JENKINS_USER}' \
  -e 'JENKINS_API_TOKEN=${JENKINS_API_TOKEN}' -e 'JENKINS_TIER=${JENKINS_TIER:-read}' \
  -e 'JENKINS_ALLOWED_JOBS=${JENKINS_ALLOWED_JOBS:-}' -- jenkins-mcp
```

To get the skill as well, copy [`skills/jenkins-mcp/`](skills/jenkins-mcp) into `~/.claude/skills/`.

**Windows.** Claude Code cannot run the shell launcher there. Download `jenkins-mcp-x86_64-pc-windows-msvc.exe` from the release, then register it and copy the skill as above.

**Claude Desktop / Cursor.** Apps opened from the Dock do not read your shell profile, so `${...}` has nothing to expand and `PATH` has no `~/.cargo/bin`. Give them the absolute binary path and the values directly, e.g. in `claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "jenkins": {
      "command": "/Users/YOU/.cargo/bin/jenkins-mcp",
      "env": {
        "JENKINS_URL": "https://jenkins.example.com",
        "JENKINS_USER": "your.id",
        "JENKINS_API_TOKEN": "YOUR_TOKEN",
        "JENKINS_TIER": "read"
      }
    }
  }
}
```

This file then holds your token: keep it out of git and readable only by you.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## 🧑‍💻 Usage

Ask in plain language, or paste a job or build URL. The skill tells Claude which tools to call:

- *"Why did the last build of team-a/api/master fail?"*
- *"Show the failed tests of build 51"*
- *"Search the log of #51 for 'could not resolve'"*
- *"Run team-a/api/master with VERSION=1.4.0 and tell me when it fails or finishes"* (tier `write`)
- *"Stop build 52"* (tier `danger`; you confirm in a dialog)

A typical diagnosis gives the failing stage and step with its command, the error lines, the likely cause, failed tests, and the commits in the build.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## 🛠️ Tools

| Tool | Tier | What it does |
|---|---|---|
| `whoami` | read | Authenticated user, URL, tier, job globs (connection check) |
| `job_list` | read | Children of a folder or multibranch project |
| `job_get` | read | Kind, last build numbers, parameter definitions |
| `build_get` | read | Result, causes, parameters, changes; `include_stages` adds stages with errors and failing steps |
| `build_diagnose` | read | Failing stage and step, its log tail with highlights, failed tests, changes; defaults to the last failed build |
| `build_log` | read | Log tail of the console, one stage, or the failing step |
| `log_search` | read | Regex over the console log with line numbers and context |
| `test_failed` | read | Failed JUnit cases with trimmed details |
| `build_watch` | read | Server-side wait by `queue_id` or `ref`, see [Watching Builds](#-watching-builds) |
| `build_trigger` | write | Validated parameters, `dry_run`; returns `queue_id` and the `build_watch` call to make next |
| `build_stop` | danger | Aborts a build after the person confirms in a dialog |

A job is a path (`folder/sub/job`; multibranch `project/feature%2Fx`) or a pasted Jenkins URL. A ref is a build number or `last`, `lastFailed`, `lastSuccessful`, `lastCompleted`.

Every tool returns structured JSON. Errors come back as tool errors the model can read: `{code, message, hint, retryable}` with codes `CONFIG`, `USAGE`, `POLICY_DENIED`, `NEEDS_CONFIRMATION`, `NOT_FOUND`, `UNAUTHORIZED`, `FORBIDDEN`, `CONFLICT`, `UPSTREAM`, `CANCELLED`.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## 👀 Watching Builds

`build_watch` polls the queue item every 2 s and the build every 5 s, and reads `stages/tree` (Pipeline Graph View) for a failed stage. Its `status` is one of:

| Status | Meaning |
|---|---|
| `succeeded`, `unstable`, `aborted`, `not_built` | The build ended |
| `failed` | The build ended with a failure; `diagnosis` is in the result |
| `failed_stage_while_running` | A stage failed but the build still runs (`fail_fast`, default on); `diagnosis` is in the result |
| `timed_out` | The call reached its limit; call again with the `next` arguments |

- **Progress.** Each poll sends an MCP progress notification when the client passes a `progressToken`.
- **Background.** In Claude Code a call longer than about two minutes moves to the background, and its result arrives as a notification, so the session stays usable.
- **Cancel.** Cancelling the call stops the polling at once.
- **Ask on failure.** With `ask_on_failure=true` and a client that supports elicitation, the server asks the person what to do next (diagnose, stop, ignore) and puts the answer in `user_choice`. It never acts on it by itself: a stop still goes through `build_stop` and its own confirmation.

The server negotiates MCP protocol 2025-11-25 at most, because rmcp does not send server-to-client requests (elicitation) on 2026-07-28.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## 🔧 Development

### Run from a clone

```sh
git clone https://github.com/phuquocchamp/jenkins-mcp.git && cd jenkins-mcp
cargo build --release
JENKINS_MCP_BIN=$PWD/target/release/jenkins-mcp claude --plugin-dir .   # load this checkout as the plugin
```

`--plugin-dir .` loads the server and skill from this folder for one session.

### Test

```sh
cargo test --workspace                          # unit + mock-HTTP tests
python3 scripts/mcp_smoke.py                    # handshake + tool list per tier, no Jenkins needed
python3 scripts/elicit_test.py                  # build_stop confirmation round trip against a stub Jenkins
target/release/jenkins-mcp --check              # live: your JENKINS_* settings and token
claude plugin validate .                        # plugin and marketplace manifests
```

### Release

1. Set the same version in `Cargo.toml` (`[workspace.package]`) and `.claude-plugin/plugin.json`, add the changes to `CHANGELOG.md`, and commit.
2. Tag and push: `git tag v0.2.0 && git push origin v0.2.0`.
3. [`release.yml`](.github/workflows/release.yml) checks that the versions match the tag, runs the tests, builds every target, and publishes `jenkins-mcp-<target>[.exe]` with a `.sha256` for each.

Users get the new binary when they update the plugin. Push the tag before they update: until the release exists, the launcher falls back to `jenkins-mcp` on `PATH`.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## 🗺️ Roadmap

- [x] Read tools: jobs, builds, stages, diagnosis, logs, log search, failed tests
- [x] Server-side `build_watch` with progress and early return on a failed stage
- [x] Tiers, job allowlist, human confirmation for `build_stop`
- [x] Claude Code plugin with a one-step install and prebuilt binaries
- [ ] Watch tested end to end on a running build in Claude Code
- [ ] Replay, queue and node tools from `jk`
- [ ] Standalone CLI on top of `jenkins-core`
- [ ] One-step plugin install on Windows

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## 📬 Contact

Project maintainer: [@phuquocchamp](https://github.com/phuquocchamp)

Project Link: [https://github.com/phuquocchamp/jenkins-mcp](https://github.com/phuquocchamp/jenkins-mcp)

<p align="right">(<a href="#readme-top">back to top</a>)</p>
