# Baryframe from the command line

> Alpha notes: this guide describes the intended command interface, drawn from the prior CLI checkpoint. Not every path has completed native acceptance on the integrated snapshot. The runtime-bundled alpha includes the application and provider-free VM runtime, but no provider binaries; see [README](README.md) for prerequisites.

> Local mode: prior confinement probes showed commands can capture your screen and read environment variables saved in your Windows account. Default VM mode is safer for untrusted work. See [local-mode limitations](docs/LOCAL-MODE.md).

`baryframe-cli.exe` is Baryframe without its window. It is the same engine, compiled from the same source, on the same data: projects,
sessions, models, settings, sealed keys, evidence, timers and private Linux VMs. What you begin here you can go on with in the window, and
the other way round.

| Read | For |
|---|---|
| this file | everyday use |
| [docs/LOCAL-MODE.md](docs/LOCAL-MODE.md) | letting a model work in a folder of this computer, and what that does and does not protect |
| [docs/FOR-PROGRAMS.md](docs/FOR-PROGRAMS.md) | JSON output, exit codes, `serve`, and use by other programs |
| [docs/COMMANDS.md](docs/COMMANDS.md) | every command, option, event and result field |
| [README.md](README.md) | runtime-bundled setup, prerequisites, verification and limitations |

`baryframe-cli help` lists the commands and `baryframe-cli help COMMAND` explains one.

## Existing-client compatibility

Use the installer’s optional [read-only compatibility check](docs/EXISTING-CLIENTS.md) before running any model. No provider client is installed, updated, downgraded or signed in by setup. Unsupported clients remain untouched.

## First steps

1. Install the two executables using the [setup guide](README.md). With the bundled verified runtime, keep `baryframe-cli.exe` beside `baryframe.exe`, `runtime` and `source`. It can also lie elsewhere if
   `BARYFRAME_HOME` or `--home` names that folder. The bundled runtime is checksum-verified; the included binaries are unsigned.
2. Look at what is ready:

   ```powershell
   baryframe-cli doctor
   ```

   It checks sign-ins, keys, the chosen model, the VM's files and Windows' hypervisor, and says what to do about what is missing. A VM needs the
   *Windows Hypervisor Platform* feature, the OpenSSH client of Windows, and a local NTFS drive with at least 2 GB free.
3. Choose a model, make a project, and ask:

   ```powershell
   baryframe-cli model list
   baryframe-cli model select claude/claude-opus-5-6
   baryframe-cli project create Site
   baryframe-cli run "Write a small web page about tides, and check it."
   ```

```text
Site · session 0a4358267652c342ce (new) · Opus 5.6 (Claude Code) · subscription
...
Continue with --session 0a4358267652c342ce
```

The reply goes to standard output and everything else to standard error, so `baryframe-cli run "..." > reply.md` holds just the reply. In a file
or a pipe there is only the last reply, and nothing if the turn failed.

## A turn

```powershell
baryframe-cli run "Fix the failing test."                      # a new session in the project you use
baryframe-cli run -c "Now add one for the empty case."         # -c goes on with the newest session
baryframe-cli run -s review "Look at it again."                # -s takes an ID, the start of one, or a name
git diff | baryframe-cli run "Review this change." -           # a dash adds what is piped in
baryframe-cli run --file task.md --output answer.md            # the prompt from a file, the reply also into one
baryframe-cli run -p Site -m codex/gpt-6-luna -e high "..."    # another project, model or effort
baryframe-cli run --dry-run "..."                              # check everything, show what would run, send nothing
```

- **The default VM mode is designed to start the VM only when a command needs it.** A text-only turn may need none.
- **256 replies of the model** are allowed in one turn. `--max-steps N` (up to 500) or the setting `max_steps` changes that. At the limit the turn
  pauses with exit code 5, and `run -c "Go on."` continues it. The window's own default is 64.
- **`--timeout 20m`** stops the turn after that time.
- **Ctrl-C stops the turn** and shuts the VM down cleanly. What was completed is kept in the session. A second Ctrl-C during that ends the program
  by force. From elsewhere, `baryframe-cli stop` does the same.
- **Nothing is repeated behind your back.** A turn that failed is not run again, and never moves to another model or provider. As in the window, a
  request on an API route that the provider turned away as busy (429, 500, 502, 503, 504, 529) is sent again to the same model, up to three times.

## Models, and what they cost

`model list` shows how each model is paid for: `subscription` (Claude Code and Codex with your own sign-in), `metered` (billed per use), `free` or
`custom` (a server of yours). It asks no provider for anything.

- **Name a model** as `provider/id`, by its label, or by a part that fits only one. If a name fits two routes, such as the subscription and the
  metered one of the same model, you get both and nothing runs.
- **`--subscription`**, or `BARYFRAME_SUBSCRIPTION=1` for good, refuses every model that is billed per use. A subagent of yours that is metered is left
  out then.
- **Without a chosen model nothing is sent.** A new profile makes no request until you name a model.
- **`model refresh`** asks the providers that are set up for their lists. It sends no prompt. `listed` means that a provider named the model, not that
  it was tried. In JSON, `answered` tells when this program last completed a turn with it.
- **A session keeps its model.** A timer keeps the one it was set for. If that cannot run, it says so instead of taking another.

Sign-ins and keys:

```powershell
baryframe-cli provider list                          # what is set up, and what each still needs
baryframe-cli provider login claude                  # opens Claude Code's own sign-in. codex and aws work too
baryframe-cli provider set anthropic                 # asks for the key without showing it
Get-Content key.txt | baryframe-cli provider set work --url https://models.example.com/v1 --format messages --model-id m1
```

Claude Code and Codex use the sign-in that they have already. This program reads no token of theirs and copies none. A key is sealed by Windows for your
account, as in the window, and belongs to its address. A key on a command line is refused, because other programs and the shell's history could see it.

## Where commands run

| | In the project's VM (the default) | In a folder of this computer (`--execution local`) |
|---|---|---|
| Runs | Bash in a small Linux VM of the project's own | Windows PowerShell 5.1 in the very folder you name |
| Reaches | the project's own disk, and evidence that you added | that folder. In `.git` it only reads. Windows and Program Files can be read |
| Network | none, unless you open it for the project | none, unless you say `--allow-network` for that run |
| Asks | no | before each command, unless you say `--approve confined` |
| Keeps apart | a computer of its own | permissions of Windows. That is less, see [LOCAL-MODE.md](docs/LOCAL-MODE.md) |

```powershell
baryframe-cli run -x local -C D:\site "Fix the failing test."                     # asks for each command
baryframe-cli run -x local -C D:\site --approve confined "Fix the failing test."  # lets Windows hold them to the folder
```

Neither is ever used in place of the other. A project belongs to one of them for good, its sessions remember it, and a command line that says something else
is refused. Every turn shows the mode, and for a folder its full path.

## Sessions

```powershell
baryframe-cli session list
baryframe-cli session show                    # the newest one, as Markdown. --last 3, --verbose
baryframe-cli session status                  # model, use, context, native conversation
baryframe-cli session new --name review       # a name stands for the ID from then on
baryframe-cli session compact                 # its model writes a summary that takes the place of the context
```

The native adapters are designed to resume the same conversation after restart. Check the native session state and provider readiness; this alpha does not establish uninterrupted continuity on every route. After a stop, or after a change of what the
project may reach, the engine begins another one and gives it the whole history. The numbers of a turn that was cut off are marked as partial.

## Files, evidence, archives

```powershell
baryframe-cli shell                                    # Bash in the VM. exit ends it
baryframe-cli shell "python3 -m unittest && git status --short" --timeout 20m
baryframe-cli shell python3 -c "print(6*7)"            # words stay as they are

baryframe-cli project import D:\site                   # a copy of a folder becomes a new project
baryframe-cli file list src
baryframe-cli file put notes.txt docs/                 # into the VM. Nothing is replaced without --replace
baryframe-cli file get dist .\result                   # and out of it

baryframe-cli evidence add logs D:\case\logs           # a sealed copy that the VM can read and never change
baryframe-cli evidence verify logs
baryframe-cli project export site.zip                  # an archive with a checksum for each file
baryframe-cli project verify site.zip                  # needs no VM and no project
```

- **What the compatible guest image is expected to contain:** a small Alpine Linux with Bash, Python 3.14, Git and the usual tools of a shell. There is no compiler and no Node in it. What else a project needs it can
  download into its own folder, once you open the web to it (`config set vm_egress web`).
- **What does not go into a VM:** links, files with a second name, and what usually holds secrets or settings (`.env`, `.git`, `.ssh`, `.aws`, `.config`,
  `*.pem`, `*.key` and the like). A folder is copied without them, and you are told. Naming one of them is refused, because this program may be
  driven by an agent. This is stricter than the window.
- **An archive** holds the project's files, and only checksums of its sessions and evidence.
- **Throwing away** (`project trash`, `trash purge`, `evidence remove`) asks for the exact name, or takes it with `--confirm NAME`. `trash restore` brings a
  project back.

## When it should be fast

A command by itself normally starts the project's VM and shuts it down again. If more are to come, keep the project open:

```powershell
baryframe-cli keep Site                        # comes back at once
baryframe-cli shell python3 -m unittest        # tests; starts the VM if needed
baryframe-cli shell git diff                   # reuses the kept VM
baryframe-cli stop Site                        # or it ends after 10 minutes without a command, or --idle 1h
```

`keep` starts this same program in the background, without a window. It holds one project with its VM and the model's client, and every command line on that project
goes on in it by itself: same output, same exit codes, your own folder and `BARYFRAME_` variables. **`$env:BARYFRAME_KEEP = '10m'`** does it for you: the first
command on a project starts it.

- As long as a project is kept, the window cannot open, because it wants the data folder to itself. `baryframe-cli status` shows what is kept.
- One command runs at a time. Another one on the same project gets exit code 4, or waits with `--wait 5m`. Different projects run side by side.
- `chat`, `serve`, `timer run` and an interactive Bash take the project over. The keeper ends then.
- Only programs of your own Windows account can reach it, and commands of local mode cannot. It opens no network port. It refuses to run with administrator rights.
- Other environment variables, such as those for AWS, are those of the shell that started it.
- Some programs end everything that was started in them, OpenCode for one. The project then stays open only as long as they do, and you are told.
- A `--timeout` counts the VM's start too.

`baryframe-cli chat` keeps the project open while you talk. `baryframe-cli serve` does it for a program that sends its commands as JSON lines, see
[FOR-PROGRAMS.md](docs/FOR-PROGRAMS.md).

## Chat

```powershell
baryframe-cli chat            # or: chat -c, chat -s review, chat -x local -C D:\site
```

What you type goes to the model. `!git diff` runs a command yourself, where the model's commands run, and `!` alone opens Bash. `/new`, `/open SESSION`,
`/use MODEL`, `/effort high`, `/compact` and `/exit` belong to the chat, and every other command of this program works with a slash too: `/file get report.pdf`,
`/timer add 2h "Look again."`, `/help`. Tab completes. Pasted lines stay together, and so does what stands between two lines of `"""`. Ctrl-C stops a turn and the
chat goes on. Twice at the prompt ends it.

## Timers

```powershell
baryframe-cli timer add 2h "Check whether the build is green."
baryframe-cli timer add daily 07:30 "Summarize the new issues."
baryframe-cli timer list
baryframe-cli timer run            # runs what is due now
baryframe-cli timer run --watch    # stays, and runs each when it is due, until Ctrl-C
```

Timers are the window's own. They run when the window is open or when `timer run` is called: this program installs no service and no task. To have Windows do it,
you can make a scheduled task that runs `baryframe-cli timer run --subscription --quiet` every few minutes. A project may run 24 a day (`wake_runs`).

## Settings

```powershell
baryframe-cli config list          # those of the window, by name and value
baryframe-cli config get vm_egress # with an explanation
baryframe-cli config set vm_ram 4096
baryframe-cli config set vm_egress web -p Site
```

| Setting | Default | What it does |
|---|---|---|
| `vm_ram`, `vm_cpus` | 384, 2 | Memory in MiB (up to 8192) and processors (up to 16) of a VM |
| `vm_egress web` | off | Lets this project's VM reach public web sites. Anything in the VM can then send the project's data out |
| `shell_file_mb` | 16 | The largest file in MiB that one command may write |
| `shell_timeout` | 120 | Seconds a command of the model may run when it names no limit |

`baryframe-cli command LINE` gives the window's console a line, for the few things without a command of their own: `brief`, `pin`, `gh`, `workers`, mail between
sessions. A pull request, a push and a merge need the exact name or commit repeated in `--confirm`.

## Tab

```powershell
baryframe-cli completion | Out-String | Invoke-Expression
```

completes commands, options, projects, sessions, models, settings and values in this PowerShell window. Put the line in the file that `$PROFILE` names to have it
in every one. Where Windows refuses to run scripts (`Get-ExecutionPolicy` says `Restricted`, as on a new Windows), it does not read that file; type the line then.

## Exit codes

| Code | Status | Meaning |
|---|---|---|
| 0 | `completed` | It was done |
| 1 | `failed` | It began and did not succeed. What was completed is kept |
| 2 | `usage` | The command line is wrong, or names something that is not there. Nothing was done |
| 3 | `not_ready` | A model, a key, a sign-in or the like is missing. Nothing was done |
| 4 | `busy` | The window or another run has it. `--wait 5m` waits |
| 5 | `step_limit` | The turn paused at `--max-steps` |
| 6 | `timeout` | The turn was stopped at `--timeout` |
| 7 | `denied` | An approval was needed and not given |
| 130 | `stopped` | Ctrl-C, `stop`, or nobody read the output any more |

A command in `shell` that ends with another code than 0 gives 1. Its own code is in the message, and in the JSON result as `exit_code`.

## Beside the window

- **The data folder** is `data` in the Baryframe folder. One window, or any number of console runs on different projects, can have it at a time. Whoever comes second is told
  so and changes nothing. That goes for the installed Python app too: it uses the same lock.
- **Commands that only read** (`status`, the lists, `session show`) always work.
- **This program's own files** are in `data\.cli`, and projects of local mode in `data\.local-projects`. The window looks at neither.
- **To remove it**, archive or trash the projects of local mode first, which takes back the permissions they gave (see [LOCAL-MODE.md](docs/LOCAL-MODE.md)). Then delete
  the EXE, and those two folders if you like.

## Variables

| Variable | Does the same as |
|---|---|
| `BARYFRAME_HOME`, `BARYFRAME_DATA` | `--home`, `--data` |
| `BARYFRAME_PROJECT` | `--project`, where none is named |
| `BARYFRAME_SUBSCRIPTION=1` | `--subscription` on every command |
| `BARYFRAME_KEEP=10m` | `keep --idle 10m` with the first command on a project |
| `NO_COLOR` | no colors |
