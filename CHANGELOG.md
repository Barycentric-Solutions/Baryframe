# Changelog

All notable user-visible changes, pinned provider CLI versions, and upgrade notes for Baryframe are documented in this file.

## [Unreleased] — Next Alpha (In flight, not yet released)

### Highlights
* **Repository & Documentation Overhaul:** Added Worker VM isolation proof matrix, honest runtime comparison table (`Baryframe` vs. `T3 Code` / `Festival` / `Pi` / `Docker & WSL2`), `SECURITY.md`, `CONTRIBUTING.md`, `SUPPORT.md`, and read-only `AGENTS.md` preflight instructions.
* **Workstation UI Pass (in flight, not shipped):** Pinned-project tabs, collapsible right Inspector, and full 64-character SHA-256 digest exposure in the `Project managers` authorization dialog (scheduled managers are private beta / next alpha).
* **Upcoming Surfaces (Planned):** Authenticode-signed Windows installer, Linux host build, and VS Code companion extension.

---

## [alpha-2026-12-24-codex-compat] — 2026-12-24

Codex compatibility update: adds Codex CLI 0.180.0-alpha.5.1 support; runtime bytes unchanged from R9. See release notes.

## [alpha-2026-12-23-r9] — 2026-12-23

### Highlights
* **Native Rust Windows Desktop & CLI Runtime:** Native Windows `x86_64` desktop and CLI executables driving per-project WHPX/QEMU Linux micro-VMs on `raw` sparse `ext4` workspaces (works on **Windows 11 Home & Pro** without Hyper-V Manager, Docker, or WSL2).
* **Lean ~200-Token Inner Builder Loop:** Single shell tool over Linux userspace (`bash`, `python3`, `git`), mid-turn compaction with owner-pinned briefs, and optional session-written compaction summaries.
* **Read-Only `ext4` Evidence Disks:** Block-level read-only `/evidence/*` mounts for safe repo, log, and document auditing without host filesystem sharing.
* **Parallel & Scheduled Work:** Background turns across multiple projects and native cron scheduling. (Digest-gated Project Managers are private beta / next alpha, not part of this public alpha.)
* **Sync-Before-Dispatch JSONL Ledger:** Exclusive `desktop.lock` byte locking and `sync_all()` pre-dispatch durability so interrupted turns fail closed without blind shell replay.
* **Multi-Provider Model Routing:** Supports signed-in local CLIs (**Claude Code**, **Codex**), **AWS Bedrock**, direct API keys (**Anthropic**, **OpenAI**, **Google Gemini**), and local model servers.

### Known Limitations & Pinned CLI Versions
* **Unsigned Alpha Installer:** Verify downloads against `RELEASE-SHA256SUMS.txt` on the release page.
* **Strict CLI Version Recognition:** Metadata recognition verified against Claude Code `2.1.354` and Codex `0.180.0-alpha.5` / `0.180.0-alpha.5.1`; unknown incompatible versions refuse the provider route. Direct API and AWS Bedrock connections have no CLI version dependency.
* **Tested OS:** Windows 11 x64 (Home & Pro). Windows 10 x64 is unverified.
* **Lean Default Guest Image:** No Node.js or C/Rust compiler preinstalled in the base guest image.

### Upgrading
* Install cleanly onto a disposable alpha profile or verify existing workspace exports before upgrading across alpha cuts.
