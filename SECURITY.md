# Security Policy

## Design Boundary vs. Hard Security Guarantee

Baryframe isolates default coding-agent builder turns inside per-project WHPX/QEMU Linux micro-VMs (`raw` sparse `ext4` workspaces, separate read-only `ext4` evidence disks, no live Windows host mounts, and guest networking disabled by default), backed by an append-only pre-dispatch synced JSONL ledger. SHA-256 digest-pinned scheduled Project Managers are in private beta / next alpha; manager-specific coverage below applies to that beta, not the current public alpha.

**Important:** During the current alpha series, this architecture is an **engineering design boundary for agent workflow isolation, not a hard security guarantee** against hostile hypervisor/QEMU escapes, side-channel attacks, or deliberately malicious guest payloads. Do not run untrusted adversarial malware inside Baryframe assuming nation-state or multi-tenant cloud sandbox guarantees.

## Supported Versions & Alpha Support Window

Only the **latest published alpha release** on [GitHub Releases](https://github.com/Barycentric-Solutions/Baryframe/releases) receives security fixes. Older alpha cuts are unsupported immediately upon a new release.

| Version | Supported | Installer Signing Status |
| :--- | :--- | :--- |
| Latest alpha (December 24, 2026 Codex compatibility update) | Yes | Unsigned (`RELEASE-SHA256SUMS.txt` integrity check; Authenticode signing planned) |
| Older alpha builds | No | Unsupported |

## In-Scope Security Reports

We treat violations of Baryframe's documented isolation and authority invariants as high-priority security bugs:

1. **Host Boundary Leaks (Default Isolated VM Mode):** Any path allowing a guest worker VM in default isolated mode to read or write host Windows files outside staged imports/exports, access host credentials, or reach external networks when `vm_egress = off`.
2. **Read-Only Evidence Mutation:** Any mechanism allowing a guest session or worker to modify a read-only `/evidence/NAME/files` `ext4` image or cause silent SHA-256 drift.
3. **Manager SHA-256 Digest Bypass (private beta / next alpha):** Any path allowing a scheduled Project Manager or delegated worker to execute after model, prompt, budget, worker, or file attachment edits without entering `[HELD]` and requiring fresh human re-authorization against the full 64-character SHA-256 digest.
4. **Silent Replay or Ledger Truncation:** Any crash, timeout, or transport failure path that silently replays an unconfirmed guest shell command or silently truncates corrupt/torn ledger frames instead of failing closed.
5. **Path Traversal / Reparse-Point Escapes on Import or Export:** Guest symlinks, Windows junctions/reparse points, or reserved Windows device names escaping staging or export directories.
6. **Bundled Runtime Tampering:** Installer or launcher execution proceeding with tampered bundled guest runtime files.

## Out of Scope / Expected Behavior by Design

* **Explicitly Opt-In Unisolated Modes:** Commands executed when a user deliberately selects the CLI's unisolated local-repo mode, or network traffic sent from a project VM after the user explicitly sets `vm_egress` to allow egress for that project (e.g. `config set vm_egress web`).
* **Authorized Cloud Model Traffic:** Prompts and tool outputs transmitted to the model provider (Anthropic, OpenAI, Google, AWS Bedrock, or locally signed-in Claude Code / Codex CLI) that the user explicitly configured for the session.
* **Windows SmartScreen Warnings on Unsigned Alpha Builds:** Expected until Authenticode signing lands; `RELEASE-SHA256SUMS.txt` verifies artifact integrity against the GitHub release, not CA-backed publisher identity.
* **Upstream QEMU / Linux Kernel / Provider CLI Vulnerabilities:** Unless uniquely exposed by Baryframe's configuration or outdated bundled runtime binaries.

## Reporting a Vulnerability Privately

**Please do not open a public GitHub Issue for suspected isolation escapes, path-traversal flaws, or digest bypasses.**

1. **Preferred — GitHub Private Vulnerability Reporting:** Use the [**Report a vulnerability**](https://github.com/Barycentric-Solutions/Baryframe/security/advisories/new) button under the repository's **Security** tab.
2. **What to include:**
   * Exact Baryframe version and installer SHA-256 hash
   * Windows 10/11 build number (`winver`) and WHPX/QEMU status
   * Minimal reproduction steps using a **disposable synthetic fixture** (never attach real API keys, credential blobs, or private project data)
   * Expected boundary behavior vs. observed behavior

We aim to acknowledge private reports within **72 hours** where possible and will coordinate disclosure and credit once a fix is verified on clean Windows test hardware.
