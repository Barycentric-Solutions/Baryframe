# Baryframe

**Persistent multi-model agent orchestration inside per-project Linux micro-VMs. Fire-and-forget.**

<div align="center">

<img src="docs/assets/hero-banner-v4.svg" width="100%" alt="Baryframe — Persistent multi-model orchestration in isolated Linux micro-VMs" />

<br/>

<a href="https://github.com/Barycentric-Solutions/Baryframe/releases/tag/alpha-2026-12-24-codex-compat"><img src="docs/assets/badge-release-alpha.svg" height="28" alt="Release: alpha Dec 24 2026" /></a>&nbsp;
<a href="#quick-start"><img src="docs/assets/badge-platform-win11.svg" height="28" alt="Platform: Windows 11 Home &amp; Pro via WHPX" /></a>&nbsp;
<a href="LICENSE"><img src="docs/assets/badge-license-polyform.svg" height="28" alt="License: PolyForm Noncommercial 1.0.0" /></a>

<br/>

<a href="https://github.com/Barycentric-Solutions/Baryframe/releases/download/alpha-2026-12-24-codex-compat/Baryframe-Alpha-18e07277-MinimalRuntime-Setup.exe"><img src="docs/assets/cta-download-win11.svg" height="38" alt="Download Windows alpha installer (.exe)" /></a>&nbsp;&nbsp;
<a href="https://github.com/Barycentric-Solutions/Baryframe/releases/tag/alpha-2026-12-24-codex-compat"><img src="docs/assets/cta-checksums.svg" height="38" alt="RELEASE-SHA256SUMS.txt on the release page" /></a>&nbsp;&nbsp;
<a href="https://github.com/Barycentric-Solutions/Baryframe/wiki"><img src="docs/assets/cta-wiki.svg" height="38" alt="Wiki" /></a>

<p>
  <sub><em>Current alpha: native Windows desktop + CLI executables. Next-alpha UI screenshots use synthetic fixtures and are labeled as previews where shown.</em></sub>
  <br/>
  <sub><strong>Works on Windows 11 Home &amp; Pro</strong> via Windows Hypervisor Platform (WHPX) — no Hyper-V Manager, no Docker Desktop, no WSL2. Free for noncommercial use (<a href="LICENSE">PolyForm Noncommercial 1.0.0</a>); source is public in this repository (source-available, not OSI open source).</sub>
  <br/>
  <sub>Unsigned alpha installer: verify against <code>RELEASE-SHA256SUMS.txt</code> on the <a href="https://github.com/Barycentric-Solutions/Baryframe/releases/tag/alpha-2026-12-24-codex-compat">release page</a> before running. A matching SHA-256 proves file integrity, not publisher identity; Windows may show a SmartScreen unknown-publisher warning — do not run a file whose authenticity you cannot establish, and do not disable security protections.</sub>
</p>

<p>
  <a href="#see-it-run"><code>01 · See It Run</code></a> &nbsp;·&nbsp;
  <a href="#quick-start"><code>02 · Quick Start</code></a> &nbsp;·&nbsp;
  <a href="#isolation-boundary--what-it-isnt"><code>03 · Isolation</code></a> &nbsp;·&nbsp;
  <a href="#how-it-compares"><code>04 · Comparison</code></a> &nbsp;·&nbsp;
  <a href="#skeptic-faq"><code>05 · Skeptic FAQ</code></a> &nbsp;·&nbsp;
  <a href="#roadmap--governance"><code>06 · Roadmap</code></a> &nbsp;·&nbsp;
  <a href="docs/USER-GUIDE.md">User Guide</a> &nbsp;·&nbsp;
  <a href="README-CLI.md">CLI Guide</a> &nbsp;·&nbsp;
  <a href="docs/BUILD.md">Build from Source</a> &nbsp;·&nbsp;
  <a href="https://github.com/Barycentric-Solutions/Baryframe/wiki">Wiki</a>
</p>

</div>

---

### Why Baryframe

Standard coding-agent loops on Windows force a bad trade-off: click *Approve* on every shell command all afternoon, or hand an unconstrained agent PowerShell and your host filesystem—while multi-tool prompt bloat burns tokens and causes frontier models to lose the plot mid-run.

* **Delegate across multiple projects at once without babysitting** (four in parallel in my own daily use): Each project runs inside its own WHPX/QEMU Linux micro-VM (`raw` sparse `ext4` disk, configurable RAM/vCPU, network **off** by default; VMs boot, wake, and sleep automatically).
* **Stay sharp on long runs (~200-token inner loop):** Baryframe's own builder prefix is ~200 tokens over a single shell tool in real Linux userspace (`bash`, `python3`, `git`), paired with mid-turn compaction, owner-pinned briefs, and optional self-written session compaction summaries.
* **Scheduled managers that fail closed on drift (private beta / next alpha):** Scheduled Project Managers plan and delegate background worker runs—and immediately enter `[HELD]` if model, prompt, budget, or attachment terms change, blocking execution until a human re-authorizes the full 64-character SHA-256 digest.
* **Multi-model, provider-agnostic:** Route turns through your existing signed-in **Claude Code** or **Codex** CLI, **AWS Bedrock**, direct API keys (**Anthropic**, **OpenAI**, **Google Gemini**), or a local model server.

---

<img src="docs/assets/sec-01-see-it-run.svg" width="100%" alt="" />

## See It Run

> **Walkthrough video & 60s replay GIF:** *Planned with the next-alpha walkthrough package. Until then, inspect a dry-run scheduled manager preview below (private beta / next alpha) or run the 3-step read-only evidence check on a disposable fixture.*

<p align="center">
  <img src="docs/assets/architecture-diagram.svg" width="100%" alt="Baryframe runtime boundary: host control plane vs isolated guest execution" />
</p>

### Four Pieces, One Job Each

| Component | What It Does | Boundary Invariant |
| :--- | :--- | :--- |
| **Project Manager** *(private beta / next alpha)* | Scheduled or on-demand planner/judge (`Tools: None`—plans & evaluates in text) that delegates bounded turns to a Worker VM. | Held (`[HELD]`) until a human checks off the exact 64-character SHA-256 dry-run terms digest. |
| **Worker VM** | Per-project WHPX/QEMU Linux micro-VM (`bash`, `python3`, `git`) with configurable RAM/vCPU and single-shell-tool inner loop. | No live host filesystem mounts (no `/mnt/c`), network disabled unless explicitly enabled per project, files imported in and reviewed on export. |
| **Evidence Disk** | Separate read-only `ext4` block image mounted at `/evidence/NAME/files` inside the guest for repos, logs, specs, or audit fixtures. | Block-level read-only attachment; guest processes cannot mutate the evidence image or its host SHA-256 digest. |
| **Ledger** | Single-line append-only JSONL turn journal (`desktop.lock` exclusive byte lock + `sync_all()` before dispatch). | Interrupted turns, SSH drops, or crashes record an aborted/unconfirmed state and require a new checkpoint—never blind replay of non-idempotent shell commands. |

### Scheduled Manager Dry-Run Preview (Digest-Pinned, Private Beta / Next Alpha)

Before any scheduled manager or delegated worker can run, Baryframe generates a side-effect-free preview and locks authorization to its full 64-character SHA-256 digest:

```text
MANAGER TERMS PREVIEW (dry-run — nothing created or sent)
Name:       regression-watch · Every 20 min ("Run offline test matrix & summarize regressions")
Manager:    Claude Code · Sonnet · medium · 4 steps · 10m · Tools: None (plans & judges in text)
Worker:     my-project · Claude Code · Opus · high · 320 MiB isolated Linux micro-VM (net off by default)
Files:      Spec /specs/range-suite.md · Evidence /evidence/rfc9110-samples (read-only ext4)
Full SHA-256: 61a6cd62168eb83d0ed824c2744a6032af4daaf98f01b153592350f347df6e9a  (example digest computed from the example terms above)

[ ] I authorize exactly these terms, matching the full SHA-256 digest above
[ ] I authorize worker execution on my-project (320 MiB VM, Opus · high)
```

### What Would You Hand Off?

1. **Risky refactors & dependency upgrades off-host:** Import a project snapshot into a 512 MiB no-network VM, let an Opus or Codex loop iterate through build/test failures unassisted, and inspect the exported archive before anything touches your Windows working tree.
2. **Continuous read-only audits:** Attach production logs, regulatory filings, or a reference codebase as a read-only `/evidence/NAME/files` `ext4` disk and run scheduled extraction or invariant checks with zero write risk to the source material.
3. **Parallel multi-model comparisons:** Run multiple isolated projects side-by-side—e.g., testing a parser migration under Claude Code in one VM while a scheduled Bedrock or Gemini manager watches test fixtures in another.

---

<img src="docs/assets/sec-02-quick-start.svg" width="100%" alt="" />

## Quick Start

### 1. Prerequisites (Check First)

* **OS:** Windows 11 x64 (**Home** or **Pro**). *Windows 10 x64 uses the same WHPX APIs but is currently unverified.*
* **Platform features:** **Windows Hypervisor Platform (`WHPX`)** enabled (reboot completed, `hypervisorlaunchtype` not disabled by legacy third-party hypervisor tweaks) and **Windows OpenSSH Client** installed (`ssh.exe` on `PATH`).
* **Model connection (bring at least one):**
  * Signed-in **Claude Code** or **Codex** CLI on the host (*strict allowlisted CLI versions only—see release notes for exact pinned versions accepted by your build*), **or**
  * **AWS Bedrock** credentials, **or**
  * Direct API key (**Anthropic**, **OpenAI**, or **Google Gemini**), stored locally by Baryframe.

### 2. Download & Verify SHA-256 (Human Step)

Download the installer (`Baryframe-Alpha-18e07277-MinimalRuntime-Setup.exe`) and `RELEASE-SHA256SUMS.txt` from the [**December 24 alpha release**](https://github.com/Barycentric-Solutions/Baryframe/releases/tag/alpha-2026-12-24-codex-compat), then verify integrity in PowerShell **before** launching:

```powershell
# Compare output directly against RELEASE-SHA256SUMS.txt on the GitHub Release page
Get-FileHash .\Baryframe-Alpha-18e07277-MinimalRuntime-Setup.exe -Algorithm SHA256
```

Alpha builds are not yet Authenticode-signed, so Windows may show a SmartScreen unknown-publisher warning. A matching SHA-256 proves the file matches the published checksum (integrity), not who published it (identity). Only proceed if you can establish the download's authenticity from the official release page; do not disable SmartScreen or Defender, and do not treat bypassing the warning as a routine step. Install into a new private local NTFS directory, per the release notes.

### 3. Verify Host Readiness & Read-Only Evidence Integrity

1. In the install folder, run `baryframe-cli doctor` to check host readiness, create a disposable test project, and seal a small sample folder as evidence (see the [CLI guide](README-CLI.md)):
   ```powershell
   .\baryframe-cli.exe doctor
   .\baryframe-cli.exe project create EvidenceTest
   .\baryframe-cli.exe evidence add sample C:\path\to\sample-folder --project EvidenceTest
   ```
2. Test the actual mounted evidence directory inside the VM — it appears at `/evidence/sample/files`:
   ```powershell
   .\baryframe-cli.exe shell --project EvidenceTest "ls /evidence/sample/files && uname -a && python3 --version"
   .\baryframe-cli.exe shell --project EvidenceTest "touch /evidence/sample/files/write-test"
   ```
3. Verify the sealed evidence set from the host:
   ```powershell
   .\baryframe-cli.exe evidence verify sample --project EvidenceTest
   ```
4. **Expected result:** the listing and `uname`/`python3` run normally inside the Linux micro-VM, the `touch` is refused by the read-only mount (`Read-only file system`), and `evidence verify` confirms the evidence set is as it was sealed.

### Post-Install Agent Verification Prompt (Optional)

> **Security rule:** Never ask an unconstrained host agent to download or execute an unsigned installer. Run Steps 1–2 yourself first, then paste the prompt below into Claude Code, Codex, or your local coding agent to check host prerequisites in read-only mode:

```text
Read AGENTS.md in this repository. Do NOT download or execute any installer, modify Windows features, or touch live Baryframe profile/ledger directories under %LOCALAPPDATA% or %APPDATA%. Run a read-only Windows host preflight checking:
1. Windows build & architecture (x86_64 Windows 11 Home/Pro),
2. Whether Windows Hypervisor Platform (HypervisorPlatform) is Enabled (or EnablePending requiring reboot) and bcdedit hypervisorlaunchtype is not Off,
3. Whether Windows OpenSSH client (ssh.exe) and baryframe-cli is present in the install folder,
4. Which Claude Code / Codex CLI versions are currently installed,
and report a concise pass/fix checklist.
```

---

<img src="docs/assets/sec-03-isolation.svg" width="100%" alt="" />

## Isolation Boundary & What It Isn't

Baryframe's micro-VM is an **engineering design boundary for agent tool execution, not a formal or hard security guarantee** against hostile hypervisor/QEMU escapes.

### What a Worker VM Can and Cannot Touch (Default Isolated Mode)

| Resource | Inside Worker VM (Default) | How It Is Enforced |
| :--- | :--- | :--- |
| **Project workspace (`/data/project`)** | **Read / Write** | Dedicated per-project `raw` sparse `ext4` image on NTFS; staged import in, human-reviewed export out. |
| **Evidence mounts (`/evidence/NAME/files`)** | **Read-Only** | Separate `ext4` block image attached read-only to QEMU; guest writes fail at the filesystem/block layer. |
| **Host Windows filesystem (`C:\`, `%USERPROFILE%`)** | **Cannot touch** | No `/mnt/c`, no VirtFS/9p, no SMB/live host folder sharing mounted into the guest. |
| **External network / internet** | **Off by default** | QEMU guest networking disabled unless you explicitly enable egress for a specific project. |
| **Provider API keys & CLI OAuth tokens** | **Cannot touch** | Model turns and provider auth stay on the Windows host; credentials are never copied into the guest VM. |
| **Unconfirmed mid-crash shell commands** | **Not auto-replayed** | Exclusive `desktop.lock` + `sync_all()` pre-dispatch ledger marks interrupted turns aborted rather than silently re-running them. |

### Host Responsibilities & Known Alpha Trade-Offs

* **Opt-in CLI local-repo mode is NOT isolated:** The CLI includes an explicit local-repo mode you have to choose on purpose; commands in that mode run directly on your host OS without VM isolation. 
* **Cloud model providers still receive turn data:** When you connect a cloud provider (Claude Code, Codex, Anthropic, OpenAI, Gemini, or AWS Bedrock), prompt context and tool outputs sent in that turn travel to your chosen provider under their terms.
* **Lean default guest image:** The base Linux VM includes `bash`, `python3`, `git`, and standard coreutils—not Node.js, Rust/Cargo, or heavy C++ toolchains—so compiled projects either use an optional toolchain guest image or pull dependencies when project networking is explicitly enabled.
* **Strict CLI version allowlist:** When routing through installed **Claude Code** or **Codex** CLIs, Baryframe pins exact tested CLI versions (the current alpha recognizes Claude Code 2.1.354 and Codex 0.180.0-alpha.5 / 0.180.0-alpha.5.1; see release notes) and refuses untested newer versions rather than risking silent flag or stream-framing drift. Direct API and AWS Bedrock routes do not depend on local CLI versions. *(Note: the ~200-token base prefix refers strictly to Baryframe's own harness prompt; routing through third-party CLIs still carries that client's own base context.)*
* **Provider Terms of Service:** When routing through official local CLIs (Claude Code, Codex), Baryframe invokes your locally installed, unmodified official CLI binary where that client manages its own authentication—Baryframe never extracts, proxies, or spoofs OAuth tokens, and applies deterministic wrapper filtering on return paths.

---

<img src="docs/assets/sec-04-comparison.svg" width="100%" alt="" />

## How It Compares

*Capability comparison only — not performance evidence. Versions checked 2027-01-01: Baryframe alpha-2026-12-24-codex-compat (Project Managers private beta / next alpha), T3 Code v0.1.18 (stable), Festival v0.3.48, Pi v1.12.0, Docker Desktop 4.103.0 (WSL 2 backend). Capabilities reflect default public configurations of those versions and can vary by configuration; check each project for current behavior.*

| Dimension | Baryframe (alpha 2026-12-24) | T3 Code v0.1.18 | Festival v0.3.48 | Pi v1.12.0 | Docker Desktop 4.103.0 / WSL2 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Primary Layer** | Isolated multi-model orchestration runtime (native GUI + CLI) | Multi-CLI GUI & web/phone approval server | File/Git planning, workflow & gate templates (`fest`/`camp`) | Minimal terminal coding harness | Raw container daemon / Linux VM subsystem |
| **Default Tool Execution Boundary** | Per-project WHPX/QEMU Linux micro-VM (no host mounts, net off by default) | Host OS shell & filesystem via installed CLIs | Host agent's own execution environment | Host OS (*"no permission system—containerize yourself"*) | Shared daemon or default `/mnt/c` host drive mounts + shared net |
| **Background & Multi-Project Autonomy** | Parallel VMs; scheduled SHA-256 digest-held Managers (`[HELD]` on drift) in private beta / next alpha | Interactive threads + remote approvals | `fest next` loop + configured CLI review gates | Single-agent loop / user extensions | Manual scripting |
| **Evidence & Crash Discipline** | Read-only `ext4` evidence disks + `sync_all()` pre-dispatch JSONL ledger | Git worktrees / diffs + thread logs | Markdown specs, plans & evidence records in Git | Session JSONL transcripts | Ephemeral container logs / manual volumes |
| **Windows 11 Home Out-of-the-Box** | **Yes** (bundled QEMU over native WHPX) | Yes (runs directly on host) | Via host shell / WSL | Yes (runs directly on host) | Requires WSL2 / Docker Desktop daemon setup |
| **License** | **PolyForm Noncommercial 1.0.0** (free noncommercial; not OSI OSS) | MIT | Apache-2.0 (CLI) | MIT | Apache-2.0 / proprietary Desktop terms |

### Benchmarks Status

Early benchmark numbers in this repo are exploratory and not a matched-settings comparison (different effort levels and run counts). Matched-effort reruns are planned; full logs, exact harness settings, and failures alongside passes will go in `docs/benchmarks.md`. Existing trial data lives in [`benchmarks/`](benchmarks/).

---

<img src="docs/assets/sec-05-faq.svg" width="100%" alt="" />

## Skeptic FAQ

<details>
<summary><strong>Is Baryframe open source?</strong></summary>
<br />
No. Original Baryframe software is licensed under the <a href="https://polyformproject.org/licenses/noncommercial/1.0.0">PolyForm Noncommercial License 1.0.0</a>, which is free for personal, academic, research, and other qualifying noncommercial use, and requires separate written permission for commercial use. The exact alpha application and installer source is public in this repository, and release binaries are distributed alongside it; bundled open-source and GPL VM runtime components (such as QEMU and Linux guest components) retain their own licenses and corresponding-source notices in each release.
</details>

<details>
<summary><strong>Why isn't the Windows alpha installer code-signed yet?</strong></summary>
<br />
Alpha infrastructure spend was kept at $0 while validating clean-machine WHPX setup across external Windows 11 systems, and PolyForm Noncommercial does not qualify for OSI-only free signing foundations. Authenticode signing is planned for a later release; until signed installers land, verify downloads against <code>RELEASE-SHA256SUMS.txt</code> (which proves file integrity from the GitHub release, not CA-verified publisher identity)—or wait for signed releases if your policy requires Authenticode.
</details>

<details>
<summary><strong>If I route through Claude Code, how does Baryframe reduce token burn and mid-session drift?</strong></summary>
<br />
Baryframe does not strip Claude Code's own internal client prompt when routing through it. The reduction in churn comes from the loop architecture: one deterministic Linux shell tool instead of sprawling multi-tool retries, high prompt-cache hit rates, and mid-turn compaction with owner-pinned briefs (plus optional session-written compaction summaries) so stale stdout doesn't snowball across 50+ steps. You can also bypass local CLIs completely via direct API keys or AWS Bedrock.
</details>

<details>
<summary><strong>What happens if QEMU, SSH, or my PC crashes mid-command?</strong></summary>
<br />
Before dispatching any turn or shell action, Baryframe acquires an exclusive byte-range lock (<code>desktop.lock</code>) and flushes + <code>sync_all()</code>s the pending turn state to the JSONL ledger. If transport drops or the host crashes before a confirmed terminal status returns, recovery records an aborted error block and requires a fresh checkpoint—it never blindly replays an unconfirmed shell command. Unknown or torn ledger frames fail closed rather than silently truncating history.
</details>

---

<img src="docs/assets/sec-06-roadmap-governance.svg" width="100%" alt="" />

## Roadmap & Governance

* **In flight for Next Alpha:** Workstation UI pass (pinned project tabs, collapsible right inspector, full 64-char SHA-256 manager modal), scheduled Project Managers moving from private beta toward public availability, Authenticode-signed Windows installer, Linux host build, and VS Code companion surface.
* **Post-Alpha:** macOS groundwork.
* **Documentation & Policies:**
  * [**Project Wiki**](https://github.com/Barycentric-Solutions/Baryframe/wiki)
  * [`SECURITY.md`](SECURITY.md) — Boundary scope & vulnerability disclosure
  * [`CONTRIBUTING.md`](CONTRIBUTING.md) — Repro-first issue guide & PR policy
  * [`SUPPORT.md`](SUPPORT.md) — Windows WHPX / OpenSSH troubleshooting
  * [`CHANGELOG.md`](CHANGELOG.md) — Release highlights, fixes & pinned CLI versions
  * [`DESIGN.md`](DESIGN.md) — Barycentric Solutions design tokens & repo/UI aesthetic contract
  * [`AGENTS.md`](AGENTS.md) — Read-only host preflight & safety invariants for AI coding agents

---

## Reproducing the Released Alpha

`SOURCE-PACKAGE-SHA256SUMS.txt` pins the exact source-publication snapshot for the December 24, 2026 alpha, including the README as it existed then. Current `main` moves ahead of that snapshot and will not match the old manifest. For reproduction or hash verification, check out the immutable release tag [`alpha-2026-12-24-codex-compat`](https://github.com/Barycentric-Solutions/Baryframe/releases/tag/alpha-2026-12-24-codex-compat) and follow the [build instructions](docs/BUILD.md) as of that tag.

---

## License & Notices

**Baryframe — PolyForm Noncommercial License 1.0.0**

Required Notice: `Copyright (c) 2026 Clinton Hill-Holeman (Barycentric Solutions). https://github.com/Barycentric-Solutions/Baryframe`

Original Baryframe software distributed under this notice is licensed under the unmodified **PolyForm Noncommercial License 1.0.0**. Complete authoritative terms: <https://polyformproject.org/licenses/noncommercial/1.0.0>. Commercial use outside the license's permitted purposes requires separate written permission from the copyright holder. Third-party and GPL runtime components bundled with installers retain their own licenses and corresponding-source notices; these terms do not replace or restrict those separate rights.

---

<p align="center"><img src="docs/assets/footer-colophon.svg" width="100%" alt="Barycentric Solutions · Baryframe" /></p>

<sub>If Baryframe's approach to isolated multi-model orchestration is useful to your workflow, starring the repository on GitHub helps other systems-minded builders find the alpha.</sub>
