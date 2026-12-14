# Discord history into Discourse chat

Create a chat plan using the same archive and mapping config as topic imports:

```sh
discord-migration plan --archive archive.json --config mappings.toml --destination chat --output chat-plan.jsonl
```

Alternatively set `destination = "chat"` in the planning TOML. Review, approve and
bundle using the existing workflow. The review header displays the destination.
It is included in the plan hash; changing it requires a new review and approval.
The target runner selects the adapter from the approved bundle:

```sh
RAILS_ENV=production bundle exec rails runner importer/run.rb -- --bundle /private/bundle
RAILS_ENV=production bundle exec rails runner importer/run.rb -- --bundle /private/bundle --apply
RAILS_ENV=production bundle exec rails runner importer/run.rb -- --bundle /private/bundle --verify
```

An optional `--destination chat` on the runner asserts the approved destination;
it cannot override it. Native IntermediateDB conversion supports topic bundles
only and rejects chat bundles.

Enable chat and public channels, disable outbound email and active webhooks, and
set `chat_channel_retention_days = 0` before importing historical messages. The
adapter checks these conditions without changing site settings. Keep retention
disabled for as long as this history must remain available. Private attachments
require the same secure external storage setup as topic imports.

Each mapped non-thread source channel becomes a chat channel, including empty
mapped channels. Discord threads become chat threads under their parent channel.
Map each thread and its parent to the same target category key and group policy.
Their source audiences must match. Discourse chat threads cannot enforce a
separate private audience, so a narrower Discord thread is refused rather than
made visible to the parent channel's audience.

All categories start staff-only. Channels do not auto-join users. Staged accounts
remain inactive and suspended. After reviewing the imported content, apply the
reviewed category permissions manually and use `--audit-audience`. The importer
does not publish channels automatically.

Messages preserve author and original date. A thread's first included message
becomes its Discourse thread root; excluded or unavailable original starters are
not fabricated. Same-channel, same-thread replies become native replies. Other
references remain links or explicit unavailable-reference text. Existing fidelity
handling preserves unsupported interactions as metadata, not native reactions or
polls. Explicit message chunks are supported. Configure `max_post_chars` for the
target chat message limit; the writer also checks the final rendered body and
cooked HTML limits, including metadata and attachments.

Chat skips inferred conversation grouping and forum topic-post limits. Review
still supports mappings, exclusions, acknowledgements and message splitting.
Conversation rename/move/merge actions are rejected because chat retains source
channel structure. This release selects one destination for the whole plan.

Run `nix-shell --run 'make test-chat-importer'` for real Rails and private-storage
checks in the dedicated `discord-migration-test` container. The writer uses the
same pinned Discourse revision and indexed target lookup as the topic adapter.
See [memory budgets and measurements](bounded-memory.md).

Fresh exports label public and announcement threads with their parent's source
visibility audience, as specified by [Discord's thread permissions](https://github.com/discord/discord-api-docs/blob/main/developers/topics/threads.mdx#public--private-threads).
Private threads retain distinct audiences. Old archives are not rewritten; create
a fresh snapshot if its public threads have the older per-thread audience labels.
The synthetic packaged chat rehearsal explicitly excludes the private-thread
message and records that exclusion in its reviewed plan and evidence.
