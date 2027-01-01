# AGENTS.md — Baryframe Host Agent Guidelines

This file defines strict boundaries for AI coding agents (Claude Code, Codex, OpenCode, Cline, Cursor, ChatGPT Dot, etc.) operating inside or alongside a Baryframe checkout or user workstation.

## Non-Negotiable Safety Rules for Host Agents

1. **Never download or execute unsigned installers automatically.** A human user must download Baryframe release artifacts from official GitHub Releases, verify `Get-FileHash -Algorithm SHA256` against `RELEASE-SHA256SUMS.txt`, and run the installer themselves.
2. **Never mutate live Baryframe profiles, ledgers, or scheduled managers.** Do not read, edit, unlock, or delete files inside the user's live Baryframe `%LOCALAPPDATA%` / `%APPDATA%` profile directories, `desktop.lock`, `*.jsonl` turn ledgers, credential stores, or raw `ext4` disk images.
3. **Never weaken isolation silently.** If a user asks to run an isolated workload in Baryframe and prerequisites (`WHPX`, `ssh.exe`, or `baryframe`) are missing, **stop and report the exact missing prerequisite**. Never silently fall back to running risky workload commands directly in host PowerShell/cmd or enabling unisolated local-repo mode without explicit human instruction.
4. **Do not invent unshipped CLI flags.** Only invoke commands verified by the installed binary's help output. Scheduled Project Managers are private beta / next alpha; do not present them as public-alpha features.

## Read-Only Windows Host Preflight Procedure

When a human asks you to verify whether their Windows machine is ready to run Baryframe after installation, execute **only** these non-destructive checks and summarize the result:

1. **OS & Architecture:** Confirm 64-bit Windows 11 (`[Environment]::OSVersion.Version` and `$env:PROCESSOR_ARCHITECTURE -eq 'AMD64'`). Note that Windows 11 **Home** is supported via WHPX; Windows 10 x64 is unverified.
2. **Windows Hypervisor Platform (`WHPX`):**
   * Check `Get-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform` (if permissions restrict querying optional features without elevation, report that an elevated check is needed rather than guessing).
   * Flag `EnablePending` explicitly—a full Windows reboot is required before QEMU/WHPX can launch a micro-VM.
   * Check `bcdedit /enum "{current}"` (if readable) to confirm `hypervisorlaunchtype` is not set to `Off` by legacy VirtualBox or emulator settings.
3. **Loopback Transport (`OpenSSH`):** Confirm `where.exe ssh` resolves to Windows OpenSSH (`C:\Windows\System32\OpenSSH\ssh.exe` or equivalent).
4. **Installed Binary & Provider CLIs:**
   * Check for `baryframe-cli` in the install folder and run `baryframe-cli doctor` if present.
   * If `claude` or `codex` are on `PATH`, report `claude --version` / `codex --version` and remind the user to compare against the pinned version allowlist in `CHANGELOG.md` (or use direct API / AWS Bedrock keys if their CLI auto-updated past the pin).
