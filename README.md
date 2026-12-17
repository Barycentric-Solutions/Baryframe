# Baryframe

**A Windows coding-agent harness built to spend less on long build, test, and debug loops.**  
By Barycentric Solutions · Working private beta

**Coming soon:** Invite-only Windows beta targeting **December 22–23, 2026**, pending final testing.

A coding agent shouldn’t need a giant toolbox to run tests, read the failure, and try again. Baryframe gives the model one shell tool and runs its commands in an isolated Linux VM on Windows. The model can iterate inside that workspace without getting a shell on your Windows host. You stay in charge of what goes in and what comes back.

## Why build it?

The bet is simple: a small, stable tool interface and less repeated context can lower the cost of the inner loop. The VM makes it practical to let the agent do more of that work without giving it direct access to your host shell. Guest networking is off by default. If you use a cloud model, the app still sends the context and tool results needed for the turn to that provider; VM isolation doesn’t make cloud inference private or offline.

## What you could use it for

- **Build, test, fix, repeat.** Let an agent work through a failing test suite in a separate Linux workspace while you keep your main checkout untouched.
- **Try a patch without committing to it.** Give the agent a bounded change and a test target, then decide what belongs in your actual repo.
- **Review against pinned evidence.** Attach reference material read-only so the agent can inspect it without rewriting the source.

## Bring your own model

- **API keys and custom endpoints.** Use a built-in provider such as Bedrock, or add a saved connection with your own base URL, API key, and supported format. This works with compatible endpoints, not literally every API.
- **Existing subscriptions.** Use the signed-in Claude Code or Codex CLI routes where your Claude or ChatGPT plan supports them. Subscription and direct API billing are separate. The current private beta has been exercised with Claude Code and Bedrock; not every provider combination has been tested on it.
- **Local models.** Connect a compatible local server over host loopback. A fully local setup can keep inference on your machine while the shell runs in the guest with networking off. The loopback connection has been smoke-tested; we haven’t benchmarked an end-to-end local model run.

## What works today

The private Windows beta runs the Rust VM and shell engine behind the existing desktop interface. We’ve tested sending a real model turn, stopping a running command, reopening a project, keeping evidence read-only, and keeping projects separate. Claude Code subscription and Bedrock have both been exercised in the beta. The full Rust port, broader compatibility testing, and release packaging are still in progress. Automated orchestration and verified patch handoffs are planned, not available in this beta.

## Early benchmark: lower cost on the tasks we passed

An earlier Baryframe build ran five Terminal-Bench tasks with **Claude Opus 5.5 Extra High**. It fully passed **sound-change-cascade** (7/7 checks) and **fin-saccr-rwa** (24/24 checks): **2 of 5** overall. Both tasks also passed in the published Claude Code and Omnara Max-effort runs.

| Task passed | Baryframe, Extra High | Claude Code, Max | Omnara, Max |
| --- | ---: | ---: | ---: |
| Sound-change cascade | $2.47 | $6.51 | $7.62 |
| Finance SA-CCR | $1.62 | $6.02 | $5.67 |

Baryframe figures are **API-equivalent estimates**, not charges. All five attempts together were **$10.90 API-equivalent**; 91.8% of input tokens were read from cache. The run used an existing Claude Code subscription with no additional per-token API charge.

[Published comparison rows](https://terminal-bench.omnara.com/) are averages. Baryframe ran once, with different effort settings and limits. The lower observed cost on two successful tasks is a reason to test further, not proof of a general cost advantage. The next comparison should match effort, environment, limits, and grader, and count failed attempts in cost per passed task.

## What would you run in it?

If you build software or run agents at work, what’s one task you’d let an agent run in an isolated VM but not on your main machine? Tell us what you use today, what makes it expensive or annoying, and what Baryframe would need to do for you to switch.

This repository is README-only; the source is not public.
