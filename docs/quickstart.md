# Quickstart

Moves a Discord server's history into a Discourse site: each channel becomes a
staff-only category, conversations in it become topics, and members become
placeholder accounts they can claim later by logging in with Discord.

This is alpha software. It has run end to end against a test server, not a real
community yet. Read [Known limits](#known-limits) before using it on anything
you care about, and run it against a backed-up or disposable Discourse first.

## What you need

- **A Discord bot** in the server, with the Message Content intent enabled and
  View Channel plus Read Message History on every channel you export. Put its
  token in `DISCORD_BOT_TOKEN`.
- **A Discourse site on core `2026.11.0-latest` or newer**, with shell access
  to run `rails runner` and the `sqlite3` gem available to its Ruby. See
  [importing](importing.md#bundle).
- **For model grouping:** an OpenAI-compatible chat endpoint and key, ideally one
  you run yourself. `fixtures/grouping/self-hosted.toml` reads them from
  `LLM_ENDPOINT` and `LLM_API_KEY`. Message text is sent to that endpoint, so use
  a provider you are allowed to send the community's content to. Without a model, `plan` groups by time gaps and threads instead.
- This repository's toolchain: `nix-shell`, then `cargo build --release --locked`.
  The commands below assume `discord-migration` is the built binary.

## 1. Export

List the channels to migrate. With Discord's Developer Mode on, right-click a
server or channel and choose Copy ID. Threads and forum posts under these
channels are discovered automatically.

```toml
# scope.toml
guild_id = "123456789012345678"
channel_ids = ["234567890123456789", "345678901234567890"]
```

```sh
discord-migration doctor
discord-migration export --scope scope.toml --archive export
```

`export/archive.json` and the downloaded attachments are the source of truth
for everything after this. Keep them private. Rerunning resumes an unfinished
export. A channel the bot cannot read is recorded as inaccessible, not empty.

## 2. Group conversations into topics

```sh
discord-migration group --archive export/archive.json \
  --config fixtures/grouping/self-hosted.toml \
  --records records --output plan.jsonl --report group-report.json \
  --live --allow-model-content
```

The model reads each message with its recent channel context, decides which
conversation it belongs to, and titles new conversations. A second pass then asks
whether each topic continues an earlier one, rejoining conversations the first pass
split. Every request and answer is saved under `records/`, so the same command
without `--live` replays the run offline. Calls stop at one per message
(`--max-calls`) and at
`--max-cost` dollars where the provider reports cost.

To describe the server to the model, copy the config and add a line such as
`community = "Support and development chat for an open source database"`. See
[grouping](grouping.md) for other providers, such as OpenRouter, and settings.

Without a model, use the deterministic planner:

```sh
discord-migration plan --archive export/archive.json --output plan.jsonl
```

Policies such as placeholder accounts, staff-only categories and acknowledgement
exclusion are on by default. A planning TOML passed with `--planning` (to `group`)
or `--config` (to `plan`) can change them; see [planning](planning.md).

## 3. Review and approve

```sh
discord-migration review --archive export/archive.json --plan plan.jsonl --journal review
```

Open the printed URL; it only listens on 127.0.0.1. The defaults leave nothing
that needs a decision, so a review can be as short as approving. Use it to:

- move, split or merge messages where grouping went wrong;
- map channels to existing categories instead of new staff-only ones;
- map Discord members to existing Discourse accounts instead of placeholders.

Messages the model was unsure about do not block approval. Their topics import
tagged `uncertain-grouping` for staff to check in Discourse.

To approve, enter the Discourse site's exact base URL (for example
`https://forum.example.org`) as the target identifier and your name as reviewer,
click **Approve revision**, then **Export revision**. The approved plan is
written to `review/plan-REVISION.jsonl`. Any later edit clears the approval.

## 4. Bundle

```sh
discord-migration bundle --archive export/archive.json --objects export \
  --plan review/plan-REVISION.jsonl --output bundle
```

The bundle holds the archive, the approved plan and every attachment, with
hashes the importer verifies. Copy it and the `importer/` directory to the
Discourse server.

## 5. Import

Before applying, the site needs outbound email disabled (`disable_emails=yes`), no
active webhooks, and tagging enabled if any topic is uncertain. Bundles with
attachments also need secure uploads on external storage. The preflight checks all of this and changes nothing.

From the Discourse Rails root:

```sh
bundle exec rails runner /path/importer/run.rb --bundle /path/bundle            # preflight
bundle exec rails runner /path/importer/run.rb --bundle /path/bundle --apply
```

The import is resumable: rerunning the same bundle continues where it stopped
and creates nothing twice. Everything lands in staff-only categories with the
original authors and timestamps. Check the `uncertain-grouping` tag, fix topics
by moving posts, and remove the tag when done. Open categories to members when
you are satisfied.

## 6. Let members claim their accounts

After the site goes live, enable Discord login (`enable_discord_logins`). Members
who sign up with Discord get a new account; this merges their placeholder and
its posts into it:

```sh
bundle exec rails runner /path/importer/claim_run.rb            # dry run
bundle exec rails runner /path/importer/claim_run.rb --apply
```

Run it on a schedule for a while after launch. Matching uses the Discord user ID
proven by login, never names or emails. See [importing](importing.md#claiming-placeholder-accounts-after-cutover).

## Known limits

- Only tested on a seeded test server (143 messages). Grouping quality, review
  load and model cost on a real community are unmeasured.
- On that server about a third of topics were tagged `uncertain-grouping`.
- Tested on core from 2026-11-05 and 2026-12-14. Newer cores are checked at
  preflight for changes to the internals the importer uses.
- Reactions are not imported. Discord's channel categories are not used; each
  channel becomes its own category.
- Attachments require secure uploads on external storage (S3 or compatible).
- Ordinary channel chat imports as topics; Discourse Chat as a destination is
  experimental ([chat](chat.md)).
- Changes in Discord after the export need the [delta workflow](cutover.md).
