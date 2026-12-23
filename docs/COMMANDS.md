# Commands of baryframe-cli 0.1.0

> Alpha notes: this guide describes the intended command interface, drawn from the prior CLI checkpoint. Not every path has completed native acceptance on the integrated snapshot. The minimal runtime-bundled alpha includes the application and provider-free VM runtime, but no provider binaries; see [README](../README.md) for prerequisites.

Command reference generated from the program’s own help at the preceding CLI checkpoint. `baryframe-cli help COMMAND` shows the same, and `help --json` gives it to a program.

A `?` after a field means that it is there only when it applies. Options may stand anywhere after the command, except behind the first word of a `shell` or `command` line.

| Command | What it does |
|---|---|
| [`run [PROMPT] [-]`](#run) | Give a model one prompt and wait for the end of its turn |
| [`chat [PROMPT]`](#chat) | Talk with a model at the console, one turn after another |
| [`serve`](#serve) | Run one command after another from standard input, for a program |
| [`keep [PROJECT]`](#keep) | Keep a project open in the background, so that every command on it goes on at once in the same VM |
| [`shell [COMMAND]...`](#shell) | Run a command where a project's commands run, without a model |
| [`project list`](#project-list) | List the projects |
| [`project create NAME`](#project-create) | Make a project with a private VM disk of its own |
| [`project import DIR [NAME]`](#project-import) | Copy a folder into a new project, which takes its name unless another is given |
| [`project export FILE`](#project-export) | Save a project's files as a ZIP archive and check each of them in it |
| [`project verify FILE`](#project-verify) | Check an exported archive: every file in it, and the checksum file beside it |
| [`project select PROJECT`](#project-select) | Use a project whenever none is named |
| [`project status [PROJECT]`](#project-status) | Show what a project holds, what its VM can reach, and who is using it |
| [`project rename PROJECT NAME`](#project-rename) | Give a project another name |
| [`project archive PROJECT`](#project-archive) | Put a project out of the way |
| [`project restore PROJECT`](#project-restore) | Take a project out of the archive |
| [`project trash PROJECT`](#project-trash) | Move a project to the trash, with its sessions, its VM's disk and its evidence |
| [`trash list`](#trash-list) | List the projects in the trash |
| [`trash restore PROJECT`](#trash-restore) | Bring a project back from the trash |
| [`trash purge PROJECT`](#trash-purge) | Delete a project in the trash for good |
| [`file list [PATH]`](#file-list) | List the files of a project, or those in one folder of it |
| [`file get PATH [DEST]`](#file-get) | Copy a file or a folder out of a project |
| [`file put SOURCE [DEST]`](#file-put) | Copy a file or a folder into a project |
| [`evidence list`](#evidence-list) | List a project's evidence: folders that its VM can read and never change |
| [`evidence add NAME DIR`](#evidence-add) | Copy a folder into a read-only disk image of its own |
| [`evidence remove NAME`](#evidence-remove) | Delete an evidence set from a project |
| [`evidence verify NAME`](#evidence-verify) | Check that an evidence set is as it was sealed: its image, its manifest, and in the VM every file |
| [`session list`](#session-list) | List a project's sessions, newest first |
| [`session status [SESSION]`](#session-status) | Show a session's model, use, context and native conversation |
| [`session new`](#session-new) | Make a session without giving it a prompt yet |
| [`session rename SESSION NAME`](#session-rename) | Give a session a name of one word, which stands for its ID from then on |
| [`session show [SESSION]`](#session-show) | Show what was said and done in a session, as Markdown |
| [`session compact [SESSION]`](#session-compact) | Replace a session's context with a summary of it, which its model writes now |
| [`timer list`](#timer-list) | List a project's timers: prompts that a session is given later, with nobody there |
| [`timer add WHEN... [PROMPT]`](#timer-add) | Give a session a prompt later, once or again and again |
| [`timer remove TIMER`](#timer-remove) | Remove a timer by its number, or all of a project |
| [`timer pause TIMER`](#timer-pause) | Keep a timer from running until it is resumed |
| [`timer resume TIMER`](#timer-resume) | Let a paused timer run again |
| [`timer run`](#timer-run) | Run the timers that are due, one after the other, each on the model it was set for |
| [`model list [TEXT]`](#model-list) | List the models that can be chosen, and how each is paid for |
| [`model select MODEL`](#model-select) | Use a model whenever none is named, here and in the window |
| [`model refresh [PROVIDER]`](#model-refresh) | Ask the providers that are set up for their lists of models |
| [`provider list`](#provider-list) | List the providers and your own connections, and what each still needs |
| [`provider set PROVIDER`](#provider-set) | Save the key of a provider, or a connection of your own |
| [`provider remove PROVIDER`](#provider-remove) | Delete the saved key of a provider, or a connection of your own with its key |
| [`provider login PROVIDER`](#provider-login) | Open the sign-in of claude, codex or aws |
| [`config list [TEXT]`](#config-list) | List the settings, which are the same ones as in the window |
| [`config get KEY`](#config-get) | Show a setting and explain it |
| [`config set KEY VALUE`](#config-set) | Change a setting, here and in the window |
| [`config reset KEY`](#config-reset) | Put a setting back to its default |
| [`doctor`](#doctor) | Check what a turn and its VM need on this computer |
| [`status`](#status) | Show what is running now, and the project and model used when none is named |
| [`command LINE...`](#command) | Give the window's console a line, for what no other command here covers |
| [`stop [PROJECT]`](#stop) | Stop the run that is using a project, as Ctrl-C does in its own console |
| [`completion [WORD]...`](#completion) | Make Tab complete the words of this program in PowerShell: commands, options, projects, sessions, models and settings |
| [`version`](#version) | Show the version of this program and of its JSON output |
| [`help [COMMAND] [VERB]`](#help) | Explain a command, or list them all |

## Options

| Option | Meaning |
|---|---|
| `-p`, `--project PROJECT` | The project: its ID, the start of its ID, or its name. |
| `-s`, `--session SESSION` | The session to continue: its ID or the start of it. Enough without --project. |
| `-c`, `--continue` | Continue the project's newest session. |
| `--create` | Make the project if none has the name given with --project. |
| `-x`, `--execution MODE` | Where commands run: vm, in a virtual machine of the project's own, or local, in a folder of this computer. |
| `-C`, `--workdir DIR` | With --execution local: the folder that commands run in. Each folder has a project of its own, made when it is first named. |
| `--tools LIST` | With --execution local: programs outside of Windows and Program Files that commands may use, such as python,node, or the folders they are in. none takes them back. |
| `--approve HOW` | With --execution local: ask, to be asked at the console before each command, or confined, to let them run because Windows holds them to the folder. |
| `--allow-network` | With --execution local: let commands reach the internet, in this run only. |
| `--unconfined` | With --execution local: run commands with all your rights, in this run only. Each one is asked for at the console. |
| `-m`, `--model MODEL` | The model: provider/id, its label, or a part of its name that fits only one. |
| `-e`, `--effort LEVEL` | How hard the model thinks: default, low, medium, high, xhigh or max, as far as the model has them. |
| `--max-steps N` | Pause the turn after this many model replies, from 1 to 500. The setting max_steps where it was changed, else 256. |
| `-t`, `--timeout TIME` | Stop after this long, such as 90s, 20m or 2h. |
| `--subscription` | Refuse every model that is billed per use. BARYFRAME_SUBSCRIPTION=1 does the same. |
| `-f`, `--file FILE` | Read the prompt, or the script, from a text file. |
| `-o`, `--output FILE` | Also write the final reply to this file. An existing file is replaced. |
| `--dry-run` | Check everything that can be checked without the provider, show what would run, and send nothing. |
| `--deltas` | With --json: also report the reply piece by piece, as text events. |
| `-v`, `--verbose` | Show the whole output of every command the model runs. |
| `-a`, `--all` | Include what is normally left out: archived projects, models not meant for chat, or the timers of other projects. |
| `--name NAME` | A name of one word for the session, which stands for its ID from then on. |
| `--last N` | Show only the last N turns. |
| `--confirm NAME` | The exact name of what is to go. Without it, a person at a console is asked for it. |
| `--url URL` | The address of an API, for custom and for a connection of your own. It usually ends in /v1. |
| `--format FORMAT` | The API that a connection of your own speaks: chat-completions, responses or messages. The first, unless another is given. |
| `--model-id ID` | The ID of a model, for an API that does not list its models. |
| `--region REGION` | The AWS region for Bedrock, such as us-east-1. |
| `--aws-profile NAME` | Sign in to AWS with this profile instead of a key. |
| `--no-key` | Do not ask for a key or read one: none is needed, or the saved one stays. |
| `--no-vm` | Check only the files on Windows, and start no VM. |
| `-r`, `--recursive` | Also list what is in the folders below, except in .git. |
| `--watch` | Stay, and run each timer when it is due, until Ctrl-C. |
| `--idle TIME` | Let a project go, with its VM, once it was not used for this long. Without it, keep waits 10 minutes, and serve and chat go by the setting idle_seconds. |
| `--foreground` | Do it here, until Ctrl-C, and not in a program in the background. |
| `--replace` | Replace a file that is there already. Without it, nothing is ever replaced. |
| `--json` | Write JSON Lines to standard output. The last line is always the result. *Every command has it.* |
| `-q`, `--quiet` | Show only the answer and what went wrong. With --json: write only the result line. *Every command has it.* |
| `-w`, `--wait TIME` | Wait this long for a project or data folder that is in use, instead of giving up at once. *Every command has it.* |
| `--home DIR` | The Baryframe folder, which holds data and runtime. BARYFRAME_HOME, else this program's folder. *Every command has it.* |
| `--data DIR` | The data folder, if it is not in the Baryframe folder. BARYFRAME_DATA does the same. *Every command has it.* |
| `-h`, `--help` | Explain a command. *Every command has it.* |
| `-V`, `--version` | Show the version. |

## run

`baryframe-cli run [PROMPT] [-]`

Give a model one prompt and wait for the end of its turn. A new session is started unless one is continued.

```text
The prompt is an argument, a --file, or standard input. A dash after the prompt adds standard input to it:
  git diff | baryframe-cli run "Review this change." -
The reply goes to standard output and progress to standard error. The VM starts only when the model runs a command.
Without --model, a session keeps the model it had, and a new one takes the model chosen with model select.

In a folder of this computer, instead of a VM:
  baryframe-cli run -x local -C D:\site "Fix the failing test."
The model's commands then run in PowerShell in that very folder. Windows holds them to it: they cannot reach your other
files, the network or this computer's services, and in .git they can only read. That is less than a VM keeps apart.
Each command is shown and asked for, unless --approve confined lets them run. Without a console nobody can be asked.
```

Options: `--project PROJECT`, `--session SESSION`, `--continue`, `--create`, `--execution MODE`, `--workdir DIR`, `--tools LIST`, `--approve HOW`, `--allow-network`, `--unconfined`, `--model MODEL`, `--effort LEVEL`, `--max-steps N`, `--timeout TIME`, `--subscription`, `--file FILE`, `--output FILE`, `--dry-run`, `--deltas`, `--verbose`

Result: `project?`, `project_name?`, `execution?`, `session?`, `model?`, `provider?`, `label?`, `billing?`, `effort?`, `text?`, `steps?`, `tool_calls?`, `tools_run?`, `handoffs?`, `turn_seconds?`, `usage?`, `session_usage?`, `context?`, `native_thread?`, `vm_started?`, `vm_clean?`, `dry_run?`, `new_session?`, `max_steps?`, `network?`, `evidence?`, `prompt_chars?`, `confined?`, `approval?`

## chat

`baryframe-cli chat [PROMPT]`

Talk with a model at the console, one turn after another. The project, its VM and the model's own program stay open between them.

```text
What you type goes to the model. Lines pasted together are one message, and so is what stands between two lines of """.
  !COMMAND          run a command yourself, where the model's commands run. The model is not told. ! alone opens Bash in the VM
  /new [PROJECT]    begin a new session, here or in another project. Options of chat may follow it, and /open too
  /open SESSION     go on with another session, by its name or the start of its ID
  /use MODEL        go on with another model
  /effort LEVEL     how hard it thinks: default, low, medium, high, xhigh or max
  /approve HOW      ask or confined, for commands in a folder of this computer
  /compact          replace the session's context with a summary that its model writes
  /exit             end the chat, as Ctrl-C twice does
Every other command of this program works too, on this project and this session: /session show, /file get report.pdf,
/timer add 2h "Look again.", /config set max_steps 100, /help file. So do the lines of the window's console, such as /brief and /gh.
Tab completes a command, an option, a name, a model or a path, or lists what there is.
Ctrl-C stops a turn. What it had done is kept, and the chat goes on.
```

Options: `--project PROJECT`, `--session SESSION`, `--continue`, `--create`, `--execution MODE`, `--workdir DIR`, `--tools LIST`, `--approve HOW`, `--allow-network`, `--unconfined`, `--model MODEL`, `--effort LEVEL`, `--max-steps N`, `--subscription`, `--verbose`, `--idle TIME`

Result: `session?`, `turns`

## serve

`baryframe-cli serve`

Run one command after another from standard input, for a program. The project, its VM and the model's own program stay open between them.

```text
Each line of the input is one command line: a JSON list of its words, or an object with more about it.
  ["run", "--project", "Site", "Fix the failing test."]
  {"id": 2, "args": ["shell", "python3 -m unittest"]}
  {"id": 3, "args": ["run", "--continue", "Review this change.", "-"], "stdin": "..."}
The answer to it is what --json writes for that command, up to its result line. Each line of it has the id, as request.
Requests are answered one after another, in their order. {"stop": 2} stops one at once, also while it waits, and
{"stop": true} the one at work.
The end of the input ends serve when every request has its answer. Ctrl-C stops what is at work, and then serve.

The project of a request stays open for the next one, which goes on in the same VM and with the same native client. No other
program can use it meanwhile, and the window cannot open. It is let go after --idle, when a request opens another project, and by
stop. vm_started tells whether a request started the VM. vm_clean is null while the VM goes on.
Nobody is there to be asked: what needs a confirmation needs --confirm, and commands on this computer --approve confined.
```

Options: `--idle TIME`

Result: `requests`

## keep

`baryframe-cli keep [PROJECT]`

Keep a project open in the background, so that every command on it goes on at once in the same VM.

```text
From then on that program does the commands on this project, each as if it ran by itself: the same output and exit code, and its
own folder, BARYFRAME variables and standard input. The VM starts with the first command that needs it and goes on for the next
ones, and so does the model's own program.
It ends when no command came for the time of --idle, by baryframe-cli stop, and when the project is archived or goes to the
trash. What cannot run in it takes the project over: chat, serve, timer run, and Bash as a session.
While it is at work, another command on this project is refused as busy, or waits for it with --wait. The window cannot open
as long as a project is kept. vm_clean is null while the VM goes on.
BARYFRAME_KEEP=10m does this by itself: the first command on a project with a VM then keeps it open for the next ones.
--foreground does it in this console, or under a program that looks after it, and tells of each command.
```

Options: `--project PROJECT`, `--idle TIME`, `--foreground`

Result: `project`, `project_name`, `execution`, `pid`, `idle_seconds`, `already`, `log`

## shell

`baryframe-cli shell [COMMAND]...`

Run a command where a project's commands run, without a model. What it writes comes as it is written.

```text
Bash runs it in /data/project, where the project's files are. The VM starts for it and shuts down after it. It is a small
Alpine Linux with Bash, Python 3, Git and the usual tools of a shell.
  baryframe-cli shell ls -la
  baryframe-cli shell "python3 -m unittest && git status --short" --timeout 20m
From the first word of the command on, everything belongs to it, so options of this program go before it. Only after a
whole command between quotes may they follow. In quotes, or from a --file, it can be any Bash script.
Without a command, standard input is the script. With one, standard input goes to the command. At a console without
either, a Bash session opens in the VM. It ends with exit.
A command that ends with another exit code than 0 has failed, and this program then ends with 1.
With --json, its output is in the result as text, up to 1 MiB of each kind. file get brings a file out byte for byte.
A project that works in a folder of this computer has no VM. Windows PowerShell 5.1 runs the command there, held to the
folder as a model's commands are, without standard input:
  baryframe-cli shell -x local -C D:\site npm test
```

Options: `--project PROJECT`, `--file FILE`, `--timeout TIME`, `--execution MODE`, `--workdir DIR`, `--tools LIST`, `--allow-network`

Result: `project`, `project_name`, `execution`, `exit_code`, `stdout`, `stderr`, `cut`, `seconds`, `vm_clean`, `confined?`

## project list

`baryframe-cli project list`

List the projects.

Options: `--all`

Result: `projects`

## project create

`baryframe-cli project create NAME`

Make a project with a private VM disk of its own. The first one is also selected.

```text
With --execution local --workdir DIR, its commands run in that folder of this computer instead, and nothing is copied.
```

Options: `--execution MODE`, `--workdir DIR`, `--tools LIST`

Result: `project`, `project_name`, `execution`, `selected`

## project import

`baryframe-cli project import DIR [NAME]`

Copy a folder into a new project, which takes its name unless another is given. The folder stays as it is.

```text
Left out are .git, folders of installed packages and build output, files that hold secrets, and links, as in the window.
What was left out is named afterwards, and with --json each has its reason: filtered, link, hardlink, protected, special
or unreadable. At most 1 GiB or 80,000 files are copied.
```

Result: `project`, `project_name`, `execution`, `selected`, `source`, `files`, `bytes`, `left_out`, `left_out_count`

## project export

`baryframe-cli project export FILE`

Save a project's files as a ZIP archive and check each of them in it.

```text
FILE.sha256 is written beside it with the SHA-256 of the archive. Neither ever replaces a file that is there.
The archive holds what is in /data/project, without links and without names that Windows cannot have. Of the sessions
and the evidence it holds only the SHA-256.
```

Options: `--project PROJECT`

Result: `project`, `project_name`, `execution`, `zip`, `zip_sha256`, `checksum_file`, `manifest_sha256`, `files`, `bytes`, `vm_clean`

## project verify

`baryframe-cli project verify FILE`

Check an exported archive: every file in it, and the checksum file beside it. No VM and no project is needed.

Result: `project`, `project_name`, `created`, `zip`, `zip_sha256`, `checksum_file`, `files`, `bytes`

## project select

`baryframe-cli project select PROJECT`

Use a project whenever none is named.

Result: `project`, `project_name`, `execution`, `selected`

## project status

`baryframe-cli project status [PROJECT]`

Show what a project holds, what its VM can reach, and who is using it.

```text
Use the optional positional project name/ID (for example, project status Test); --project is not accepted for this command. Otherwise status uses the selected/default project.
```

Result: `project`, `project_name`, `execution`, `selected`, `archived`, `sessions`, `session`, `updated`, `vm_disk`, `disk_bytes`, `network`, `evidence`, `timers`, `timers_paused`, `next_timer`, `path`, `evidence_error?`

## project rename

`baryframe-cli project rename PROJECT NAME`

Give a project another name. Its ID stays.

Result: `project`, `project_name`, `execution`, `previous_name`

## project archive

`baryframe-cli project archive PROJECT`

Put a project out of the way. Everything in it stays, and its timers are paused.

Result: `project`, `project_name`, `execution`, `archived`, `timers_paused`

## project restore

`baryframe-cli project restore PROJECT`

Take a project out of the archive.

```text
Its timers stay paused until baryframe-cli timer resume wakes them.
```

Result: `project`, `project_name`, `execution`, `archived`, `timers_paused`

## project trash

`baryframe-cli project trash PROJECT`

Move a project to the trash, with its sessions, its VM's disk and its evidence.

```text
baryframe-cli trash restore brings it back until trash purge deletes it.
```

Options: `--confirm NAME`

Result: `project`, `project_name`, `execution`, `sessions`, `vm_disk`, `evidence`, `disk_bytes`, `deleted_at`, `timers_paused`

## trash list

`baryframe-cli trash list`

List the projects in the trash.

Result: `trash`

## trash restore

`baryframe-cli trash restore PROJECT`

Bring a project back from the trash.

Result: `project`, `project_name`, `execution`, `archived`, `timers_paused`

## trash purge

`baryframe-cli trash purge PROJECT`

Delete a project in the trash for good. Nothing brings it back.

Options: `--confirm NAME`

Result: `project`, `project_name`, `execution`, `deleted_at`, `sessions`, `vm_disk`, `evidence`, `disk_bytes`

## file list

`baryframe-cli file list [PATH]`

List the files of a project, or those in one folder of it.

```text
Paths begin in the project's folder, /data/project: src/main.rs. The VM is started to look, and shut down after it.
At most 10,000 entries are listed.
```

Options: `--project PROJECT`, `--recursive`, `--timeout TIME`

Result: `project`, `project_name`, `execution`, `path`, `entries`, `cut`

## file get

`baryframe-cli file get PATH [DEST]`

Copy a file or a folder out of a project.

```text
It keeps its name and goes into the current folder, unless DEST says otherwise. A DEST that ends in a slash is a folder to
put it into, and so is one that is there already, for a file. Any other DEST is its new name.
  baryframe-cli file get report.pdf
  baryframe-cli file get src D:\copies\
Links, and names that Windows cannot have, are left out of a folder and named afterwards. At most 1 GiB or 80,000 files.
```

Options: `--project PROJECT`, `--replace`, `--timeout TIME`

Result: `project`, `project_name`, `execution`, `path`, `saved`, `kind`, `files`, `bytes`, `left_out`, `left_out_count`, `vm_clean`

## file put

`baryframe-cli file put SOURCE [DEST]`

Copy a file or a folder into a project.

```text
It keeps its name and goes into the project's folder, unless DEST says otherwise, as with file get.
  baryframe-cli file put notes.txt docs/
  baryframe-cli file put D:\site site
What can hold keys, going by its name, is never copied, and neither are links. Of a folder, .git, installed packages and
build output are left out too, as by project import. The result names all that was left out.
With --replace, a folder goes into the one that is there: files of the same name are replaced, the others stay.
```

Options: `--project PROJECT`, `--replace`, `--timeout TIME`

Result: `project`, `project_name`, `execution`, `source`, `path`, `kind`, `files`, `bytes`, `replaced`, `left_out`, `left_out_count`, `vm_clean`

## evidence list

`baryframe-cli evidence list`

List a project's evidence: folders that its VM can read and never change.

```text
The project is --project, else BARYFRAME_PROJECT, else the one chosen with project select, else the only one there is with a VM.
```

Options: `--project PROJECT`

Result: `project`, `project_name`, `execution`, `evidence`

## evidence add

`baryframe-cli evidence add NAME DIR`

Copy a folder into a read-only disk image of its own. The project's VM has it in /evidence/NAME/files.

```text
NAME is up to 16 lowercase letters, digits, dashes or underscores. A project holds up to 8 sets, each of up to 1 GiB or
80,000 files. Every session of the project is told of the set at its next turn. The folder stays as it is.
```

Options: `--project PROJECT`

Result: `project`, `project_name`, `execution`, `name`, `path`, `files`, `folders`, `bytes`, `image_bytes`, `manifest_sha256`, `image_sha256`, `source`, `created`, `left_out`, `left_out_count`

## evidence remove

`baryframe-cli evidence remove NAME`

Delete an evidence set from a project. The folder it came from is not touched.

Options: `--project PROJECT`, `--confirm NAME`

Result: `project`, `project_name`, `execution`, `name`, `source`

## evidence verify

`baryframe-cli evidence verify NAME`

Check that an evidence set is as it was sealed: its image, its manifest, and in the VM every file.

Options: `--project PROJECT`, `--no-vm`

Result: `project`, `project_name`, `execution`, `name`, `path`, `files`, `folders`, `bytes`, `image_bytes`, `manifest_sha256`, `image_sha256`, `source`, `created`, `checked_in_vm`

## session list

`baryframe-cli session list`

List a project's sessions, newest first.

```text
The project is --project, else BARYFRAME_PROJECT, else the one chosen with project select, else the only one there is with a VM.
```

Options: `--project PROJECT`

Result: `project`, `project_name`, `execution`, `sessions`

## session status

`baryframe-cli session status [SESSION]`

Show a session's model, use, context and native conversation. The newest one, unless another is named.

```text
The model is the one its next turn would take.
The project is --project, else BARYFRAME_PROJECT, else the one chosen with project select, else the only one there is with a VM.
```

Options: `--project PROJECT`

Result: `project`, `project_name`, `execution`, `session`, `name`, `title`, `model`, `provider`, `label`, `billing`, `last_turn`, `last_error`, `updated`, `turns`, `tools_run`, `handoffs`, `session_usage`, `context`, `native_thread`, `path`

## session new

`baryframe-cli session new`

Make a session without giving it a prompt yet. Nothing is sent.

```text
It keeps the model and the effort given here, whatever is chosen later.
```

Options: `--project PROJECT`, `--create`, `--execution MODE`, `--workdir DIR`, `--tools LIST`, `--model MODEL`, `--effort LEVEL`, `--subscription`, `--name NAME`

Result: `project`, `project_name`, `execution`, `session`, `model`, `provider`, `label`, `billing`, `effort`, `name`, `path`

## session rename

`baryframe-cli session rename SESSION NAME`

Give a session a name of one word, which stands for its ID from then on.

```text
Its model and the other sessions of the project know it by this name too.
```

Options: `--project PROJECT`

Result: `project`, `project_name`, `execution`, `session`, `name`, `previous_name`

## session show

`baryframe-cli session show [SESSION]`

Show what was said and done in a session, as Markdown. The newest one, unless another is named.

```text
The project is --project, else BARYFRAME_PROJECT, else the one chosen with project select, else the only one there is with a VM.
```

Options: `--project PROJECT`, `--last N`, `--verbose`

Result: `project`, `project_name`, `execution`, `session`, `name`, `turns_in_all`, `turns`

## session compact

`baryframe-cli session compact [SESSION]`

Replace a session's context with a summary of it, which its model writes now.

```text
This is one more request to the model. With --file, the summary is yours, and nothing is sent.
The next turn goes on from the summary. The whole transcript stays in the session. A long session does this by itself when it needs to.
```

Options: `--project PROJECT`, `--model MODEL`, `--effort LEVEL`, `--subscription`, `--timeout TIME`, `--file FILE`

Result: `project`, `project_name`, `execution`, `session`, `model?`, `provider?`, `label?`, `billing?`, `effort?`, `source`, `text`, `usage`, `context_before`, `context_after`

## timer list

`baryframe-cli timer list`

List a project's timers: prompts that a session is given later, with nobody there.

```text
Timers run while the Baryframe window is open, or with baryframe-cli timer run.
```

Options: `--project PROJECT`, `--all`

Result: `project?`, `project_name?`, `execution?`, `timers`, `wake_timers?`, `runs_left?`, `runs_a_day`

## timer add

`baryframe-cli timer add WHEN... [PROMPT]`

Give a session a prompt later, once or again and again.

```text
WHEN is a time from now, a time of day, a date with a time, or a rhythm:
  baryframe-cli timer add 30m "Look whether the build is done." --continue
  baryframe-cli timer add 2026-12-31 09:00 "Write the yearly summary."
  baryframe-cli timer add every 2h --file check.txt
  baryframe-cli timer add daily 09:00 "Summarize what changed."
It is for a new session, unless one is named or continued. The timer keeps the model it is set for.
```

Options: `--project PROJECT`, `--session SESSION`, `--continue`, `--model MODEL`, `--effort LEVEL`, `--subscription`, `--file FILE`

Result: `project`, `project_name`, `execution`, `session`, `new_session`, `model`, `provider`, `label`, `billing`, `effort`, `timer`, `due`, `every_seconds`, `daily`, `paused`, `prompt`, `set_by`, `last`, `failed_in_a_row`

## timer remove

`baryframe-cli timer remove TIMER`

Remove a timer by its number, or all of a project.

Options: `--project PROJECT`

Result: `project`, `project_name`, `execution`, `timers`

## timer pause

`baryframe-cli timer pause TIMER`

Keep a timer from running until it is resumed. all pauses every one of the project.

Options: `--project PROJECT`

Result: `project`, `project_name`, `execution`, `timers`

## timer resume

`baryframe-cli timer resume TIMER`

Let a paused timer run again. all resumes every one of the project.

```text
It stays on the model it was set for, unless --model moves it to another one. One whose time has passed is due at once.
```

Options: `--project PROJECT`, `--model MODEL`

Result: `project`, `project_name`, `execution`, `timers`

## timer run

`baryframe-cli timer run`

Run the timers that are due, one after the other, each on the model it was set for.

```text
Those of every open project, unless one is named. While the window is open, it runs them itself.
A timer that cannot start, because its model or its key is gone, is paused. It never moves to another model.
To run them without the window, let the Windows Task Scheduler start this every few minutes, or use --watch.
```

Options: `--project PROJECT`, `--watch`, `--timeout TIME`, `--max-steps N`, `--subscription`, `--deltas`, `--verbose`

Result: `ran`, `waiting`, `next`

## model list

`baryframe-cli model list [TEXT]`

List the models that can be chosen, and how each is paid for. Nothing is asked of any provider.

```text
TEXT keeps the list to the models that have it in their name or their billing: opus, codex/ or metered.
A model is "listed" when its provider's list had it, and "answered" when a turn with it was completed from here.
```

Options: `--all`, `--subscription`

Result: `models`

## model select

`baryframe-cli model select MODEL`

Use a model whenever none is named, here and in the window.

Result: `model`, `provider`, `label`, `billing`, `selected`

## model refresh

`baryframe-cli model refresh [PROVIDER]`

Ask the providers that are set up for their lists of models. No model is given a prompt.

```text
Each is asked with the key or the sign-in that is saved for it. One that fails keeps the list it had.
Named, zen is also asked without a key, for the free models of OpenCode.
```

Result: `refreshed`, `failed`

## provider list

`baryframe-cli provider list`

List the providers and your own connections, and what each still needs. None of them is asked.

Result: `providers`

## provider set

`baryframe-cli provider set PROVIDER`

Save the key of a provider, or a connection of your own. Nothing is sent to it.

```text
The key is asked for at a console and not shown. A program writes it to standard input:
  Get-Content key.txt | baryframe-cli provider set anthropic
It never goes on the command line. It is sealed to this Windows account, as the window does it.
A new name with --url makes a connection of your own.
```

Options: `--url URL`, `--format FORMAT`, `--model-id ID`, `--region REGION`, `--aws-profile NAME`, `--no-key`

Result: `provider`, `name`, `billing`, `set_up`, `missing`, `key_saved`, `program`, `base_url`, `format`, `auth`, `profile`, `region`, `models`

## provider remove

`baryframe-cli provider remove PROVIDER`

Delete the saved key of a provider, or a connection of your own with its key.

Result: `provider`, `name`, `selected_model`

## provider login

`baryframe-cli provider login PROVIDER`

Open the sign-in of claude, codex or aws.

```text
claude and codex open a window of their own, and this does not wait for it. aws opens the browser and waits.
```

Options: `--aws-profile NAME`

Result: `provider`, `name`, `signed_in`

## config list

`baryframe-cli config list [TEXT]`

List the settings, which are the same ones as in the window.

```text
TEXT keeps the list to the settings that have it in their name or their explanation.
Those of a project are shown for --project, or for the project used when none is named.
```

Options: `--project PROJECT`

Result: `settings`, `project?`, `project_name?`, `execution?`

## config get

`baryframe-cli config get KEY`

Show a setting and explain it. With --quiet, show only its value.

Options: `--project PROJECT`

Result: `key`, `value`, `default`, `from`, `scope`, `help`, `choices?`, `min?`, `max?`, `max_chars?`, `window_only?`, `project?`, `project_name?`, `execution?`

## config set

`baryframe-cli config set KEY VALUE`

Change a setting, here and in the window.

```text
A dash as the value reads it from standard input, which suits instructions:
  Get-Content rules.txt | baryframe-cli config set instructions -
With --project, max_steps, shell_timeout, shell_mode, effort and max_output are set for that project only.
```

Options: `--project PROJECT`

Result: `key`, `value`, `previous`, `from`, `scope`, `cautions`, `project?`, `project_name?`, `execution?`

## config reset

`baryframe-cli config reset KEY`

Put a setting back to its default.

```text
With --project, the project gives up its own value and goes by the one for all projects.
```

Options: `--project PROJECT`

Result: `key`, `value`, `previous`, `from`, `scope`, `cautions`, `project?`, `project_name?`, `execution?`

## doctor

`baryframe-cli doctor`

Check what a turn and its VM need on this computer. No model is asked and no VM is started.

```text
It asks Claude Code whether it is signed in. Everything else is looked up here.
It ends with not_ready if a turn or a VM could not start.
```

Options: `--model MODEL`

Result: `turn_ready`, `vm_ready`, `checks`

## status

`baryframe-cli status`

Show what is running now, and the project and model used when none is named.

Result: `home`, `data`, `window_open`, `selected_project`, `selected_model`, `runs`

## command

`baryframe-cli command LINE...`

Give the window's console a line, for what no other command here covers.

```text
Options go before the line. The lines are those of the window:
  brief [TEXT|clear]                what stays word for word in every handoff of the session
  pin [last], unpin N               your newest message, as binding across handoffs
  compaction                        the last handoff of the session
  name, link NAME, unlink NAME      the sessions of a project that may write to each other
  inbox [NAME], history NAME        what they wrote
  xlink, xinbox, xhistory           the same between projects
  allow [SETTING private|read|N]    what sessions may see and change of their own settings
  workers [status ID|result ID]     the jobs that a session gave to workers
  prompt                            the whole system prompt
  stripped [all]                    what was left out of a provider's replies
  git test, mcp test                whether the project's repository, or the MCP server, answers
  gpu                               whether the project's VM needs a hypervisor
  gh ...                            GitHub from the project's VM: status, pull, branch, diff, commit, push, pr
gh push only shows what would go out, until it is repeated with the exact commit. gh pr create needs --confirm OWNER/REPO.
```

Options: `--project PROJECT`, `--session SESSION`, `--confirm NAME`

Result: `project`, `project_name`, `execution`, `session`, `line`, `text`, `github?`

## stop

`baryframe-cli stop [PROJECT]`

Stop the run that is using a project, as Ctrl-C does in its own console.

```text
Without a project it stops the only run there is. It waits up to a minute for the end of it, or as long as --wait says.
A project that serve or keep holds open stays open when a run in it was stopped. Without a run, this lets it go.
```

Options: `--project PROJECT`

Result: `was_running`, `kept?`, `idle?`, `vm?`, `target_run?`, `project?`, `project_name?`, `execution?`, `session?`, `model?`, `pid?`, `started?`, `turn_started?`

## completion

`baryframe-cli completion [WORD]...`

Make Tab complete the words of this program in PowerShell: commands, options, projects, sessions, models and settings.

```text
Without words it writes the script that does it. This starts it in the window where it is typed:
  baryframe-cli completion | Out-String | Invoke-Expression
The same line in the file that $PROFILE names does it for every window, where the execution policy lets PowerShell read that file.
With words, it shows what can stand at the end of a line that begins with them. The last word is the one that is being typed:
  baryframe-cli completion -- run --model son
```

Result: `script?`, `offers?`, `paths?`

## version

`baryframe-cli version`

Show the version of this program and of its JSON output.

Result: `version`, `schema`

## help

`baryframe-cli help [COMMAND] [VERB]`

Explain a command, or list them all. With --json it describes every command, option, event and exit code.

Result: `version`, `schema`, `options`, `everywhere`, `commands`, `exits?`, `events?`, `result?`

## Every result

The last line of every command with `--json`: `ok`, `status`, `exit`, `command`, `run`, `workdir?`, `error?`, `hint?`, `in_use?`, `candidates?`, `forced?`, and then the fields of the command.

| Exit | Status | Meaning |
|---|---|---|
| 0 | `completed` | It was done. |
| 1 | `failed` | It began and did not succeed. What was completed before that is kept. |
| 2 | `usage` | The command line is not understood, or names something that is not there. Nothing was done. |
| 3 | `not_ready` | Something it needs is missing, such as a model, a key or a sign-in. Nothing was done. |
| 4 | `busy` | The Baryframe window or another run is using it. Nothing was done. --wait waits for it. |
| 5 | `step_limit` | The turn paused at --max-steps. Continue the session to go on. |
| 6 | `timeout` | The turn was stopped at --timeout. What it had done is kept. |
| 7 | `denied` | The owner's approval was needed and was not given. |
| 130 | `stopped` | It was stopped with Ctrl-C or with baryframe-cli stop. What it had done is kept. |

## Events

What comes before the result, each with `type` and `at`, and in `serve` with `request`.

| Event | Meaning | Fields |
|---|---|---|
| `ready` | serve, or keep in the foreground, has begun and takes requests. | `schema`, `version`, `run`, `pid` |
| `start` | A turn is about to run, with all it runs on. | `schema`, `version`, `run`, `command`, `project`, `project_name`, `execution`, `workdir?`, `confined?`, `approval?`, `session`, `new_session`, `model`, `provider`, `label`, `billing`, `effort`, `max_steps`, `network`, `evidence` |
| `step` | The model was asked for its next reply. | `step` |
| `text` | A piece of a reply while it is being written. Only with --deltas. | `step`, `delta` |
| `message` | A whole reply of the model. The last one, joined with what it continues, is the text of the result. | `step`, `text` |
| `tool` | A command the model runs, when it starts. | `step`, `id`, `name`, `script`, `timeout_s?` |
| `tool_result` | What the model was told about a command. ran is false for one that never started, and exit is null then. | `step`, `id`, `ran`, `ok`, `exit`, `seconds`, `output` |
| `usage` | What one request used, as its provider reported it. | `step`, `model`, `input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_write_tokens`, `partial`, `helper?` |
| `output` | What a command given to shell writes, while it writes it. stream is stdout or stderr. Each of the two keeps its order. What the command writes to both at the same moment may come in either. | `stream`, `text` |
| `vm` | The project's private VM: booting, then ready. | `state`, `seconds?` |
| `status` | What the engine is doing, when it is none of the above. | `text` |
| `notice` | Something the owner should know, or that the engine told the model (to). | `text`, `to?` |
| `handoff` | The context was replaced by a summary of it, and the turn goes on. | `source`, `why`, `chars` |
| `turn` | How one turn ended, where a command runs more than one. After a turn that began, it has what the result of run has. | `timer`, `status`, `error?`, `hint?`, `project`, `project_name`, `execution`, `workdir?`, `confined?`, `approval?`, `session`, `model?`, `provider?`, `label?`, `billing?`, `effort?`, `text?`, `steps?`, `tool_calls?`, `tools_run?`, `handoffs?`, `turn_seconds?`, `usage?`, `session_usage?`, `context?`, `native_thread?`, `vm_started?`, `vm_clean?` |
| `result` | The end. Always the last line, and there is always one. | `ok`, `status`, `exit`, `command`, `run`, `workdir?`, `error?`, `hint?`, `in_use?`, `candidates?`, `forced?` |
