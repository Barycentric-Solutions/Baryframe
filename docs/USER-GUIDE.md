# Baryframe user guide

Baryframe is a Windows harness for working with coding agents. You can run a model inside a project, give it files to work on, inspect its work, and continue the same session later. The desktop is the easiest way to start. The CLI is there when you want to automate work or use Baryframe from another coding agent.

## 1. Install Baryframe

Download the setup executable from the [Windows alpha Codex compatibility update](https://github.com/Barycentric-Solutions/Baryframe/releases/tag/alpha-2026-12-24-codex-compat). Windows 11 x64 has been tested; Windows 10 x64 is intended but not verified. ARM64 is not supported by this release.

For isolated Linux execution, enable hardware virtualization and **Windows Hypervisor Platform**, and install **OpenSSH Client** through Windows Optional Features if needed. Restart if Windows requests it. Use a private local NTFS folder, not a network share or a redirected folder.

This alpha is unsigned. To verify the installer, open PowerShell in the download folder and run:

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath .\Baryframe-Alpha-18e07277-MinimalRuntime-Setup.exe
```

Compare the value with the installer entry in the release's `RELEASE-SHA256SUMS.txt`. The checksum checks integrity, not publisher identity. Windows may show an unsigned/untrusted-publisher warning. If you cannot establish authenticity, do not run the installer or bypass security protections.

Run setup and select a new, empty installation folder. The desktop, CLI and Linux runtime are included. Setup does not install provider software, sign in to accounts, enable Windows features, or overwrite an existing installation. The optional existing-client check only examines clients you consent to checking.

Open `baryframe.exe` from the install folder. Keep `baryframe-cli.exe` and the bundled runtime together. See [Windows setup](SETUP_WINDOWS.md) for more details.

## 2. Connect your own model

Open **Models & keys**. Choose how you want to connect:

| Connection | What you need |
| --- | --- |
| Claude Code or Codex subscription | A compatible official client installed and signed in by you. |
| Anthropic, OpenAI, Gemini or other supported API | Your own API key for the provider. |
| AWS Bedrock | Your own AWS profile or applicable credentials, and access to the selected model. |
| Custom API endpoint or compatible local model | Your endpoint's URL, protocol, model ID and authentication if required. |

For an API-key connection, choose the provider, enter the key into the **API key** field, and select **Connect & list**. Select a model and click **Use model**. The model list is not a guarantee that a particular account can run every listed model. API calls may be charged to your own account; check the route and its costs first.

For subscription routes, use the client's own sign-in process. See [existing-client compatibility](EXISTING-CLIENTS.md) for supported versions. An unsupported client may be refused; do not downgrade or bypass safety checks solely to make it work. The installer does not include provider binaries. Baryframe does not silently switch a failed subscription turn to a paid API.

Keep secrets out of prompts, source folders and exported files. Enter keys through Baryframe's connection settings, not in a prompt. The CLI also supports an interactive key prompt (see below).

## 3. Start a project and run a task

- Choose **New project** in the sidebar and give it a name, or choose **Import folder…** to bring in a reviewed copy of project files. Start with a disposable project rather than important production data.
- Make sure the model and route you choose are the ones you intended. Enter a task, then click **Send**. For example: "Create a short Python program in this project that prints hello, run it and show me the result."
- A text-only turn may not need the VM. When commands are needed, the project's Linux VM starts on demand. See the command results in the chat. Click **Stop** to stop the running turn.
- Reopen the project and chat to continue. Use the plus button next to the chat controls for a separate conversation; choose an existing chat when you want to preserve its context.
- Inspect results before exporting anything. **Export project…** lets you take work out. Keep your original files backed up, review the changes, and only adopt the ones you want.

The **Shell** control allows a direct command in the project's guest; **Settings** contains execution, resource and model controls. The **Memory** control and transcript are useful for seeing what a session has retained. Read-only evidence can be added to a project, and scheduled tasks can be configured when you need them. Type `/help` for the desktop's available commands.

## 4. Understand where your work runs

The default project runs commands in a separate Linux VM. It sees project files and evidence you deliberately provide. Guest networking is restricted by default. A cloud model still receives the conversation and relevant tool results, so isolation is not a substitute for evaluating the provider's privacy and retention terms.

The CLI also supports explicit local-repo execution. Local mode runs commands against the actual Windows folder and is **not equivalent to VM isolation**. Prior tests found that local commands could capture the screen and read saved user environment variables. Use the VM for unfamiliar or untrusted work; see the [local-mode limitations](LOCAL-MODE.md).

The guest runtime includes basic Linux tools. The separate guest Project CLI tool image is not included. An installed host provider CLI is not automatically installed in the guest.

## 5. Try the CLI

Open PowerShell in your installation folder. Run a model-free smoke test first:

```powershell
.\baryframe-cli.exe doctor
.\baryframe-cli.exe project create InstallerTest
.\baryframe-cli.exe shell --project InstallerTest "uname -s"
```

The command should print `Linux`. A successful doctor check alone does not prove the VM runs.

To connect an API key without exposing it in command history, for example:

```powershell
.\baryframe-cli.exe provider set anthropic
.\baryframe-cli.exe model list
```

Enter the key only when prompted. Use `model select` to choose a model from your own list. For a subscription-only test after configuring a compatible client and choosing its subscription model:

```powershell
.\baryframe-cli.exe run --subscription --project InstallerTest "Create hello.txt and show its contents."
```

To continue explicitly, use the session ID printed by the run. To learn the rest of the commands:

```powershell
.\baryframe-cli.exe help
.\baryframe-cli.exe help run
```

Read the [full CLI guide](../README-CLI.md), [command reference](COMMANDS.md), and [programmatic interface](FOR-PROGRAMS.md).

## 6. Use Baryframe from another agent

Baryframe also includes an optional [Agent Skill](integration/skills/baryframe/SKILL.md) and integration examples for Claude Code, Codex and other agents. The skill describes how to delegate a task, check its results, resume a session and retrieve files. Review the [integration guide](integration/README.md) before copying the skill into your agent. Nothing is installed automatically; keep your agent's own approval and sandbox policies enabled.

## 7. Get help

If setup works but a model refuses to run, check the connection, chosen route, and client version. If the guest does not start, check the Windows features, virtualization and `doctor`. If an unsupported protocol or provider version is refused, report it rather than weakening safeguards.

This is an alpha intended for trusted single-user Windows systems. Enable the optional Git relay only for repositories and hosts you trust. The installer, desktop, CLI and isolated VM workflow have been tested, but not every Windows configuration or live provider/account combination has. [Report issues on GitHub](https://github.com/Barycentric-Solutions/Baryframe/issues/new). Include your Windows version, Baryframe version, reproduction steps and the exact error, without credentials or private project data.

The [release page](https://github.com/Barycentric-Solutions/Baryframe/releases/tag/alpha-2026-12-23-r9) contains the technical release notes, third-party runtime source archive and verification files. The exact released alpha application and installer source is available in the repository; see [Build Baryframe from source](BUILD.md).