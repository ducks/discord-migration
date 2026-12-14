# First live Discord rehearsal

Use the Ruby staging importer for the first end-to-end trial. The controlled native
artifact loader is also synthetic-tested, but requires the approved source bundle
and pinned runtime described in [intermediate loading](intermediate.md).
Everything below uses a private test guild and a disposable Discourse target.

## Prepare a synthetic guild

Create the guild manually in Discord. Install a bot you control with Message
Content access enabled. For seeding it needs Manage Channels, View Channel,
Send Messages, Read Message History, Attach Files, Create Public Threads,
Send Messages in Threads and Manage Threads. Permission overwrites must be
allowed by the bot's guild permissions. Use a dedicated bot token for the run.
Export-only access needs fewer permissions; seeding is a separate write tool.

The seeder creates a category restricted to the bot and guild administrators,
two text channels with interleaved conversation/reply chains and formatting,
one text attachment, and a public thread inside the restricted channel that it
archives after posting. It does not touch existing channels or delete anything.
The operator must be a guild administrator to inspect this restricted fixture.

Preview requires no credentials, writes nothing and makes no network requests:

```sh
nix-shell
python3 scripts/seed_discord.py --guild GUILD_ID --messages 24
```

Once the preview is correct, export `DISCORD_BOT_TOKEN` in your shell and apply:

```sh
python3 scripts/seed_discord.py --guild GUILD_ID --messages 24 \
  --apply --confirm-guild GUILD_ID --output artifacts/live-seed
```

The ID must match exactly. Counts are limited to 4-500 base messages plus three
thread messages. The default creates 27 authored messages. All authors are the
bot, timestamps are current, and mentions are suppressed. No fake human accounts
or backdated history are created. This does not test real member identity
mapping, private-thread membership, forum channels or representative grouping.
Those remain separate scenarios with real authorized participants.

`seed.json` records every create/update before sending and saves returned IDs
and desired content. Keep this file private along with the exported archive.
Completed operations are reused when rerun with the same arguments. A dropped
response, crash during a write, or rejected write leaves an explicit in-flight
entry. The tool refuses to guess whether it succeeded. Inspect the Discord guild
and the recorded request before manually reconciling that entry; do not simply
delete the journal or rerun in a fresh directory, which could create duplicates.
No automatic destructive cleanup is provided. A second process using the same
output directory is refused by a SQLite lock.

The seeder spaces live requests by 25 ms and obeys response cooldowns. Only 429
responses are retried, at most four attempts; ambiguous transport/5xx writes
are not retried. Redirects are refused. It never sends the live token to a custom
endpoint: `--mock-api` is loopback-only and always uses `mock-token`. Seed and
export processes do not coordinate rate limits, so run them sequentially.

## Export and reconcile the fixture

```sh
cargo build --locked
./target/debug/discord-migration doctor
./target/debug/discord-migration export \
  --scope artifacts/live-seed/scope.toml --archive artifacts/live-export
python3 scripts/seed_discord.py --guild GUILD_ID --output artifacts/live-seed \
  --verify-archive artifacts/live-export/archive.json
./target/debug/discord-migration validate \
  --archive artifacts/live-export/archive.json --objects artifacts/live-export
```

Reconciliation checks authored message IDs, content, authors, reply relationships,
attachment hashes and actual archived bytes, complete coverage, and archived-thread
discovery. Discord-generated system messages are allowed; unexpected authored
messages fail. It does not prove guild-wide permission isolation or model quality.
Do not seed again into the same channels after starting a snapshot. Use a new
archive directory for a later snapshot.

## Labelled grouping scenario

`scripts/seed_grouping.py` seeds a second, independent fixture for measuring
conversation grouping. It creates a restricted `dm-rehearsal` category with
`dm-interleaved`, `dm-support`, `dm-planning` and `dm-media` and four public threads,
then posts 145 hand-written messages from 22 conversations, woven by turns so topics
interleave. Two topics are revived later with a reply to their opening message, two
messages deliberately span topics, two messages are edited, one is deleted, and the
media channel carries generated PNG, PDF, text and a 3 MiB log attachment. Every
message is labelled with its conversation in the plan, so scoring does not depend on
a model judging another model. The same journal and write rules as above apply.

```sh
python3 scripts/seed_grouping.py --guild GUILD_ID          # preview, no network
python3 scripts/seed_grouping.py --guild GUILD_ID --apply --confirm-guild GUILD_ID \
  --output artifacts/dm-seed
./target/debug/discord-migration export --scope artifacts/dm-seed/scope.toml \
  --archive artifacts/dm-export
python3 scripts/seed_grouping.py --guild GUILD_ID --output artifacts/dm-seed \
  --verify-archive artifacts/dm-export/archive.json --corpus artifacts/dm-export/corpus.json
./target/debug/discord-migration evaluate --corpus artifacts/dm-export/corpus.json \
  --split development --output artifacts/dm-baseline.json
```

The corpus labels unthreaded channel messages only; native-thread messages and
Discord system notices are null, so the score measures grouping rather than thread
structure. Score a model run with `evaluate --run dm-grouping=REPORT`, where REPORT
is the `--report` file from `group`. Personas are message text from one bot author,
so author identity carries no signal here.

Add `--personas` to seed, verify and score the same conversations in a parallel
`dmp-*` category with one webhook per persona per channel, so authors are distinct
IDs; the corpus case is `dmp-grouping`. Webhooks cannot reply, so reply lines stay
bot posts with the name in the text. The bot needs Manage Webhooks. The webhooks
are deleted when seeding completes, which revokes the tokens kept in the journal.

## Review and import

Follow [planning](planning.md), [review](review.md) and [importing](importing.md).
Keep grouping deterministic/manual initially. Map the bot to a placeholder or an
explicit test identity. Confirm every proposed topic, acknowledge only inspected
losses, and approve against the disposable target URL. Use staff-only staging.

Retain the source archive, seed journal, review journal, approved bundle,
preflight report, target verification report and backup/restore evidence together.
Inspect the imported formatting, links and attachments in the browser, then rerun
verification and the importer to check idempotence. Exercise allowed/disallowed
users before approving the final audience. Never treat synthetic acknowledgements
from `scripts/replay.py` as approval for a real archive.

## What has already been checked locally

- HTTP seed -> actual exporter -> fixture reconciliation, including attachment bytes.
- Seeder preview, explicit guild confirmation, redirect rejection, rate-limit retry,
  lost-response ambiguity, completed-run reuse and changed-recipe rejection.
- The full existing 248-message export/review/bundle/Rails/private-MinIO replay.
- PostgreSQL dump, SIGKILL at category/post stages, resume, restore and counts.
- Native SQLite conversion, actual reader/placeholder resolution and controlled Rails target loading.

See [release gates](release.md) for the remaining live-source, target-provider
and model-quality gates.

API references: [channels](https://docs.discord.com/developers/resources/channel),
[messages](https://docs.discord.com/developers/resources/message),
[guild channels](https://docs.discord.com/developers/resources/guild#create-guild-channel),
[rate limits](https://docs.discord.com/developers/topics/rate-limits).
