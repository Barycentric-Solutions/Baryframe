# A model at work in a folder of this computer

> Alpha notes: this guide describes the intended command interface, drawn from the prior CLI checkpoint. Not every path has completed native acceptance on the integrated snapshot. The minimal runtime-bundled alpha includes the application and provider-free VM runtime, but no provider binaries; see [README](../README.md) for prerequisites.

```powershell
baryframe-cli run -x local -C D:\site "Fix the failing test."
```

The model's commands then run in **that very folder**, in Windows PowerShell 5.1, with the tools of this computer. Nothing is copied and no VM starts. What it
changes is changed. This is another kind of trust than the VM: there, a mistake stays in a computer of its own. Here, permissions of Windows stand
between the commands and the rest of your files.

The limitations below were observed on the earlier Windows CLI checkpoint; they have not all been re-tested on this integrated snapshot.

## Two kinds of leave

| | Who says yes | What holds the command |
|---|---|---|
| nothing more said (`--approve ask`) | You, at the console, for each command: `y`, `a` for all that follow in this run, Enter to refuse. Anything else you type refuses it and goes to the model as your words | Windows |
| `--approve confined` | Nobody is asked | Windows |
| `--unconfined` | You, at the console, for each command. There is no "all" | **Nothing.** It runs with all your rights |

- Without a console nobody can be asked. A program must say `--approve confined`, or the run is refused with exit code 7 before anything is sent.
- `--unconfined` cannot be used by a program at all, nor together with `--approve confined`.
- If Windows cannot hold the commands to the folder, nothing runs (exit code 3). It never goes on without that on its own.
- This program refuses local mode when it runs with administrator rights.
- `--approve`, `--allow-network` and `--unconfined` count for one run and are never saved. Neither the model nor a file in the folder can give any of them.

## What holds the commands

Each command runs in an AppContainer: an identity of its own to which Windows opens only what was opened to it, in a job that ends everything that was started. Before
each command its own identity is tried out: it must fail to read what is closed and to write in `.git`, and it must be able to work in the folder. Otherwise it does not start.

| Commands can | Commands cannot |
|---|---|
| read, change, make and delete files in the folder | reach your other files, your profile, or the folder above |
| read `.git`: `git status`, `log`, `diff` | commit, change Git's settings, plant a hook, or delete `.git` |
| read Windows and Program Files, and run what is there | read files that usually hold secrets: `.env`, `*.pem`, `*.key`, `.aws`, `.ssh`, `.config`, `.npmrc` and the like |
| start servers and talk to them, within the run | reach the internet, your network, or services of this computer |
| use programs that you name with `--tools` | follow a link out of the folder, or make one |
| | go on after the run has ended |

- **Tools in your profile.** Python and Node are often installed there, where a confined command cannot read. `--tools python,node` opens their folders to it, to read. The project
  keeps that until `--tools none`. Everything in such a folder can then be read, whatever it is called.
- **Packages.** In `node_modules`, `.venv` and `venv` everything is open, because it was downloaded and runs anyway. Files that a store such as pnpm's shares with
  other projects can be read and removed there, not changed.
- **The internet** is closed. `--allow-network` opens it for that run. Your network and this computer's own services stay closed.
- **Git.** You commit. If the repository's own data lies outside the folder (a linked worktree, a submodule, a folder within a repository), Git does not work for commands there,
  and you are told.

## What does not hold

Read this before you let anything run without being asked.

1. **A command can take a picture of your screen.** Nothing that was tried prevents it: not limits on its windows, not a desktop of its own.
2. **A command can read your saved environment variables** (those in *Edit environment variables for your account*). If a key is saved there, you are told before the first command,
   by name only. The values are taken out of what the model is given, but a command could still send them elsewhere with `--allow-network`. Keep keys elsewhere.
3. **What a command writes, you run later.** A changed build script or test runs with your rights when you start it yourself.
4. **A `.env` that is made during a run** is open until the next run begins. One that was ever committed can be read from Git's own data.
5. **It is less than a VM.** A fault in Windows itself would be enough to get out. For what you do not trust at all, use the VM.

The folder's permissions are changed for this: an entry for the project's own identity is added to each file. It stays between runs, so that the next run starts fast.
`baryframe-cli project archive NAME` and `project trash NAME` take every one of them back, and nothing else is ever done to the folder by that.

## What works differently in there

| What | Instead |
|---|---|
| Git Bash does not start | PowerShell, or `cmd` |
| Scripts of the repository that end in `.ps1` run only if Windows' own execution policy lets them | the `.cmd` beside them. `npx tsc` works where `.\node_modules\.bin\tsc` picks the `.ps1` |
| `Start-Job` fails | `Start-Process` |
| In a batch file, `cd /d` and `pushd` with a full path fail, and so does `cd /d %~dp0`. The file goes on where it was | relative paths |
| `[Environment]::GetFolderPath('UserProfile')` names your real profile, which is closed | `$env:USERPROFILE`, which is a home of the project's own |
| Node: a child made with `fork` that sends a message and exits at once may lose it, and sockets cannot be handed to a child (`cluster`) | |

Python 3.12 and Node 24.20 were tried, with virtual environments, packages, `npm test`, servers and programs that start others. **Building Rust, and MSBuild with several nodes, were
not tried**, and may fail, because programs may name their pipes only in a place of their own there.

Before the first command, the runner inspects the folder and prepares permissions. Actual timings vary with host, folder and build.

## Which folder, which project

- **Each folder has a project of its own.** It is made when the folder is first named, and named after it (`--project NAME` gives it another name). From then on `-p site`, or a session, is enough:

  ```powershell
  baryframe-cli run -s 35c9 "Now the other test."     # goes on in D:\site
  ```

- **The path is taken as Windows resolves it**, and every turn shows it. A folder that was moved is known again when you name it. If the folder is gone, or another one lies in
  its place, nothing runs until you name one with `-C`.
- **Refused:** whole drives, network paths, your home folder and the folders in it that hold settings, Windows, Program Files, Baryframe's own folders, and a folder that holds one of these.
- **Two runs never work in one folder at a time**, also not when one folder lies in the other (exit code 4, or `--wait`).
- **A project of the VM never works here, and the other way round.** If a command line says something else than the project or session was made for, it is refused. The window does not
  show projects of local mode, so it cannot open one in a VM.
- **Between the two:** `project import D:\site` makes a new project with a VM from a copy of the folder, and `file get PATH DEST` brings files out of a VM. Nothing goes from one to the other by itself.
- **Not for these projects:** evidence, `file`, `project export`, timers, `keep`, `gh`. Rename, archive, trash, sessions and `chat` work. The trash never touches the folder.

## Your own commands

```powershell
baryframe-cli shell -x local -C D:\site npm test
```

runs a command of yours in the same confinement, without asking and without a model. It is a good way to see what works in there.
