# Baryframe from another agent

One skill serves all of them: [skills/baryframe/SKILL.md](skills/baryframe/SKILL.md), in the open [Agent Skills](https://agentskills.io) format. It tells an agent how to hand a task to
Baryframe, how to read the answer, and what only the owner may decide. It holds no key, and none is needed: `baryframe-cli` uses the sign-ins and sealed keys that Baryframe has already.

Put the installed `baryframe-cli.exe` on the `PATH`, and set `BARYFRAME_HOME` to the installed Baryframe folder. Configure only after reading the files; nothing in this directory is automatically installed. Keep your existing approvals and sandbox protections.

| Agent | The skill goes to | And |
|---|---|---|
| Claude Code | `%USERPROFILE%\.claude\skills\baryframe\SKILL.md`, or `.claude\skills\baryframe\SKILL.md` in a repository | optionally merge the owner-reviewed prompt/deny example [claude-code/settings.json](claude-code/settings.json) into `.claude\settings.json` without removing existing restrictions |
| Codex | `%USERPROFILE%\.agents\skills\baryframe\SKILL.md`, or `.agents\skills\baryframe\SKILL.md` in a repository | name `$baryframe` in the prompt, because Codex may show its model only the names of its skills. Optionally review and copy the prompt/deny example [codex/baryframe.rules](codex/baryframe.rules) to `%USERPROFILE%\.codex\rules\`. In `config.toml`, `[shell_environment_policy.set]` takes the variables |
| Dot (ChatGPT) | the same place as for Codex | connect this computer in the dot's profile. It must be on, with the ChatGPT app open. Add a custom rule that it asks before `baryframe-cli run` |
| Another one | wherever it reads instructions from | [bf.cmd](bf.cmd) fixes the owner's choices and takes the task from stdin. Do not pass arguments; use the CLI directly for session resumes. |

The variables that are worth setting for any of them:

| Variable | Why |
|---|---|
| `BARYFRAME_SUBSCRIPTION=1` | Refuses non-subscription routes when this variable is retained. It is not a boundary against an outer agent that changes its own environment. |
| `BARYFRAME_KEEP=10m` | Keeps the project VM open temporarily; opt in only if the owner wants that resource use |
| `BARYFRAME_PROJECT=Site` | The agent works in this project unless it names another |

## What this does not do

- **It is no fence around the agent.** An agent that can start programs as you can do what you can do. The permissions above are those of Claude Code and Codex, and they go by the text of a command. Default VM confinement applies to the delegated model's commands, not to the outer agent or an explicitly approved local execution run.
- **It says nothing about the terms of a provider.** Whether a plan may be used in this way is between you and the provider. This program only uses the clients and sign-ins that you set up,
  and passes on every refusal.

## Verification scope
These examples are optional integration instructions. Provider clients are not bundled. The installed binary and existing provider login remain user-managed. A prompt-only policy example is not an end-to-end permission boundary. No live outer-agent skill discovery or tool invocation is claimed.
