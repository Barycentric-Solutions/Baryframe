# Contributing to Baryframe

Thank you for testing Baryframe during the Windows alpha. Setup failures, WHPX/OpenSSH edge cases, compaction regressions, and isolation boundary critiques on machines outside our test bench are the highest-leverage contributions right now.

## License & Pull Request Policy (Closed-PR Posture)

Original Baryframe software is licensed under the [**PolyForm Noncommercial License 1.0.0**](https://polyformproject.org/licenses/noncommercial/1.0.0) (source-available / free for noncommercial use; **not** an OSI-approved open-source license), the exact alpha application and installer source is public in this repository, and release binaries are distributed alongside separate open-source/GPL VM runtime notices and corresponding-source pointers.

Because Baryframe is not OSI open source and we do not operate an external Contributor License Agreement (CLA) during alpha:

* **External code Pull Requests are closed by default.** Please do not spend hours writing an unsolicited code PR before asking—open an **Issue** or **Discussion** first.
* **Documentation typos & small fixture repros:** If you spot a broken link, typo, or want to share a self-contained reproduction script, drop it into an Issue and we will fold it in directly with credit in `CHANGELOG.md`.

## How to File a High-Signal Bug Report

Before filing, strip out all **API keys, AWS profiles, private repository names, and personal file paths**. Always test with disposable synthetic fixtures rather than irreplaceable live workspaces.

Include the following five items in your GitHub Issue:

1. **Baryframe Build & Hash:** Release tag (e.g., `alpha-2026-12-24-codex-compat`) and the `Get-FileHash -Algorithm SHA256` output of your installer/binary.
2. **Windows Environment:** Exact Windows edition and build from `winver` (e.g., *Windows 11 Home 24H2, Build 26100.xxxx, x64*), total host RAM, and CPU vendor (Intel / AMD).
3. **Virtualization & SSH Readiness:** Output of these read-only PowerShell checks:
   ```powershell
   Get-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform
   bcdedit /enum "{current}" | Select-String "hypervisorlaunchtype"
   where.exe ssh
   ```
4. **Provider Route & Pinned CLI Version (if applicable):** Whether the turn used direct API, AWS Bedrock, Claude Code (`claude --version`), or Codex (`codex --version`).
5. **Exact Steps & Verbatim Error:** Minimal 1–2–3 steps from launch to failure, plus the exact error banner, settings console `status` output, or refusal message.

## What Feedback Is Most Valuable Right Now

* **Clean-machine install & WHPX boot failures** (especially on Windows 11 Home laptops or machines that previously ran VirtualBox, VMware, or Android emulators).
* **Long-session compaction & pinned-brief fidelity** (30–90+ step loops: did self-written compaction summaries preserve task invariants, or did the model drift?).
* **Scheduled Project Manager & `[HELD]` UX** (digest preview clarity, timer wake behavior, and worker delegation ergonomics).
* **Sparse `ext4` disk growth on NTFS** across long-lived projects.
