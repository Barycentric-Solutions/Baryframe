# Support & Windows WHPX Troubleshooting

Need help getting Baryframe's Linux micro-VM running on Windows 11? Check the four most common setup blockers below before opening an issue.

## Where to Get Help

* **Setup questions, workflow recipes & UI feedback:** Open a thread in [**GitHub Discussions**](https://github.com/Barycentric-Solutions/Baryframe/discussions) or check the [**Project Wiki**](https://github.com/Barycentric-Solutions/Baryframe/wiki).
* **Reproducible install, VM boot, ledger, or crash bugs:** Open a [**GitHub Issue**](https://github.com/Barycentric-Solutions/Baryframe/issues) following [`CONTRIBUTING.md`](CONTRIBUTING.md).
* **Suspected isolation or SHA-256 digest bypass:** Follow [`SECURITY.md`](SECURITY.md) (do **not** post publicly).

---

## Top 4 Windows 11 Setup Fixes

First run `baryframe-cli doctor` in the install folder; it reports host readiness before you try a VM.

### 1. VM fails to start on Windows 11 Home or after enabling WHPX

Baryframe does **not** require Windows 11 Pro, Hyper-V Manager, Docker Desktop, or WSL2—it uses Microsoft's native **Windows Hypervisor Platform (`WHPX`)**. Two host states commonly block QEMU/WHPX startup:

* **Pending reboot (`EnablePending`):** Turning on *Windows Hypervisor Platform* in *Turn Windows features on or off* requires a full Windows restart before the hypervisor partition is active.
  ```powershell
  # Run in an elevated PowerShell to verify state equals 'Enabled' (not 'Disabled' or 'EnablePending')
  Get-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform
  ```
* **`hypervisorlaunchtype` set to `Off`:** Older VirtualBox, Android emulator, or gaming tweaks sometimes disable the Windows hypervisor in BCD even when the feature checkbox is checked.
  ```powershell
  # Check current value (should be 'Auto')
  bcdedit /enum "{current}" | Select-String "hypervisorlaunchtype"

  # If set to 'Off', restore in an Administrator PowerShell and reboot:
  bcdedit /set hypervisorlaunchtype auto
  ```

### 2. Missing Windows OpenSSH Client (`ssh.exe`)

Baryframe communicates with the per-project guest VM over loopback OpenSSH without live host filesystem mounts. Confirm `ssh.exe` is installed:

```powershell
where.exe ssh
```

If missing, enable **OpenSSH Client** under **Settings → System → Optional features → View features**.

### 3. Claude Code or Codex CLI Version Refused

To prevent silent flag or output-protocol breakage mid-turn, Baryframe enforces an explicit **version allowlist** when routing through locally installed **Claude Code** or **Codex** CLIs (newer untested versions are refused fail-closed).

* Check [`CHANGELOG.md`](CHANGELOG.md) or the latest GitHub Release notes for the exact CLI versions accepted by your build, **or**
* Connect via **AWS Bedrock** or a **direct API key**, which do not depend on local CLI versions.

### 4. Windows SmartScreen Prompt on Alpha Installer

Alpha builds are currently unsigned (`$0` alpha phase while Authenticode signing is planned). Compare `Get-FileHash .\Baryframe-Alpha-18e07277-MinimalRuntime-Setup.exe -Algorithm SHA256` against `RELEASE-SHA256SUMS.txt` on the official GitHub Release page. A matching SHA-256 proves file integrity, not publisher identity. Windows may show a SmartScreen unknown-publisher warning; do not run a file whose authenticity you cannot establish, do not disable SmartScreen or Defender, and do not treat bypassing the warning as a routine step. Wait for signed releases if your policy requires CA-backed Authenticode verification.
