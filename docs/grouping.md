# Contextual grouping experiment

The grouping engine considers several ongoing conversations. Native threads,
manual assignments and explicit same-channel reply chains take precedence over
inference. Recent candidate groups contain original opening/recent messages,
author IDs, times and reply references. Up to eight candidates and three excerpts
per candidate are included; excerpt truncation and omitted candidate counts are
recorded. Each request also carries `preceding`: the `context_messages`
(default 10, at most 50) channel messages just before the current one, oldest
first, each labelled with the conversation it joined (a candidate choice, or
`other`). Reading the channel as a stream is how short replies such as "yeah that
fixed it" get placed. Requests are capped at 48 KB for the decisions protocol and
160 KB for chat. A direct reply can rejoin a group outside the recent window. A time
window alone does not certify a new subject: when older groups exist but none
are eligible, the boundary requires review.

```sh
# Offline replay: no credentials or network needed; missing records abstain.
cargo run -- group --archive fixtures/evaluation/interleaved.json \
  --config fixtures/grouping/scaledown.toml --records tmp/records \
  --output tmp/grouped.jsonl --report tmp/grouped-run.json

# Add --live --allow-model-content only for a source authorized for that provider.
# Supply OPENROUTER_API_KEY through the environment, never flags or config files.
```

Optional `--planning FILE` supplies deterministic exclusions, mappings and manual
pins. Grouping TOML accepts `model`, `protocol` (`decisions` or `chat`), `threshold`,
`max_candidates`, `recent_seconds`, `excerpt_chars` and `context_messages`. Requests
include only the settings that shape what the model is shown (`max_candidates`,
`recent_seconds`, `excerpt_chars`, `context_messages`), so changing those invalidates recorded decisions. The `threshold`
is applied to the answer afterwards and is not sent, so a recorded run can be
rescored at another threshold by replay; decisions after the first assignment that
changes still need new calls, because later candidates differ. Requests are
versioned `conversation-v5`; earlier records no longer match. With the chat protocol
the same decision also titles the conversation; see [Titles](#titles).

ScaleDown Classify uses OpenRouter's `/api/alpha/decisions`, with a `state.text`
input and named choice question. The chat adapter uses `/api/v1/chat/completions`
and a constrained JSON response. These are intentionally separate wire formats.
Reference: https://openrouter.ai/docs/cookbook/building-agents/detect-agent-loops-with-scaledown

Model probabilities and chat self-assessed confidence are **not interchangeable
or proven calibrated**. The default 0.85 threshold is an experimental setting,
not an established quality guarantee. Invalid choices, low scores, ambiguous
answers, unavailable context and provider failures leave the message unassigned
in evaluation and visible in a provisional singleton topic in the draft. By
default (`uncertain_policy = "tag"` in the planning config) a model abstention
does not block approval: the importer tags its topic `uncertain-grouping`, and
staff move or merge it in Discourse after import. Provider failures, replay
mismatches and exhausted budgets are not judgements and always need review.
`uncertain_policy = "review"` makes every uncertain message block approval until
confirmed. An uncertainty never deletes the original message.

Records contain the exact request, hash, raw response/error and elapsed time.
Replay checks exact binding and never calls the provider. Live mode reuses an
existing matching record; recorded cost includes those historical calls and is
not a claim of newly billed spend. Files are private and never overwritten.
Requests are serial, bounded to 48 KB, with 45-second timeouts. A rate-limited
request (HTTP 429) costs nothing, so it is retried up to four attempts, honouring
`Retry-After` (capped at 60 seconds) or backing off 1, 2 and 4 seconds. If it is still
limited, that message is left uncertain, nothing is recorded, and later messages
continue; rerun to retry it. Every other failure is recorded and not retried.
Grouping TOML can also point the chat protocol at another OpenAI-compatible
provider: `endpoint` (https only) or `endpoint_env` (the name of an environment
variable holding it, so internal hosts stay out of config files), `api_key_env`
(default `OPENROUTER_API_KEY`), `max_tokens` (default 1024; reasoning models need
more), an `[extra_body]` table merged into each request verbatim (for example
`temperature`, OpenRouter's `reasoning` or vLLM's `chat_template_kwargs`),
`requests_per_second` to pace calls on a shared provider, and `unpriced = true` for
providers that report no cost. Unpriced runs continue and report total cost as
unknown, so only `--max-calls` bounds them. Unset options are omitted from the
request hash, so earlier records still replay.

`--max-calls` is a hard call-count limit; it defaults to the archive's message
count, one decision per message at most. `--max-cost` stops subsequent calls after
the reported threshold; a single call may cross that threshold.
Missing usage cost halts further calls and reports total cost as unknown.

`--output` is the draft plan; `--report` is a `Run` record accepted by the
benchmark prediction format. Neither writes to Discourse. The review/approval
and target-side importer remain independent stages.

## Titles

With the chat protocol each decision also returns a title. Starting a conversation
names it; continuing one may return a better title once the subject is clearer,
or an empty string to keep the current one. Candidates show their current title.
Titles from uncertain or rejected decisions are ignored, and an unusable title
(outside 15 to 100 characters, control characters, too little text) is dropped,
leaving the `<channel> - <time>` fallback. Topics no decision touched, such as a
channel opener with no later model call, keep the fallback too.

Set `community` in the grouping config to one or two sentences about the server
(at most 500 characters) to give the model context for its subjects.

On the rehearsal export (2026-12-13, self-hosted Qwen Flash-Next, 0.75): titles
for 26 of 30 topics, such as "SSO login loop caused by http callback URL". Pair
precision and recall were .943 / .783 with titles and .953 / .739 with a community
description, against .967 / .755 before titles: single runs, within run-to-run
noise.

A fresh run on 2026-12-14, after excluding pure acknowledgements, scored 1.00 / .747
with no false merges (31 topics, 95 calls, 10 topics tagged `uncertain-grouping`).
Also a single run.

## Merge pass

The per-message pass rarely joins unrelated conversations but often splits one that
drifts or is interrupted: each piece looks like a reasonable topic, so splits hide
well and cost recall. A `[merge]` table in the grouping config adds a second pass.
Each inferred topic, in order of its first message, is shown with up to
`candidates` (default 4) earlier topics of its channel still active within
`recent_seconds`, each as its title plus opening two and latest messages (`messages`,
default 8). The model answers `separate` or the candidate it continues, with a
confidence and optionally a title for the combined conversation. A join needs
`threshold` (default 0.85), set above the per-message threshold because a wrong
merge mixes conversations.

Topics only ever join whole; no message moves on its own. Native threads and manual
assignments are never offered. An uncertain message whose topic joins another, or is
joined, is placed and loses its `uncertain-grouping` tag. A failed call leaves its
topic separate, the pre-merge state, and is counted in the command's `merge` summary.
Merge requests are versioned `merge-v1` and recorded under `records/merge/`, keyed by
the topic's first message, so they replay like the first pass. The pass needs the chat
protocol and makes at most one call per topic.

On the rehearsal export (2026-12-14, self-hosted Qwen Flash-Next, three runs over the
same recorded first pass): pair recall rose from .747 to .820-.843, with precision
1.00, 1.00 and .970 (one wrong merge of 10 pairs). 23 decisions per run, 2 or 3
merges; topics fell from 31 to 28-29 and topics tagged `uncertain-grouping` from 10
to 7-9. Clear splits (a follow-up question, a talk proposal after its CFP) were
rejoined in every run at .82-.95. The remaining errors were all in the planning
channel, seeded with conversations that refer to each other and a message spanning
two of them; there confidence did not separate right from wrong joins (a wrong one
at .92, a right one at .65), so lowering the threshold trades one for the other.

## Synthetic wire smoke test, 2026-11-05

Both live adapters completed three calls on the four-message development fixture.
No private Discord data was sent. Recorded costs: ScaleDown $0.00008368,
GPT-4.1 Mini $0.0005184. Mini produced the expected two interleaved groups.
ScaleDown's selected-label probabilities were below the fixed threshold for all
three decisions, so it abstained and left four provisional topics for review.
The first top-ranked ScaleDown label would also have incorrectly joined a new
subject, demonstrating why lowering the threshold blindly is inappropriate.

This validates the API boundary and abstention path, not model quality on real
communities. The providers did not see identical later candidate sets because
their earlier decisions diverged. Do not treat this single development fixture
as a representative benchmark or calibrated confidence comparison. Private raw
records are in `tmp/model-smoke/`. No prompts were tuned on held-out examples.

The production `group` command indexes assignments, candidate traces, topic
membership and recent conversation metadata in SQLite. Each request loads at
most eight candidates, with their first and two latest messages. Complete topic
histories and run reports stream from the index. Explicit replies still resolve
outside the recent window, and uncertain assignments remain provisional.

Grouping and planning configuration files are limited to 1 MiB. Replay records
are read with a 2 MiB cap before parsing; live responses retain their 1 MiB cap
and requests their 48 KB cap. These safety bounds are separate from the
[configurable SQLite budgets](bounded-memory.md#configuring-sqlite-memory).

## Indexed grouping measurements, 2026-11-08

| Records per family | Many-channel CLI peak KiB | One-conversation engine peak KiB |
| --- | --- | --- |
| 1,000 | 12,148 | 8,148 |
| 10,000 | 18,284 | 15,276 |
| 100,000 | 28,788 | 22,392 |

At 100,000 records the runs took 61.512 and 45.320 seconds respectively. Each
runs in a separate process and streams its plan and assignment/candidate report.
The many-channel case needs no model decisions. The long-conversation case uses
the production grouping engine with an offline decider that always continues the
single candidate and checks the production request-size budget. This exercises
bounded context as the topic's history grows; it does not measure provider
latency or model quality. Replay compatibility, candidate truncation, abstention
and call budgets are covered by tests with recorded responses.

See [measurements](measurements/20261108-bounded-grouping.json) and
`scripts/bounded_grouping_benchmark.py`. No live model requests were made.

## Self-hosted model

There is no default provider: `group` always takes `--config`. To keep community
history on a server you run, use `fixtures/grouping/self-hosted.toml`: an
OpenAI-compatible endpoint (for example vLLM) serving an open-weight model, here
Qwen Flash-Next at threshold 0.75, temperature 0, paced at two requests per second.
Set `LLM_ENDPOINT` and `LLM_API_KEY`, then run `group --live --allow-model-content`.
Replay needs neither variable. Built-in field defaults name no provider, so a
partial config file never reaches an endpoint it did not name.

Measured with that model on synthetic data only, three runs per setting (pair precision / recall):
the interleaved `dm-grouping` scenario scored 1.00 / 0.75-0.82 with no false
merges, and a 500-message, 50-conversation inbox dataset scored 0.99-1.00 /
0.82-0.86. Without the preceding channel messages the same model scored 0.96 / 0.56
on the inbox set. Lower thresholds raise recall but reintroduce false merges on the
interleaved scenario, and temperature 0 does not make runs reproducible, so judge
any change on repeated runs. Distinct webhook authors (`dmp-grouping`) scored the
same as names in message text. None of this is calibrated against real community
history.
