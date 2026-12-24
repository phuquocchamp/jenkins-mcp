# Changelog

All notable changes to jenkins-mcp (server, skill and plugin) are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.1] - 2026-12-24

### Fixed
- TLS trusts the system CA store (or the file in `SSL_CERT_FILE`) instead of a list built into the binary, so the server works behind a proxy with its own CA and with an internal CA.

## [0.1.0] - 2026-12-04

### Added
- Rust port of `jk` (Go), phase 1: `jenkins-core` (no MCP types) and the `jenkins-mcp` MCP server over stdio (rmcp 3.x).
- Eleven tools in three tiers (`JENKINS_TIER`): read `whoami`, `job_list`, `job_get`, `build_get`, `build_diagnose`, `build_log`, `log_search`, `test_failed`, `build_watch`; write `build_trigger`; danger `build_stop`.
- `build_watch`: server-side wait by queue id or build number, progress notifications, early return when a stage fails while the build runs, diagnosis in the result, optional "what next?" question to the human.
- `build_stop` asks the human through MCP elicitation and fails closed; `confirm=true` only for clients without dialogs.
- Job allowlist with globs and `!` denies (`JENKINS_ALLOWED_JOBS`), checked before any request.
- Configuration from environment variables only; `--check` validates the setup.
- Claude skill `jenkins-mcp`.
- Claude Code plugin and marketplace, a launcher that downloads the release binary for the plugin version (curl, or `gh` for a private repository), checks its sha256 and caches it.
- Release workflow: binaries for macOS (arm64, x64), Linux (x64, arm64, musl) and Windows (x64) on each `v*` tag.

[Unreleased]: https://github.com/phuquocchamp/jenkins-mcp/compare/v0.1.1...HEAD
[0.1.1]: https://github.com/phuquocchamp/jenkins-mcp/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/phuquocchamp/jenkins-mcp/releases/tag/v0.1.0
