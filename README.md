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

## What works today

The private Windows beta runs the Rust VM and shell engine behind the existing desktop interface. We’ve tested sending a real model turn, stopping a running command, reopening a project, keeping evidence read-only, and keeping projects separate. Claude Code subscription and Bedrock have both been exercised in the beta. The full Rust port, broader compatibility testing, and release packaging are still in progress. Automated orchestration and verified patch handoffs are planned, not available in this beta.

## What the numbers do and don’t say

In one five-task evaluation on Opus 5.5, the earlier build passed **1/5 on High** and **2/5 on Extra High**, with **about 92–94% of input tokens read from cache**. Those runs are encouraging for prompt reuse, but they don’t establish that Baryframe is cheaper at equal quality. The published comparison runs used different effort settings and limits. The metric we want to win on is **cost per task that actually passes**, on the same workload with the same budget and grader.

## What would you run in it?

If you build software or run agents at work, what’s one task you’d let an agent run in an isolated VM but not on your main machine? Tell us what you use today, what makes it expensive or annoying, and what Baryframe would need to do for you to switch.

This repository is README-only; the source is not public.
