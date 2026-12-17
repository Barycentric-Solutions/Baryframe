# Baryframe

**A Windows coding-agent harness I built to spend less on long build, test, and debug loops.**  
By Barycentric Solutions · Working private beta

**Coming soon:** an invite-only Windows beta, targeting **December 22–23, 2026** (pending final verification).

I really don't think a coding agent should need a 20-tool schema and a 30,000-token prompt prefix just to run tests, read a failure, and try again. So Baryframe gives the model one `shell` tool (~200-token base system prompt) and runs its commands inside an isolated Linux micro-VM on Windows Hypervisor Platform (WHPX/QEMU) — no Docker Desktop, no WSL2, and no shell or filesystem mounts on your Windows host.

Baryframe boots, wakes and sleeps per-project VMs automatically, and it can run parallel turns across separate chats and projects up to your machine's RAM and CPU capacity. You stay in charge of what goes in and what comes back.

## Why I built it

My bet is that you can actually cut the cost of long inner loops with a tiny, cache-stable prompt prefix, return-path filtering that strips provider wrapper noise out of history, and append-only JSONL ledgers with pinned briefs that survive mid-run compaction.

Guest networking is off by default. If you use a cloud model, the Windows host still sends the conversation context and tool output needed for each turn to that provider. The VM isolation protects your machine — it doesn't give you cloud inference privacy.

## What you could use it for

- **Parallel build, test and fix loops.** Let multiple agent turns work through failing test suites or refactors in separate Linux workspaces, while your main Windows checkout stays untouched.
- **Trying risky patches away from your host.** Give an agent an unfamiliar repo, a dependency upgrade or a bounded change inside an offline VM, and then inspect what changed before anything touches your real working tree.
- **Auditing against pinned, read-only evidence.** Mount reference repos, logs or specs as read-only ext4 evidence disks, so the agent can query them without modifying the source.

## Bring your own model

- **Existing subscriptions.** Route turns through signed-in Claude Code or Codex CLI sessions where your Claude or ChatGPT plan permits, without taking on their built-in host tools or prompt overhead. Subscription and direct API billing stay separate.
- **API keys and custom endpoints.** Connect Anthropic, OpenAI, Gemini, AWS Bedrock, or a compatible custom/saved HTTP endpoint. I've mostly exercised the current beta with Claude Code subscriptions and AWS Bedrock — not every provider combination has been tested yet.
- **Local models.** Point Baryframe at a local server (such as `llama-server`) over host loopback. Inference stays on your GPU while commands execute inside the offline guest VM. I've smoke-tested loopback connectivity, but end-to-end local coding runs haven't been benchmarked yet.

## What actually works today (and what's still in flight)

- **Working today:** Interactive desktop turns, parallel background turns across chats and projects, targeted Stop, automatic VM boot/sleep on WHPX, read-only evidence disks, append-only ledger recovery, mid-turn compaction with pinned briefs, and Claude Code / Bedrock routing.
- **In progress for the Dec 22–23 beta:** Finishing the cutover from the Python reference host to the native Rust engine (currently verified on the WHPX VM/shell runner and locked ledger replay/repair slices, supported by Lean 4 state-machine checks), plus clean-machine Windows packaging.
- **Planned after beta (`baryframe exec`):** A headless CLI airlock, so an outer agent you already use (Claude Code, Codex, ChatGPT Dot, Claude Duet, or CI) can automatically stage a snapshot, fan out isolated VM runs and get a host-verified unified diff back for review — with explicit quarantine rather than blind retries if a run fails mid-flight.

**Beta host requirements:** Windows 10/11 on an x86_64 (Intel/AMD) machine, an NTFS volume, and Windows Hypervisor Platform (WHPX) + Windows OpenSSH enabled.

## Early benchmark: matched task passes at lower token spend

I ran an earlier Baryframe build once on a five-task Terminal-Bench adaptation, with **Claude Opus 5.5 (`Extra High` effort)** under 96-step / 20-minute per-task caps. It passed **2 of 5** tasks (`66/77` underlying checks) in **46m 47s** of total agent time, and read **91.8%** of its 6.38M input tokens from prompt cache:

| Task | Baryframe (`Extra High`, 1 run) | Claude Code (`Max`, 5-run avg) | Omnara (`Max`, 3-run avg) |
| --- | ---: | ---: | ---: |
| `sound-change-cascade` | **PASS** (7/7 checks) · **$2.47** · 11.8m | **5/5 runs** · $6.51 · 59.8m | **3/3 runs** · $7.62 · 64.0m |
| `fin-saccr-rwa` | **PASS** (24/24) · **$1.62** · 7.5m | **5/5** · $6.02 · 31.5m | **3/3** · $5.67 · 26.2m |
| `session-window-debug` | FAIL (6/7) · **$1.63** · 8.9m | 1/5 · $8.74 · 52.3m | 1/3 · $7.85 · 38.6m |
| `cargo-flight-dispatch` | FAIL (19/27) · **$1.31** · 6.3m | 0/5 · $7.63 · 34.8m | 0/3 · $5.38 · 28.6m |
| `ontology-kg-querying` | FAIL (10/12) · **$3.88** · 12.3m | 0/5 · $17.50 · 51.9m | 0/3 · $13.50 · 51.2m |
| **5-task suite total** | **2/5 passed · $10.90 est. · 46.8m** | **2–3/5 · $46.40 · 230.3m** | **2–3/5 · $40.02 · 208.6m** |

The Baryframe dollar figures are **fixed-rate API-equivalent estimates** ($4/M uncached input, $8/M 1h cache write, $0.20/M cache read, $20/M output; suite total summed from unrounded token counts), not billed charges. The run executed over a Claude Code subscription with $0 additional per-token spend.

The [published comparison rows](https://terminal-bench.omnara.com/) used `Opus 5.5 Max` across multiple trials, with their own harness environments, budgets and graders. Spending less on a failed task doesn't establish efficiency, and a single `Extra High` trial doesn't prove a general cost advantage — it's a concrete reason to run matched-effort, repeated-trial comparisons next.

## What would you run in it?

If you build software or run coding agents at work, what's one loop you'd gladly hand to an isolated VM that you don't want running directly on your host machine (or paying 40M+ tokens to iterate through)?

To request an invite for the **December 22–23 Windows beta**, or to share a workload you want tested, **[open an Issue](../../issues/new)** in this repository. Tell me what harness you run today, where it gets expensive or risky, and what Baryframe would need to do to earn a slot alongside your current editor or outer agent.

*This repository is currently README-only during private beta preparation; source is not yet public.*

**Inspired by:** Microsoft Research’s [*Freehand: The Bitter Lesson Comes to Agent Harnesses*](https://www.microsoft.com/en-us/research/publication/freehand-the-bitter-lesson-comes-to-agent-harnesses/). Baryframe was written independently. It is not a fork and contains no code copied, rewritten, or otherwise sourced from Freehand.
