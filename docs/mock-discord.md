# Local Discord API and exporter testing

No Discord account, token, server or model call is needed for local tests.
Fixtures are synthetic, validated against the official OpenAPI 3.1 schema
pinned in `vendor/discord/`. The mock implements only the GET routes used by
our exporter, not the entirety of Discord.

```sh
nix-shell
make lint
python3 scripts/mock_discord.py --port 8765 --scenario rate-limit
```

In another shell:

```sh
nix-shell
cargo run -- doctor --mock-api http://127.0.0.1:8765/api/v10
cargo run -- export --scope fixtures/discord/scope.toml \
  --archive tmp/mock-export --mock-api http://127.0.0.1:8765/api/v10
cargo run -- validate --archive tmp/mock-export/archive.json --objects tmp/mock-export
```

`--mock-api` accepts only literal loopback HTTP addresses and always uses
`mock-token`; it does not read or forward DISCORD_BOT_TOKEN. The mock rejects
other credentials. Live mode uses the fixed Discord API HTTPS endpoint and an
environment token. Redirects are disabled. Never point mock mode at a public
proxy to bypass endpoint restrictions.

Scenarios: `normal`, `rate-limit`, `failure`, `interrupt`, `no-content`,
`no-history`, `expired-media`, `missing-media`, `wrong-mime`, `truncated-media`. The fixture includes interleaved chat, explicit replies, an
attachment-only message, active and archived public/private threads, a forum
post and an inaccessible channel. Attachments are downloaded during export. Use `--metadata-only` to queue
them without fetching. `download --archive PATH` retries missing or excluded
media with optional `--max-file-bytes` / `--max-total-bytes` budgets. It also
accepts `--mock-api` for local testing. `inspect` reports declared media bytes
as a conservative estimate before download (excluding database/raw-page overhead).
Optional avatar and custom emoji fetching is deferred; original references
remain available in the raw archive.

`interrupt` returns persistent failures after the first message page. Restart
the mock with `normal` and repeat export into the same directory. SQLite commits
normalized messages and their cursor together, so resume begins at the last
durable cursor. Tests also inject an exception between record/checkpoint writes
and confirm neither survives a transaction rollback.

A completed metadata snapshot is immutable to repeated export; use a fresh
archive directory for a new observation. Scope changes on resume are rejected.
Unsupported/inaccessible discovery is reported, not counted as complete.
Export completion describes API enumeration, not attachment completion or
migration approval. A missing Message Content capability fails before creating
an archive; missing history permission cannot masquerade as an empty channel.

The mock tests exercise real sockets and the real Rust HTTP client. Schema
validation does not establish behavioral parity: live permission/access testing
and a staging migration are still release gates. REST content access can change
mid-run; the final source-access/delta check remains part of cutover.

Normalized records, coverage and raw pages are persisted incrementally. Portable
JSON generation, validation and bundle creation stream through disk indexes; see
[working-set bounds and measurements](bounded-memory.md). Source bytes and unknown Discord fields remain
in the stored API JSON pages; the normalized fields represent observed current
messages, not historical edit revisions.

## Persistent synthetic community history

The simulator is our own small Discord REST test server. It is not an actual
Discord server, Gateway implementation or complete Discord clone. It supports
only read routes used by this migration tool. No bot account or credentials are
needed, and it binds to literal loopback only.

Generate a repeatable history with explicit before/after observations:

```sh
nix-shell
python3 scripts/synthetic_history.py --output artifacts/my-guild --messages 10000 --seed 42
python3 scripts/mock_discord.py --history artifacts/my-guild/history.sqlite --snapshot before --port 8765
```

Then export it through the normal client:

```sh
target/debug/discord-migration export --scope artifacts/my-guild/scope.toml \
  --archive artifacts/my-first-export --mock-api http://127.0.0.1:8765/api/v10
```

Stop the simulator, restart it with `--snapshot after`, and export into a new
directory. The second observation adds messages, edits content, omits some
messages and denies access to a formerly accessible private thread. An exporter
cannot distinguish omission from deletion solely from absence; source truth in
the generator does not grant it that knowledge.

History covers ordinary interleaved chat, native active/archived/public/private
threads and forum posts, explicit reply chains, multiple authors, Unicode/code,
attachment-only messages and roughly a month of generated timestamps. Seed and
message count reproduce the database contents. Original small fixture messages
remain included, so `--messages 10000` produces 10,008 initial records. Generated
content is templated and does not establish model grouping quality.

Generation publishes a versioned SQLite file only after completing both
snapshots. SQLite stores separate expected grouping/change labels. Those
labels never appear in API responses. Queries use indexed channel/ID cursors,
open the database read-only and load at most one requested page. The default
history page size is 100; `--page-size 7` exercises short-page behavior. Existing
`--scenario` fault controls can be combined with history. Snapshot changes are
explicit restarts, not a claim to simulate every race in a live Discord guild.

All generated output goes to an ignored/private artifacts directory. The source
is fixed synthetic content, not scraped Discord history. Scope currently uses
the test guild ID and channel IDs defined in the original fixture; arbitrary
guild topology and Gateway events are not implemented.

## Rehearsal and future extraction

```sh
cargo build --release --locked --offline
python3 scripts/history_rehearsal.py --output artifacts/history-rehearsal --messages 10000
```

This starts and stops loopback servers, exports both observations, checks
expected message counts and verifies archived object bytes. `rehearsal.json`
records requests, disk bytes, runtime and CLI peak RSS via GNU time. Measurements
exclude generator/server memory, WAN latency, Discord rate-limit policy, human
review and target import. Failures stop the rehearsal and retain logs.

`make test-importer` additionally generates 240 messages and sends the resulting
248-message archive through real review HTTP actions, approval, bundling and
Discourse/MinIO import/verification/retry. This is still synthetic staging.

The simulator could be extracted as a standalone REST fixture/fault server once
its scenario interface settles. Keep it independently callable and free of
migration runtime dependencies. A published tool would need its own documented
route coverage, versioning/license and tests. No repository extraction or
publication has happened yet.

### Live API rate limits

The serial REST client spaces live request starts by at least 25 ms (at most
40 requests/second), below Discord's documented default global limit of 50/s.
Loopback rehearsals omit this artificial pacing. Both modes honor exhausted
`X-RateLimit-Remaining` / `X-RateLimit-Reset-After` buckets and 429 cooldowns.
`Retry-After` headers work without a JSON body; when multiple delays are present,
the client uses the longest. Fractional waits and waits over 30 seconds are
supported, with a progress message for waits of at least one second. Malformed
or unrepresentable durations fail explicitly. Four attempts remain the maximum.

All requests through one client are serialized, including retries and cooldowns.
An exhausted bucket pauses the entire client, including unrelated routes. This
is conservative and avoids maintaining bucket mappings until concurrent exports
are needed. The limiter does not coordinate separate processes or other apps
using the same bot token. CDN downloads use a separate client and are not covered
by the REST pacing policy.

Route limits are learned from responses, not hard-coded. Discord documents the
current rules at <https://docs.discord.com/developers/topics/rate-limits>.
