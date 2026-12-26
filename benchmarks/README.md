# Baryframe benchmark results (December 23–26, 2026)

These are local engineering experiments on the released Windows alpha, not an official Terminal-Bench submission or a leaderboard score. We report completed passes, scored failures, and interrupted attempts rather than selecting successful runs. The full 25 Max attempts are in [max-trials.csv](max-trials.csv); the other task attempts are in [pilot-trials.csv](pilot-trials.csv). [results.json](results.json) contains aggregate counts, token telemetry, route diagnostics, and the two later stock-client pilots. Missing measurements are null/blank, not zero. External numbers are separated from our results.

## 0. Earlier published five-task XHigh pilot

The [historical public README at commit 5731744d](https://github.com/Barycentric-Solutions/Baryframe/blob/5731744d8c521a6bff60a582e24be1544e3ca0ea/README.md#early-benchmark-matched-task-passes-at-lower-token-spend) records one earlier build (not the R9 five-repeat campaign), Opus 5.5 Extra High, Claude Code subscription, 96-step / 20-minute per-task caps. It reports 2/5 whole tasks, 66/77 checks, 46m47s aggregate agent time, 6.38M reported input with 91.8% cache reads, and $10.90 API-equivalent (unrounded accounting). Original underlying receipts/build digest are not in this publication's available evidence, so these are historical public self-reported values rather than revalidated raw trials.

| Task | Checks | Outcome | Agent min | API-equivalent USD |
|---|---:|---|---:|---:|
| sound-change-cascade | 7/7 | Pass | 11.8 | 2.47 |
| fin-saccr-rwa | 24/24 | Pass | 7.5 | 1.62 |
| session-window-debug | 6/7 | Fail | 8.9 | 1.63 |
| cargo-flight-dispatch | 19/27 | Fail | 6.3 | 1.31 |
| ontology-kg-querying | 10/12 | Fail | 12.3 | 3.88 |

This pilot's values are separate, rounded historical rows. We do not add them to the later 25/7/8-attempt series or claim they share the identical measured build, effort or deadline with historical comparator rows.

## 1. Five adapted coding tasks: Opus 5.5 subscription, Max

| Task | Full pass / attempted | Scored checks | Unscored | Mean agent min | Mean API-equivalent USD | Cache read share |
|---|---:|---:|---:|---:|---:|---:|
| session-window-debug | 0/5 | 12/14 | 3 | 37.56 | 6.23 | 84.58% |
| sound-change-cascade | 5/5 | 35/35 | 0 | 38.00 | 5.29 | 95.47% |
| ontology-kg-querying | 0/5 | 50/60 | 0 | 36.75 | 10.57 | 95.12% |
| fin-saccr-rwa | 5/5 | 120/120 | 0 | 24.07 | 5.16 | 89.01% |
| cargo-flight-dispatch | 0/5 | 95/135 | 0 | 21.20 | 4.53 | 89.55% |
| **All** | **10/25 (40%)** | **312/364 (85.71%)** | **3** | **31.52** | **6.36** | **93.57%** |

There were 12 scored failures and three terminal provider output caps; 10/22 scored tasks passed (45.45%). All 25 VMs closed cleanly. The three cap attempts are unscored, included in the attempted denominator and time/token totals. Mean time SD 12.63 min. Recorded totals: 47,274.555 agent seconds, 47,347.066 wrapper wall seconds, 1,169 requests, 1,253 steps, 1,228 tools, 2,338 fresh input, 4,439,333 output, 93,455,747 cache read and 6,425,022 cache creation tokens. The $158.887 aggregate is a rate-based API equivalent, **not a subscription charge**. Fourteen false aggregate partial flags were reconciled to native assistant IDs and counters; three cap attempts have genuinely incomplete terminal telemetry. The CSV preserves the original partial flags and reconciliation results. The cap refers to a terminal 128,000-output-token response, not necessarily the cumulative output across requests.

### Historical task-level context (not reruns)

| Task | Claude Code Max passes, mean min / USD | Omnara Max passes, mean min / USD |
|---|---:|---:|
| session-window | 1/5, 52.3 / 8.74 | 1/3, 38.6 / 7.85 |
| sound | 5/5, 59.8 / 6.51 | 3/3, 64.0 / 7.62 |
| ontology | 0/5, 51.9 / 17.50 | 0/3, 51.2 / 13.50 |
| finance | 5/5, 31.5 / 6.02 | 3/3, 26.2 / 5.67 |
| cargo | 0/5, 34.8 / 7.63 | 0/3, 28.6 / 5.38 |

These values are historical transcriptions from the [Omnara results viewer](https://terminal-bench.omnara.com/) retained in the engineering record. Exact viewer rows were not machine-readable during this publication check, so the numerical transcription is not represented as independently reverified. [Omnara's primary methodology](https://www.omnara.com/blog/terminal-bench-cheaper-faster) does document Opus 5.5 Max, a 128k output cap, adapted tool/system prompts and different hosted task machinery. On the observed sound/finance rows Baryframe achieved consistent task success with lower reported time and API-equivalent values, but differing graders, execution environments and accounting preclude a causal ranking.

For broader context only, [Freehand, Table 2 and Appendix D](https://arxiv.org/html/2612.02442v1), Terminal-Bench 4, 63 tasks × five rounds, Opus 5.5 **High**, reports:

| Harness | Score % | Mean USD | Normalized mean min |
|---|---:|---:|---:|
| Claude Code | 54.9 | 4.91 | 43.6 |
| OpenCode | 48.9 | 4.38 | 43.1 |
| Pi | 57.1 | 5.23 | 47.4 |
| DeepSeek Harness | 57.5 | 4.10 | 35.3 |
| Freehand | 61.9 | 3.38 | 39.3 |

The paper's aggregate scores and normalized timing use a different task population and protocol; do not compare those percentages as if Baryframe ran the same 315 trials. We have no equivalent Kiro/Ergo harness or OpenRouter Auto Code benchmark in this data.

## 2. Incomplete effort and direct API pilots

| Baryframe route / effort | Attempted | Pass | Scored fail | Unscored | Scored checks | Total estimate USD |
|---|---:|---:|---:|---:|---:|---:|
| Opus 5.5 subscription High | 5 | 1 | 4 | 0 | 64/77 | 8.259 |
| Opus 5.5 subscription XHigh | 2 | 0 | 1 | 1 | 6/7 | 5.011 |
| Direct Anthropic Opus 5.5 XHigh | 3 | 1 | 1 | 1 | 13/14 | 19.56205840 |
| Bedrock Ergo 1.0 default | 5 | 0 | 3 | 2 | 19/26 | 8.05671576 |
| Ergo corrected only (subset; not extra attempts) | 4 | 0 | 3 | 1 | 19/26 | 7.73759372 |

High/XHigh planned 30 attempts: seven actually launched; 23 not attempted. Direct Anthropic and Ergo planned ten each; spending guards stopped them early. No missing task result is imputed, and no pooled performance score is calculated.

| Task | Subscription High | Subscription XHigh | Anthropic API XHigh | Ergo API corrected |
|---|---|---|---|---|
| session-window | 6/7, fail | 6/7, fail | 6/7, fail | 4/7, fail |
| sound | 7/7, pass | adapter interrupt, unscored | 7/7, pass | 6/7, fail |
| ontology | 10/12, fail | not attempted | spending guard, unscored | 9/12, fail |
| finance | 22/24, fail | not attempted | not attempted | spending guard, unscored |
| cargo | 19/27, fail | not attempted | not attempted | not attempted |

The original Ergo session-window attempt stopped unscored at 16,384 response cap after three consecutive output-limit events. Corrected limit 128,000; keep the original attempt in the full accounting. Native XHigh sound was conservatively interrupted by an unsupported stream event after 35 steps/34 tools; its usage is partial and it has no score. High ontology has an unresolved aggregate usage-partial flag. Direct Anthropic had $30 budget / $11 reserve; reported-token estimate exceeded the $19 guard slightly to $19.56205840 (the $13.8249444 completed-only figure excludes the stopped ontology attempt). Ergo had $10 budget / $2 reserve; observed estimate $8.05671576 including the initial short-cap stop. These reserves are supervisory thresholds, not invoice or absolute spending guarantees. All eight metered-pilot VMs closed cleanly. No requests restarted.

For session-window, native subscription vs direct Anthropic XHigh used the same frozen input, effective prompt and original prompt hashes. Both scored 6/7; native generated 68,130 tokens across 12 requests in 696.04s vs direct 364,050 across 20 in 3,422.207s. Native reported 53,870 thinking tokens (subset of output); direct reasoning split unavailable. The direct default response cap was 64k at XHigh; one response reached 64k without text/tool and consumed 601.469s. This is a route/configuration diagnostic, not proof of identical provider-side settings or inference throughput.

## 3. Text-only context growth: Opus 5.6 XHigh, subscription

Two persistent sessions, same exact 64 synthetic input turns per arm, alternating order, fresh starts, no observed tools, guest boot or explicit compaction. Both got every deterministic expected answer correct. Checkpoints are cumulative, not independent experiments. Stock used the official Claude Code client with empty tool set and safe mode; Baryframe's normal shell was available but never called.

| Turns | Stock / Baryframe correct | Stock / BF wall s | Stock / BF input incl. cache | Stock / BF output | Stock / BF read share |
|---|---|---|---|---|---|
| 16 | 16/16 / 16/16 | 53.172 / 35.750 | 484,518 / 467,635 | 730 / 709 | 88.77% / 88.62% |
| 32 | 32/32 / 32/32 | 107.670 / 72.375 | 1,816,302 / 1,782,347 | 1,463 / 1,442 | 94.07% / 94.03% |
| 64 | 64/64 / 64/64 | 218.312 / 142.671 | 7,027,135 / 6,959,036 | 2,903 / 2,882 | 96.96% / 96.95% |

At 64 turns the measured wall time was 34.65% lower in Baryframe and cumulative input 0.97% lower for this particular workload. Median per-turn wall 3.414s vs 1.805s. Context approximations differ: stock last-request input proxy 214,186 of 1,000,000 versus Baryframe reported 213,163 of 300,000. No visible stock compact boundary or BF handoff occurred; no compaction benefit was measured. Stock requests are inferred from visible distinct assistant messages (hidden retries unknown); Baryframe requests reported, no partial usage. Stock indicative dollar field is not billed; Baryframe equivalent unavailable in these receipts. No quota attribution is possible.

## 4. Coding product pilot: Opus 5.6 XHigh, subscription

One fresh Sound Change Cascade task per arm, same retained official Claude Code 2.1.354, same frozen input and external isolated grader (with prompt path relocation and explicit stock tool restrictions).

| Metric | Baryframe R9 VM | Stock native file-only |
|---|---:|---:|
| Graded checks | 7/7 | 7/7 |
| Wall seconds | 388.953 | 382.765 |
| Output tokens | 25,758 | 41,374 |
| Thinking (subset) | unavailable | 38,039 |
| Fresh + read + write input | 470,756 | 144,061 |
| Cache read | 398,538 | 84,399 |
| Cache write | 72,196 | 59,654 |
| Fresh input | 22 | 8 |
| Tools | 13 | 7 |
| Requests | 11 (partial flag) | ≥4 observed; 8 client turns |

Baryframe generated 37.74% fewer reported output tokens, but reported 226.78% more input and 1.62% higher wall time. Stock restricted Read/Edit/Write only, no shell, no in-model test commands; the external grader ran inside an isolated VM. Baryframe used its normal Linux shell, guest network off. The external cap was 1,200 seconds, unlike the original 28,800-second benchmark; both completed below it. This is deliberately a product-level comparison under different tool surfaces, **not** identical conditions, not a causal claim. Stock indicative $1.3216238 is not billed. No extra run or retry was performed.

## Protocol and interpretation

- Baryframe CLI SHA-256 `6113cc26488f9b8cd9cda7a63b33d1202f1b5a1a63af34bb807da12564816feb` (released R9). Max campaign: sequential fresh per-project Alpine QEMU/WHPX VM, 384 MiB RAM, two vCPU, network off, 500 steps, actual 28,800s timeout, separate fresh subscription session. No API fallback on subscription lanes. Exact earlier native client revision not independently pinned in these summary receipts; later 5.6 pilot client 2.1.354, SHA-256 `93abcc68fac0d2ae8fd38ad83a4e87318b899e441faf9ab1403632f380bd874f`. Requested effort is recorded, not a guarantee of undocumented provider-effective configuration.
- Local task adaptation: `/app` relocated to guest project path; cargo output path and two dependency/PYTHONPATH notes; offline runner and selected dependency adaptations, exclusion of cache-only directories containing generated .pyc only. Adapted local graders (including omitted ontology root assertion) are not official Harbor grading. Earlier 1,200-second diagnostics are not in the Max series. The five task names are identifiers only; no third-party prompts, tests, datasets, solution outputs or provider logs are redistributed here.
- Cache read share = read / (uncached + write + read). API-equivalent estimates use $4/$20/$8/$0.20 per million uncached/output/write/read for Opus and $1/$3/$1.25/$0.03 for Ergo. These are the study's accounting conventions, not a current pricing declaration or provider invoice. Output includes thinking where reported; unknown reasoning is not zero. Capped/interrupted usage can be incomplete. Wall time includes relevant wrapper/client overhead; aggregate output/time is not server token throughput.
- The 25 Max records, seven High/XHigh, eight metered pilot records, 128 synthetic text turns, and two later coding arms are disjoint; the corrected Ergo subset and text checkpoints are not extra samples. Earlier published XHigh pilot is separately labeled above; other smaller Python/Rust diagnostics lack complete original receipts here and are not pooled or asserted as validated benchmark results.
- Results are descriptive. We do not claim better overall task pass rate, lower actual subscription billing, superiority to other harnesses, or formal security validation. Replicated same-model, same-effort, identical tool/runner/grader comparisons are needed for a stronger claim.

See [results.json](results.json) for full aggregate telemetry and exact text checkpoint records, including missing-value labels. All first-party measurements are transcribed from frozen engineering result records; historical external evidence is separately identified.
