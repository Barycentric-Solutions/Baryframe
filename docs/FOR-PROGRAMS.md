# For programs that use baryframe-cli

> Alpha notes: this guide describes the intended command interface, drawn from the prior CLI checkpoint. Not every path has completed native acceptance on the integrated snapshot. The minimal runtime-bundled alpha includes the application and provider-free VM runtime, but no provider binaries; see [README](../README.md) for prerequisites.

Everything here holds for scripts, build jobs and other coding agents. [COMMANDS.md](COMMANDS.md) has every field, and `baryframe-cli help --json` has the same for
the program at hand: commands, options, events, exit codes and result fields.

## In one line

```powershell
baryframe-cli run --json --subscription -p Site --timeout 30m --file task.md
```

- **Standard output has JSON Lines and nothing else.** Each line is one object with a `type`, and `at`, the seconds since the command began. Nothing that a program needs goes to standard error.
- **The last line is always the `result`**, also for a mistake in the command line. If there is none, the program was killed.
- **The exit code and `status` say the same thing:**

| Exit | `status` | What a caller does |
|---|---|---|
| 0 | `completed` | takes the result |
| 1 | `failed` | reads `error`. The session keeps what was completed. Do not simply repeat a turn whose commands ran |
| 2 | `usage` | corrects the command line. Nothing was done |
| 3 | `not_ready` | tells the owner `error` and `hint`: a sign-in, a key or a model is missing. Nothing was done |
| 4 | `busy` | waits, or adds `--wait 10m`. `in_use` says who has it. Nothing was done |
| 5 | `step_limit` | goes on with `run --session ID "Go on."`, if that is wanted |
| 6 | `timeout` | as for `failed`: look at the state first |
| 7 | `denied` | asks the owner. Never answers for them |
| 130 | `stopped` | was stopped on purpose |

- `--quiet` leaves only the result line. `--deltas` adds the reply piece by piece.
- The output is ASCII, with everything else escaped, so no console code page can spoil it.
- Events and fields may be added. Skip what you do not know. `schema` in the `start` event and in `version --json` changes when something is taken away or changes its meaning.

## A turn

```json
{"type":"start","at":0.007,"schema":1,"version":"0.1.0","run":"e1bb6a5445af","command":"run","project":"6393d25a6d71afa00c06","project_name":"Alpha","execution":"vm","session":"35c99ade178c5130e4","model":"gpt-test","provider":"codex","label":"gpt-test (ChatGPT)","billing":"subscription","effort":"high","new_session":true,"max_steps":256,"network":[],"evidence":[]}
{"type":"step","at":0.021,"step":1}
{"type":"usage","at":0.18,"input_tokens":10,"output_tokens":5,"cache_read_tokens":100,"cache_write_tokens":0,"partial":false,"step":1,"model":"gpt-test"}
{"type":"tool","at":0.184,"step":1,"id":"turn-1-1","name":"shell","script":"echo one > a.txt; id -un"}
{"type":"vm","at":0.185,"state":"booting"}
{"type":"vm","at":4.704,"state":"ready","seconds":4.519}
{"type":"tool_result","at":5.074,"step":1,"id":"turn-1-1","ran":true,"ok":true,"exit":0,"seconds":4.888,"output":"worker\n"}
{"type":"message","at":5.237,"step":2,"text":"Done."}
{"type":"result","at":7.789,"ok":true,"status":"completed","exit":0,"command":"run","session":"35c99ade178c5130e4","text":"Done.","steps":2,"tool_calls":1,"tools_run":1,"usage":{"requests":2},"vm_started":true,"vm_clean":true}
```

(From a run with a made-up model. The last two lines are shortened.)

- **`session`** is what continues the conversation: `run --session ID "..."`. It is an exact and lasting ID, as `project` is, and enough without the project.
- **`text`** is the reply. After a failure it holds what was complete.
- **`tool_result`**: `ran` false means that the command never started, and `exit` is null then. `exit` is also null for one that was cut off while it ran.
- **`usage`** counts the requests of this turn, `session_usage` those of the whole session. `partial: true` means that a request was cut off and the provider's last number is missing.
  A provider that bills per use may count more than is shown then.
- **`billing`** is `subscription`, `metered`, `free` or `custom`. Set `BARYFRAME_SUBSCRIPTION=1` for the whole job, and nothing that is billed per use can run, whatever a command line says.
- **`vm_clean`** false means that the VM did not end cleanly. It is null when it still runs, or none ran.

**Prompts:** give a long one with `--file`, or pipe it in. `run "Review this." -` adds standard input to the argument. The limit is 1 MiB. Windows PowerShell 5.1 damages quotes and
other than ASCII letters on the way to a program, so a file is the safest there. Git Bash makes a path of Windows out of an
argument that begins with a slash, such as `/data/project/a.txt`. So put a whole command between quotes, with a name first: `baryframe-cli shell "cat /data/project/a.txt"`.

**Try it first:** `run --dry-run --json ...` checks project, session, model, sign-in and folder, tells what would run and how it is billed, and sends nothing.

**Ending it:** `baryframe-cli stop PROJECT` from anywhere, `--timeout`, Ctrl-C or Ctrl-Break. They request an orderly Stop and report the observed result; check vm_clean and inspect the project if cleanup was incomplete. If the caller stops reading the output, the turn is stopped too.
Forced termination can interrupt cleanup and leave uncertain state. Inspect the project, guest and session before resuming; interrupted commands are not recorded as finished.

## What a caller must leave to the owner

- **Approvals.** Nobody is asked in a program: what needs a yes ends with `denied` (7), and the hint names the option that gives it. `--confirm NAME` and `--approve confined` are the owner's words. Use
  them only if the owner said so for this very thing.
- **Keys.** None belongs on a command line, in a prompt or in a log. `provider set` reads one from standard input. This program refuses a key on its command line and never writes one.
- **The model.** Leave `--model` out to use what the owner chose, and never go on with another one after a refusal.

## Many commands: `keep` and `serve`

Each command that needs a VM normally starts it and shuts it down again. There are two ways around that.

**`keep`** needs no change in the caller:

```powershell
baryframe-cli keep Site --json      # or $env:BARYFRAME_KEEP = '10m', and the first command does it
baryframe-cli shell --json git diff # as before, but in the VM that goes on
baryframe-cli stop Site --json
```

Later commands may avoid VM startup. The keeper ends 10 minutes after the last command, or `--idle`. Output and exit codes are the same, only `vm_clean` is null.
If your harness ends all programs that it started, the keeper ends with it, and a `notice` says so beforehand.

**`serve`** is for a program that stays:

```text
> ["run", "--project", "Site", "Fix the failing test."]
> {"id": 2, "args": ["shell", "python3 -m unittest"]}
> {"id": 3, "args": ["run", "--continue", "Review this change.", "-"], "stdin": "diff --git ..."}
> {"stop": 3}
```

- Start `baryframe-cli serve` and write one request per line: a list of words, or an object with `args` and, if you like, `id` and `stdin`. A line may have 8 MiB. No quoting is needed, because the
  words are a list.
- The first line that comes back is `ready`. The answer to a request is what `--json` would write for it, up to its `result`, and each of its lines has the id as `request`.
  A request without an id, as the first one above, gets lines without `request`.
- **Requests are answered one after another, in their order.** `{"stop": ID}` stops one at once, also while it waits. `{"stop": true}` stops the one at work.
- Close its standard input to end it. It answers what is left first. The last line is then the result of `serve` itself.
- One project is open at a time, and stays open until a request names another one, or for `idle_seconds` (120, or `--idle`). `vm_started` tells whether this request started the VM.
- For work on several projects at the same time, start one `serve` for each.
- A mistake in a request is answered with a `usage` result, and `serve` goes on.

In Python:

```python
import json, subprocess
p = subprocess.Popen(['baryframe-cli', 'serve'], stdin=subprocess.PIPE, stdout=subprocess.PIPE)

def ask(*args, stdin=None):
    line = {'id': 1, 'args': args} | ({'stdin': stdin} if stdin is not None else {})
    p.stdin.write(json.dumps(line).encode() + b'\n'); p.stdin.flush()
    for raw in p.stdout:
        e = json.loads(raw)
        if e['type'] == 'result' and e.get('request') == 1: return e

print(ask('shell', '--project', 'Site', 'uname -s')['stdout'])
print(ask('run', '--subscription', 'What does this project do?')['text'])
p.stdin.close(); p.wait()
```

## At the same time

- **One writer for each project.** A second command that would change it, or run in it, gets `busy` (4). `--wait 10m` queues it.
- **Different projects** run side by side, as far as memory goes: each VM has `vm_ram` MiB (384).
- **The window** has the whole data folder to itself while it is open. Commands that change something are `busy` then, those that read go on.
- Local mode: two projects whose folders overlap count as one.
