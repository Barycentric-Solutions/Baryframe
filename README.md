# Baryframe

**Claude Code and Codex inside a Linux VM on Windows. One shell tool. ~200-token prompt. No Docker, no WSL.**

A Windows coding-agent harness I built to spend less on long build, test, and debug loops — without handing an agent my host machine.

By Barycentric Solutions | Public Windows alpha

**Works on Windows 11 Home x64:** uses Windows Hypervisor Platform (WHPX); Windows Pro and Hyper-V Manager are not required.

[![Download Baryframe Alpha for Windows](https://img.shields.io/badge/Download-Baryframe_Alpha_for_Windows-2ea44f?style=for-the-badge&logo=windows)](https://github.com/Barycentric-Solutions/Baryframe/releases/download/alpha-2026-12-24-codex-compat/Baryframe-Alpha-18e07277-MinimalRuntime-Setup.exe)

**Free public alpha** (December 24, 2026, Codex compatibility update). Unsigned installer — verify against the [release SHA-256 checksums](https://github.com/Barycentric-Solutions/Baryframe/releases/tag/alpha-2026-12-24-codex-compat). [Original R9 alpha](https://github.com/Barycentric-Solutions/Baryframe/releases/tag/alpha-2026-12-23-r9).

[User guide](docs/USER-GUIDE.md) | [CLI guide](README-CLI.md) | [Agent integration](docs/integration/README.md) | [Agent skill](docs/integration/skills/baryframe/SKILL.md) | [Build from source](docs/BUILD.md)

<!-- Demo GIF/screenshot goes here: agent running tests in the VM, network/host access failing, tests passing. -->

## Run a coding agent in a VM on Windows — without Docker

| | Baryframe | Agent on your host | Docker | WSL2 |
| --- | --- | --- | --- | --- |
| Where commands run | Per-project Linux micro-VM | Your Windows machine | Container, host kernel | Linux VM, Windows drives usually mounted |
| Host filesystem | No shell or filesystem mounts by default | Full access | Whatever you mount | `/mnt/c` by default |
| Networking | Guest networking off by default | On | On unless you configure it off | On |
| Tool / prompt overhead | One `shell` tool, ~200-token base prompt | The client's full tool schema and prompt prefix | The client's full tool schema and prompt prefix | The client's full tool schema and prompt prefix |
| Setup | Installer includes the VM runtime | Nothing to install | Docker Desktop + image upkeep | Distro + Linux-side tooling upkeep |

## Trust snapshot

- **Unsigned alpha.** Windows SmartScreen may warn about an unknown publisher. Compare the download to the published SHA-256 — a match verifies file integrity, not publisher identity. Do not disable security protections.
- **Source-available alpha.** Inspect the exact released application and installer source or [build it yourself](docs/BUILD.md). The original code is licensed under PolyForm Noncommercial 1.0.0; third-party runtime sources, notices, and checksums remain separate.
- **What the VM does and doesn't protect.** Guest networking is off by default and commands run in the guest, not on your host. If you use a cloud model, the host still sends conversation context and tool output to that provider — VM isolation protects your machine, it doesn't give you cloud inference privacy.
- **Tested:** Windows 11 x64. Windows 10 x64 intended but unverified. No ARM64 support claimed.

The self-contained installer includes the native Rust desktop, headless CLI, isolated Linux runtime, and optional agent integration examples. Provider clients are not bundled; bring your own compatible official client or API connection. The matching third-party runtime source archive, component notices, release notes and SHA-256 checksums are supplied alongside the release. The exact alpha application and installer source is also available in this repository, with [build instructions and source/binary hashes](docs/BUILD.md).

**Unsigned alpha:** Windows SmartScreen may show an unknown/untrusted-publisher warning. Compare the download to the published SHA-256; a match verifies file integrity, not publisher identity. Do not disable security protections. Windows 11 x64 tested; Windows 10 x64 intended but unverified. No ARM64 support claimed.

I really don't think a coding agent should need a 20-tool schema and a 30,000-token prompt prefix just to run tests, read a failure, and try again. So Baryframe gives the model one `shell` tool (~200-token base system prompt) and by default runs its commands inside an isolated Linux micro-VM on Windows Hypervisor Platform (WHPX/QEMU) — no Docker Desktop, no WSL2, and no shell or filesystem mounts on your Windows host.

Baryframe boots, wakes and sleeps per-project VMs automatically (with configurable RAM and vCPU sizing per workload), supports native cron for scheduled background turns, and can run parallel turns across separate chats and projects up to your machine's RAM and CPU capacity. You stay in charge of what goes in and what comes back.

## Why I built it

My bet is that skills and structured wrappers belong on an outer orchestrator, while an inner-loop builder works faster and cheaper when you get out of its way. You can actually cut the cost of long inner loops with a tiny, cache-stable prompt prefix, return-path filtering that strips provider wrapper noise out of history, and append-only JSONL ledgers with pinned briefs that survive mid-run compaction.

Guest networking is off by default. If you use a cloud model, the Windows host still sends the conversation context and tool output needed for each turn to that provider. The VM isolation protects your machine — it doesn't give you cloud inference privacy.

## What you could use it for

- **Parallel build, test and fix loops.** Let multiple agent turns work through failing test suites, refactors, or heavy compiler builds in separate, appropriately sized Linux workspaces, while your main Windows checkout stays untouched.
- **Trying risky patches away from your host.** Give an agent an unfamiliar repo, a dependency upgrade or a bounded change inside an offline VM, and then inspect what changed before anything touches your real working tree.
- **Auditing and scheduled sweeps against pinned, read-only evidence.** Mount reference repos, logs or specs as read-only ext4 evidence disks, and use native cron plus subagents to run recurring drift checks, codebase maps, or verification queries without modifying the source.
- **General-purpose batch work over local files.** Because the inner loop is a real Linux userspace (`bash`, Python, standard CLI tools) rather than a fixed IDE wrapper, the same airlock works beyond code patches — parsing messy filings or logs, running best-of-N experiments, or generating structured datasets and reports from staged inputs.

## Bring your own model

- **Existing subscriptions.** Route turns through signed-in Claude Code or Codex CLI sessions where your Claude or ChatGPT plan permits, without taking on their built-in host tools or prompt overhead. Subscription and direct API billing stay separate.
- **API keys and custom endpoints.** Connect Anthropic, OpenAI, Gemini, AWS Bedrock, or a compatible custom/saved HTTP endpoint. I've mostly exercised the current alpha with Claude Code subscriptions and AWS Bedrock — not every provider combination has been tested yet.
- **Local models.** Point Baryframe at a local server (such as `llama-server`) over host loopback. Inference stays on your GPU while commands execute inside the offline guest VM. I've smoke-tested loopback connectivity, but end-to-end local coding runs haven't been benchmarked yet.

## What is available in the alpha

- Native Rust Windows desktop and headless CLI. Default isolated per-project VM execution, plus explicitly selected local-repo CLI execution with a different trust boundary. Local mode is not VM isolation.

- Interactive and parallel agent turns, scheduled work, Stop, session continuity, read-only evidence, archive/freeze and opt-in integration examples for outer agents. The CLI uses `baryframe-cli run`, `shell` and `serve`; the included stdin-only wrapper and `SKILL.md` are optional. They do not automatically grant provider permissions.

- Existing official Claude Code and Codex clients are detected. Metadata recognition verified against Claude Code 2.1.354 and Codex 0.180.0-alpha.5 and 0.180.0-alpha.5.1. Unknown incompatible versions refuse the provider route rather than silently relaxing safeguards. Users install and authenticate their own clients under their provider terms.

**Host requirements:** Windows 11 x64 tested (Windows 10 x64 intended/unverified), hardware virtualization, Windows Hypervisor Platform, Windows OpenSSH Client, local NTFS. The installer includes the provider-free VM runtime. It does not bundle provider clients or a project-cli tool image.

### Windows setup and troubleshooting

- **Per-user installation:** Extract into a new writable local NTFS folder under your user account. The installer does not need a machine-wide Program Files install and does not enable Windows features itself.
- **Virtualization:** Enable Intel VT-x or AMD SVM in firmware, and enable Windows Hypervisor Platform (WHPX) and Windows OpenSSH Client if missing. Windows feature changes may require administrator rights and a restart. Reboot if Windows requests it, then run `baryframe-cli doctor` in the install folder before trying a VM. See the [Windows setup guide](docs/SETUP_WINDOWS.md).
- **Guest storage:** Default VM projects import files into their own sparse ext4 disks. Guest-side builds, tests and Git commands use the Linux filesystem rather than a WSL2 `/mnt/c` or host-drive mount. Read-only evidence uses separate ext4 disks. Explicit local-repo CLI mode runs outside the VM.
- **Unsigned installer:** Compare the setup file against `RELEASE-SHA256SUMS.txt` on the release page. A matching hash verifies integrity, not publisher identity; only proceed if you can establish the download's authenticity. Do not disable SmartScreen or Defender. Report unexpected detections with the Windows version, filename, and detection name (omit private files and credentials). A trusted code-signing certificate is planned for a later release.
- **Windows 10:** Neither installer acceptance nor WHPX VM boot has been verified on Windows 10 x64. If you try it, please report the Windows build, whether installation succeeded, the `doctor` result, and whether the first model-free VM shell command ran. In a fresh test profile, run `baryframe-cli project create InstallerTest`, then `baryframe-cli shell --project InstallerTest "uname -s"` (expected output: Linux). Windows 11 x64 is the tested platform.

**Verification:** R9 passed 785 Linux tests and 708 native Windows tests (0 failures; 2 and 65 ignored respectively), 36/36 non-VM integration, 58/58 native VM skill/evidence/archive, and 13/13 installer checks. Fresh installed VM boot, model-free Linux command, clean shutdown and saved project reopen passed. The preceding build received an independent security review, and the four identified nonblocking findings were fixed and regression-tested in R9. This is an alpha, not a whole-program formal proof or guarantee of security or universal compatibility. See the release notes for precise test scope and limitations.

**Codex compatibility update (December 24):** adds the exact Codex 0.180.0-alpha.5.1 version after matching all 501 schema files. Exact hotfix Linux suite 785 passed (2 ignored); focused native Windows Codex tests 74 passed (26 ignored), isolated installer checks 12/12. A test-only no-tool synthetic subscription turn succeeded through the actual .5.1 adapter (GPT-6 Luna); the exact production CLI also refreshed its catalog. No new full Windows/VM acceptance or exact shipped EXE live inference claim. See the [hotfix release notes](https://github.com/Barycentric-Solutions/Baryframe/releases/tag/alpha-2026-12-24-codex-compat).

## Early benchmark: matched task passes at lower token spend

See the [full benchmark results, trial-level tables, and methodology](benchmarks/README.md) for the later repeated Max trials and High/XHigh pilot.

I ran an earlier Baryframe build once on a five-task Terminal-Bench adaptation, with Claude Opus 5.5 (Extra High effort) under 96-step / 20-minute per-task caps. It passed 2 of 5 tasks (66/77 underlying checks) in 46m 47s of total agent time, and read 91.8% of its 6.38M input tokens from prompt cache:

| Task | Baryframe (Extra High, 1 run) | Claude Code (Max, 5-run avg) | Omnara (Max, 3-run avg) |
| --- | ---: | ---: | ---: |
| `sound-change-cascade` | PASS (7/7 checks) · $2.47 · 11.8m | 5/5 runs · $6.51 · 59.8m | 3/3 runs · $7.62 · 64.0m |
| `fin-saccr-rwa` | PASS (24/24) · $1.62 · 7.5m | 5/5 · $6.02 · 31.5m | 3/3 · $5.67 · 26.2m |
| `session-window-debug` | FAIL (6/7) · $1.63 · 8.9m | 1/5 · $8.74 · 52.3m | 1/3 · $7.85 · 38.6m |
| `cargo-flight-dispatch` | FAIL (19/27) · $1.31 · 6.3m | 0/5 · $7.63 · 34.8m | 0/3 · $5.38 · 28.6m |
| `ontology-kg-querying` | FAIL (10/12) · $3.88 · 12.3m | 0/5 · $17.50 · 51.9m | 0/3 · $13.50 · 51.2m |
| 5-task suite total | 2/5 passed · $10.90 est. · 46.8m | 2–3/5 · $46.40 · 230.3m | 2–3/5 · $40.02 · 208.6m |

The Baryframe dollar figures are fixed-rate API-equivalent estimates ($4/M uncached input, $8/M 1h cache write, $0.20/M cache read, $20/M output; suite total summed from unrounded token counts), not billed charges. The run executed over a Claude Code subscription with $0 additional per-token spend.

The published comparison rows used Opus 5.5 Max across multiple trials, with their own harness environments, budgets and graders. Spending less on a failed task doesn't establish efficiency, and a single Extra High trial doesn't prove a general cost advantage — it's a concrete reason to run matched-effort, repeated-trial comparisons next.

## What would you run in it?

If you build software or run agents at work, what's one coding, scheduled audit, or batch-processing loop you'd gladly hand to an isolated VM that you don't want running directly on your host machine (or paying 40M+ tokens to iterate through)?

To share feedback on the public Windows alpha or suggest a workload to test, [open an Issue](../../issues/new) in this repository. Tell me what harness you run today, where it gets expensive or risky, and what Baryframe would need to do to earn a slot alongside your current editor or outer agent.

*The original Baryframe alpha source is source-available under the repository license, [PolyForm Noncommercial 1.0.0](LICENSE); this is not an OSI-approved open-source license. Commercial use outside the license grant requires written permission. Third-party components retain their respective licenses and rights; their matching runtime source and notices are provided with the release.*

**Inspired by:** Microsoft Research's Freehand: The Bitter Lesson Comes to Agent Harnesses. Baryframe was written independently and is not a fork of Microsoft Research's Freehand. The Rust alpha is a port of my own earlier Python harness, which was also internally called FreeHand before I renamed it Baryframe. The legacy internal identifiers and references to that Python implementation in the source refer to my own work, not Microsoft Research's code. The older Python reference and port-generation harness are not included in this alpha source snapshot.
