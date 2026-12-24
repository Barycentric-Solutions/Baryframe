# Build Baryframe Windows alpha from source

This is the December 24, 2026 Codex compatibility update to the original December 23 Windows alpha, plus the installer bootstrap and packaging recipe. It is source-available under [PolyForm Noncommercial 1.0.0](../LICENSE), not an OSI-approved open-source license. Third-party components retain their own terms.

The 113 application files (Cargo.toml, Cargo.lock, src/) are the exact shipped hotfix source archive, SHA-256 18e07277663c61e18fd8b1a3743b2e55d4503e6a511755df25adde52b470c272. Only src/codex_native.rs differs from R9. [SOURCE-SHA256SUMS.txt](../SOURCE-SHA256SUMS.txt) pins each original file. The separate [SOURCE-PACKAGE-SHA256SUMS.txt](../SOURCE-PACKAGE-SHA256SUMS.txt) covers the full source publication snapshot, including the installer and documentation (excluding the manifest itself). The two R9 executables were freshly rebuilt on December 24 with a new Cargo target directory and the exact pinned Ubuntu toolchain; both hashes matched the published R9 binaries. The hotfix was built from its exact pinned source and toolchain; a separate matching hotfix rebuild is not claimed. Other compilers, operating systems or installation packages may produce different bytes.

## 1. Build the desktop and CLI

The verified build platform is Ubuntu 24.04 x86_64, Rust/Cargo 1.87.0, GNU Windows x64 target and MinGW-w64 POSIX GCC 13.2.0. Development on Ubuntu is separate from the Windows-only app runtime. You can use a Linux development machine or VM. You do not need a provider account, API key, or Windows runtime to compile.

Install the following toolchain through its official channels. The exact build used Ubuntu Noble packages listed with hashes in [BUILD-TOOLCHAIN-PINS.txt](BUILD-TOOLCHAIN-PINS.txt). Use these versions for a hash-matching attempt, not an arbitrary updated linker. On Ubuntu Noble the compiler can be installed from the authenticated distro package sources; if the pinned releases are unavailable, use an authentic archive/snapshot and check the hashes rather than obtaining packages from an unknown mirror.

~~~bash
sudo apt-get install gcc-mingw-w64-x86-64-posix=13.2.0-6ubuntu1+26.1 \
  gcc-mingw-w64-x86-64-posix-runtime=13.2.0-6ubuntu1+26.1 \
  gcc-mingw-w64-base=13.2.0-6ubuntu1+26.1 \
  binutils-mingw-w64-x86-64=2.41.90.20240122-1ubuntu1+11.4 \
  mingw-w64-x86-64-dev=11.0.1-3build1 mingw-w64-common=11.0.1-3build1
rustup toolchain install 1.87.0
rustup target add --toolchain 1.87.0 x86_64-pc-windows-gnu
~~~

From the repository checkout or extracted source bundle, verify the exact source and use a fresh directory to avoid stale Cargo outputs. Vendoring downloads the exact lockfile dependencies once; subsequent compilation is offline. The original build used versioned vendor directories, fixed Rust target flags, and path remapping to avoid embedding private build paths.

~~~bash
set -eu
REPO="$PWD"
sha256sum -c SOURCE-SHA256SUMS.txt
WORK="$(mktemp -d)"
SOURCE_ID=18e07277663c61e18fd8b1a3743b2e55d4503e6a511755df25adde52b470c272
mkdir -p "$WORK/builds/$SOURCE_ID" "$WORK/cargo" "$WORK/tmp"
cp -a Cargo.toml Cargo.lock src "$WORK/builds/$SOURCE_ID/"
cd "$WORK/builds/$SOURCE_ID"
VENDOR="$(mktemp -d)"
# Use the normal Cargo home only for obtaining the locked crate sources.
cargo +1.87.0 vendor --locked --versioned-dirs "$VENDOR" > "$WORK/cargo/config.toml"
# Match the source replacement label used by the release build.
sed -i 's/vendored-sources/pinned/g' "$WORK/cargo/config.toml"
export CARGO_HOME="$WORK/cargo"
export CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 CARGO_TERM_COLOR=never TMPDIR="$WORK/tmp"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="$(command -v x86_64-w64-mingw32-gcc-posix)"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-C link-arg=-Wl,--no-insert-timestamp --remap-path-prefix=$VENDOR=crates --remap-path-prefix=$WORK=build"
cargo +1.87.0 build --release --offline --locked --target x86_64-pc-windows-gnu \
  --target-dir "$WORK/target" --bin baryframe --bin baryframe-cli
cd "$WORK/target/x86_64-pc-windows-gnu/release"
sha256sum -c "$REPO/docs/ALPHA-BINARY-SHA256SUMS.txt"
~~~

If your hashes differ, do not claim equivalence with the distributed executables. Differences may be caused by toolchain or environment variations. Inspect the source, build logs, locked dependency checksums and actual binary imports. Use your own build if you prefer.

Baryframe is a Rust port of its author's own earlier Python harness, internally named FreeHand before the rename. The Cargo package name and legacy FreeHand identifiers are retained for historical compatibility; they do not refer to Microsoft Research's independently developed Freehand. The Python reference and port-generation harness are excluded from this snapshot. The shipped binary names are baryframe.exe and baryframe-cli.exe. The platform-specific desktop and CLI are Windows x64.

## 2. Run your own build without executing the distributed installer

The release installer also bundles a pinned, separately licensed 12-file guest runtime (QEMU, firmware, Alpine kernel/init and DLLs). The application itself does not require a provider client to boot a model-free VM.

You may obtain the runtime without executing the distributed setup EXE: it has an appended ZIP payload, readable by Python's zipfile module. Verify the exact installer SHA-256 against [the release](https://github.com/Barycentric-Solutions/Baryframe/releases/tag/alpha-2026-12-23-r9), then inspect/extract the verified archive into a new empty directory. The exact released installer was read as a ZIP without execution and all 214 payload files matched its included SHA-256 manifest. Do not extract an unverified archive or overwrite an existing installation. Preserve the runtime/ files, license notices and documentation.

On Windows PowerShell, with Python 3.12+ installed:

~~~powershell
$installer = 'C:\path\to\Baryframe-Alpha-18e07277-MinimalRuntime-Setup.exe'
$expected = '0c4df73f9553a1a47b24724b0744c5baf3f750bc23b1e04173c60241c2ea6a31'
if ((Get-FileHash -Algorithm SHA256 -LiteralPath $installer).Hash.ToLower() -ne $expected) { throw 'Installer hash mismatch' }
$dest = Join-Path $env:LOCALAPPDATA 'Baryframe-Alpha-SourceBuild'
if (Test-Path -LiteralPath $dest) { throw 'Choose a new empty directory' }
python -m zipfile -e $installer $dest
# Replace both app executables with the ones you built, not the runtime files.
Copy-Item -LiteralPath 'C:\path\to\your\baryframe.exe','C:\path\to\your\baryframe-cli.exe' -Destination $dest -Force
~~~

A checksum verifies integrity relative to the published digest, not publisher identity. Verify the runtime against [runtime-pins.sha256](runtime-pins.sha256) and use the [corresponding source companion](https://github.com/Barycentric-Solutions/Baryframe/releases/tag/alpha-2026-12-23-r9) to inspect or rebuild third-party components independently. The runtime source is separate from the Rust source. See [RUNTIME-SETUP.md](RUNTIME-SETUP.md), [SETUP_WINDOWS.md](SETUP_WINDOWS.md) and [USER-GUIDE.md](USER-GUIDE.md) for Windows prerequisites. Do not disable Windows security protections.

The existing Windows release passed the model-free VM shell smoke: create a disposable project and run uname -s through the CLI. Expect Linux. Use a fresh data directory and see the CLI guide.

## 3. Inspect or rebuild the installer

[installer/Setup.cs](../installer/Setup.cs) is the exact released C# bootstrap template; [installer/build_setup.py](../installer/build_setup.py) is the exact packaging script. It takes a complete release payload directory (including the 12 pinned runtime files, docs, license notices, and both matching executable hashes), generates the payload manifest, embeds a ZIP, and compiles the Windows stub with the installed .NET Framework 4.x x64 C# compiler. Python 3.12+ is required. Use the release payload extracted above, or assemble the same file layout yourself; do not reuse user data. The build script writes into a fresh output parent containing no build-staging directory.

~~~powershell
python installer/build_setup.py 'C:\path\to\exact-payload-folder' 'C:\new-output\Baryframe-Alpha-Setup.exe'
~~~

The original installer is unsigned. A rebuilt installer is not automatically trusted or code-signed, and bit-for-bit installer reproduction across different C# compiler versions is not claimed. The bootstrap intentionally pins the two original application binary hashes; changing the binaries requires reviewing/updating those pins rather than weakening verification.

## Scope

The alpha source includes the desktop, CLI, provider adapters, guest-side helper assets, scrubbed real-client protocol recordings and synthetic fixtures, and installer source. It does not include development history, user data, credentials, provider client binaries, benchmark workspaces, unrelated private research or future runtime development. The separate guest Project CLIs tool image and its external source/cli_runner.py helper used by non-Claude Project CLI routes are not included in this alpha release; building the native app and CLI does not require them. Tests and proof claims have the limits stated in the release notes. Report security issues privately rather than including private data or exploit payloads in public issues.
