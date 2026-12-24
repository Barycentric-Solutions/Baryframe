# Check already installed provider clients

Setup does not download, install, update, downgrade, sign in to or bundle any provider client. It never copies credentials, account profiles or native session history. It does not send prompts or use a paid provider route.

## Optional check

After installation the installer asks whether to check clients that are already installed. No is the default. If you select Yes, it uses the exact installed Baryframe CLI provider-list command with a fresh temporary data directory and no saved connection/profile. It displays detected paths so you can confirm they are the official clients you recognize. Only a second affirmative answer permits read-only version probes and Baryframe doctor readiness checks. The temporary data directory is removed; the installed app and any existing user profile are unchanged. No raw provider account metadata is saved or displayed.

You can later run the same explicit check from PowerShell:

    .\Baryframe-Alpha-18e07277-MinimalRuntime-Setup.exe /check-clients "C:\YourApps\Baryframe-Alpha-18e07277" /confirm-existing-clients

The check returns 0 if both detected client versions match pinned versions and readiness metadata checks are available, 3 if any is absent, unverified or unsupported. It is informational, not an install failure. Retained console output may depend on the shell for a GUI-subsystem executable; the interactive installer shows the summary. Nothing is reinstalled or changed. Do not run an executable you do not recognize.

## Exact version pins for this release

- Claude Code: 2.1.354 or 2.1.337. Default detection prefers the official retained 2.1.354 copy under the current user's .local/share/claude/versions; otherwise the standard .local/bin/claude.exe. Readiness uses Baryframe's own version and Claude Code auth status (first-party claude.ai subscription metadata), not an authentication attempt.
- Codex: 0.179.0, 0.179.0-alpha.5.1, 0.180.0-alpha.5, or 0.180.0-alpha.5.1. The last version is the December 24 compatibility update: 501 schema files matched, focused Linux and Windows adapter tests passed, and a separate test-only synthetic no-tool first-party subscription turn completed (GPT-6 Luna); no live model turn is claimed on the exact shipped production binary. Default detection prefers the current installed official OpenAI.Codex package's app/resources/codex.exe, then the fixed current-user .local/bin/codex.exe and WindowsApps alias. The check reads its version; the doctor reports sign-in file presence only, not a native session handshake. A version outside the exact pins is unsupported even if newer or signed in (including untested later prereleases). Do not suppress the application's refusal or automatically downgrade. A separately verified adapter update is required for a different protocol version.
- An already installed official compatible alternative can be selected explicitly in Baryframe Settings using claude_exe or codex_exe, an absolute executable path. Setup does not write either override or search arbitrary directories. Verify the binary's publisher, path and version first. Use a fresh isolated profile for any test before applying it to existing work.
- The version probe does not establish binary authenticity by itself or live-provider compatibility. Use authentic official binaries already installed, not a stand-in, wrapper or untrusted download. No test prompt is sent.
- API and Bedrock routes, saved connection endpoints and OpenCode API connections do not need a bundled host provider binary. AWS CLI is only relevant for an owner-directed optional AWS sign-in. The separate guest Project CLI tool image is not supplied; host client detection does not provision guest clients.

These checks help identify missing or incompatible existing clients. They do not establish a functional VM; see [runtime setup](RUNTIME-SETUP.md) and [desktop setup](SETUP_WINDOWS.md). For a real account connection the owner determines authentication and billing; setup never performs it.
