# Deterministic draft plans

```sh
cargo run -- plan --archive fixtures/archive.json --output /tmp/discord-plan.jsonl
cargo run -- validate --archive fixtures/archive.json --plan /tmp/discord-plan.jsonl
```

Output must not exist. The archive and attachment bytes are never edited.
`--config migration.toml` optionally supplies:

```toml
gap_seconds = 1800
native_only = false
max_post_chars = 32000
max_topic_posts = 10000

[overrides]
# Exact source ID -> operator-selected conversation name; names are channel-local.
"18446744073709551613" = "release discussion"

[exclusions]
# Explicit source ID -> reason, preserved in the plan.
# "18446744073709551615" = "excluded by operator"
```

Native threads map to a single topic with the source title. Same-channel replies
rejoin the previously assigned source conversation even after a long gap. Other
messages use a time-gap baseline. It deliberately does not infer conversational
meaning: A/B/A interleaving without reply references can still merge unrelated
subjects. That is the measurable baseline for the decision-model experiment.
Manual overrides can separate or join nonadjacent messages without changing
their original bodies or timestamps. Cross-channel replies remain references;
they never merge topic membership. `native_only` leaves unthreaded assignments
flagged for review instead of claiming a useful inferred boundary.

Discord system notices that describe structure are excluded automatically with a
recorded reason: member join notices (type 7) and thread start notices (type 18), which
Discord posts in the parent channel under the thread's own ID. The thread itself still
becomes its own topic. An operator exclusion or manual assignment for such a message
takes precedence.

Messages that only acknowledge are excluded the same way, as "acknowledgement only":
a whole text of "+1", "thanks" and its variants, "lol", "nice" or "gg", or only
emoji, with nothing attached. Short answers such as "yes", "ok" or "same" stay,
since they can answer a question. Set `exclude_acknowledgements = false` in the
planning config to keep them all. Reactions are the native home for these once
they are imported.

The plan records why each message was assigned and accounts for every message
exactly once, including explicit exclusions. Missing source references,
unavailable media/content, unsupported message kinds, unreviewed mappings and
target size limits appear in `unresolved`. Oversized messages/topics are blocked
for explicit splitting, never truncated. Titles for ordinary groups are neutral
channel/date labels. No model is called.

Optional `[categories."SOURCE_CHANNEL_ID"]` mappings contain `target_key`,
`name`, `audience` (matching the source archive audience identifier), `public`,
and `target_group_ids`. `target_key` allows several source channels or forum
threads to target one category, but their target audience policies must match.
Restricted mappings require real target group IDs. No default audience or
identity mapping is silently approved.

Optional `[identities."SOURCE_AUTHOR_ID"]` entries use either
`kind = "existing"` with an explicit `target_user_id`, or `kind = "placeholder"`
with a unique `username`. Target existence, account-claiming and permission
verification are importer/review responsibilities. The planner does not guess
identity from display names or synthesize emails.

Plans are drafts until approved in the [review workbench](review.md). Removing an
unresolved string by hand does not permit structurally missing identity/media
or incomplete-source data to pass approval validation.
