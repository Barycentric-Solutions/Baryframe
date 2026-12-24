# Minimal provider-free runtime setup

This alpha includes exact 12-file minimal runtime: QEMU upstream 11.1.0 Windows x64 executable independently crosslinked with WHPX, q35 and static libslirp; six exact non-system DLLs; three source-matched firmware files; Alpine Linux kernel and provider-free initramfs. All are checksum-pinned by docs/runtime-pins.sha256. No prior user's files, provider clients or CLI guest tool image. The original alpha source is published separately in this repository. QEMU not the third-party 113-file vendor bundle. No extra runtime download/import is needed.

Windows 11 x64 tested application/installer; Windows 10 x64 intended but unverified; no ARM64 claim. Hardware virtualization enabled, Windows Hypervisor Platform and OpenSSH Client required; local NTFS folder. Configure Windows features yourself, setup does not alter system settings, install provider clients or start the VM. Use recognized official already installed compatible clients only after your own consent.

For a model-free test, use a fresh project: baryframe-cli project create Test then baryframe-cli shell --project Test "uname -s"; expected Linux and clean shutdown. Doctor reports prerequisites, not native VM acceptance. The exact runtime passed a model-free Windows 11 native Linux shell, clean shutdown and project reopen. See SETUP_WINDOWS.md and EXISTING-CLIENTS.md. Project CLI tool image (cli.sqfs) is separately provisioned and excluded.

The matching third-party corresponding-source companion accompanies the release; see ../LICENSES/runtime/SOURCE-STATUS.md. No automatic update or overwrite. Back up your prior projects and use a fresh install folder.
