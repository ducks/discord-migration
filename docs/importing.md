# Import an approved bundle into Discourse staging

The importer needs Discourse `2026.11.0-latest` or newer. It calls core internals
rather than a stable API, so preflight also checks that each one it uses still
exists and accepts the arguments it passes (`importer/compatibility.rb`), and
refuses with the list of what changed. The report records the target's version
and revision. Both importer suites pass against the oldest and newest cores below;
a core between or after them that passes preflight is expected to work, not proven.

| Core revision | Date | Topic suite | Chat suite |
| --- | --- | --- | --- |
| `a594bcaabd1a6ae329f617122e3626f703539ac5` | 2026-11-05 | 20 passed | 8 passed |
| `18af05791d4f0d151ba85d10a52e2327c9093732` | 2026-12-14 | 20 passed | 8 passed |

This is a target-side Rails importer, not a REST client. Run against a disposable
or backed-up staging instance. Cutover and delta procedures are slice 010.

## Bundle

Approve the plan in the review workbench using the target's exact
`Discourse.base_url` as the target identifier, then export that revision.

```sh
discord-migration bundle --archive export/archive.json \
  --objects export --plan review-journal/plan-REVISION.jsonl --output bundle
```

The destination must not exist. The bundle contains canonical archive and plan
JSON, a separate approval record, raw API pages and downloaded objects. The
plan payload omits its approval field's value so its exact bytes hash to the
reviewed digest. The Ruby reader verifies both payload hashes and every archived
object without relying on cross-language JSON reserialization. Approval is an
operator record, not a cryptographic signature. Protect the bundle as source data.

The target needs the `sqlite3` Ruby gem for private working indexes. The test
container uses 2.9.6; the pinned Nix development shell supplies 2.6.0. Install it
for the target Ruby, then set `DISCORD_MIGRATION_SQLITE_LIB` to its `lib` directory
if Bundler does not expose it. The regular runner also accepts `--sqlite-lib PATH`.
For the dedicated test container:

```sh
~/discourse/dv/dv run --name discord-migration-test -- \
  gem install sqlite3 -v 2.9.6 --install-dir /tmp/discord-index-gems --no-document
```

Copy `importer/` and the bundle to the Discourse host. From the Rails root:

```sh
RAILS_ENV=production bundle exec rails runner /path/importer/run.rb --bundle /path/bundle
RAILS_ENV=production bundle exec rails runner /path/importer/run.rb --bundle /path/bundle --apply
```

The first command is a read-only preflight. Applying requires:

- Exact target URL and supported core revision.
- Outbound emails disabled (`disable_emails=yes`) and no active webhooks.
- Explicit existing user IDs or available, valid placeholder usernames.
- Explicit category/group mappings; referenced groups must exist.
- Target title/post limits and permitted attachment extensions/sizes.
- Secure external upload storage for attachments, with `secure_uploads` enabled
  and `secure_uploads_pm_only` disabled. Ordinary local uploads cannot safely
  stage private binary data. Text-only bundles can use a local file store.

The importer does not loosen these target settings. Test additional plugins
separately: the supported evidence is the pinned core and this adapter.

## What gets created

Each target category takes its approved name, or `<name> (Discord)` (then a
hashed name) when a top-level category already uses it, with staff-only
permissions. Its requested name/audience remain in custom fields for later
cutover. Topics holding an unreviewed uncertain grouping are tagged
`uncertain-grouping` once; removing the tag after fixing the topic survives
reruns. Tagging must be enabled and `max_tag_length` must allow the tag. Existing categories are never adopted by name. The configured groups
are the intended audience, not an instruction to expose staging content yet.
No administrator/moderator rights are copied from Discord roles.

Explicit user mappings reuse their selected account. Otherwise placeholders use
the approved username, source display name/kind, a non-deliverable deterministic
address under `discord.invalid`, `active=false`, `staged=true`, and suspension
until year 3000. No password is assigned and signup tokens are removed. These
are attribution records, not login invitations. Name matching never merges users.

Posts retain source creation times and author mappings. Original message JSON,
including edit timestamps and source links, remains in provenance. Native and
reviewed topic membership is preserved. Attachments use Discourse's upload
pipeline with a secure context from creation; they are attached to the resulting
post for access control. Missing reviewed content/media gets an explicit marker.

Link/reply conversion and rendering reconciliation are documented in [fidelity](fidelity.md). Empty source
messages get an explicit marker because Discourse requires a body. Generated
attachment markup is checked against the target post limit before that post is
created; a failure leaves earlier committed records resumable, not rolled back
as a whole migration. A changed approved bundle needs the delta workflow.

## Resume and validation

Source markers are namespaced by guild and archive identity. Target records and
checkpoints share PostgreSQL transactions, and a lineage advisory lock prevents
concurrent import runs. The same approved bundle can be rerun. Changed bundles,
modified post bodies/ownership/category membership, duplicate markers, changed
staging permissions and missing/public attachment references fail explicitly.
Never delete markers to force a retry.

A JSON result reports source-to-target user/category/post IDs. Completion is also
stored in `PluginStore`. This is an import staging report, not release approval.
An interrupted external upload may leave an unreferenced private storage object;
binary cleanup/recovery requires the later reconciliation procedure.

## Tests

Use `nix-shell --run 'make test-importer'` with a disposable dv container. The
default, `discord-migration-test`, stays at the minimum revision; a second
container on current core `main` covers the other end of the range.
`DISCORD_MIGRATION_TEST_AGENT` overrides the container name; `DV_BIN` overrides
the dv executable. The command copies only synthetic fixtures and runs RSpec in
the test database. It does not reset other containers or their databases.

Tests exercise the actual import framework and PostgreSQL, including rollback
between post creation and checkpoint, repeat runs, ownership/dates, guest and
ordinary-user visibility, blocked outbound webhooks, and read-only preflight.
A short-lived loopback MinIO process proves private upload creation before a
post exists, anonymous HTTP 403, archived byte integrity, no email/post-alert
jobs, and upload reuse on resume. No cloud account or Discord key is needed.

The importer indexes source collections and target references on temporary disk.
It streams reports to stdout and keeps only summary counts in the completion
checkpoint. Library callers should stream reports with `JsonStream.write` and
close both importer and bundle when finished. Indexed record reads return copies;
fixture edits must explicitly assign the edited record back to its collection.

SQLite memory budgets can be adjusted for the target machine using the same
[environment settings](bounded-memory.md#configuring-sqlite-memory) as the exporter.
Set them in the environment of the Rails process; an export machine's environment
is not carried inside the bundle.

## Claiming placeholder accounts after cutover

Placeholders are staged, suspended accounts without a usable email, so a member
cannot log in as one. Enable core's Discord login (`enable_discord_logins`) when the
site goes live. When a member signs up with it, core does not reuse the placeholder:
it treats staged accounts as unregistered at Discord login and only reuses them by
email. The member gets a new account linked to their Discord user ID.

`importer/claim_run.rb` connects the two. It finds placeholders whose recorded
Discord user ID now belongs to a non-staged account through core's Discord login and
merges each placeholder into that account with core's `UserMerger`: posts, likes and
other history move, and the placeholder is deleted. Discord proves the identity;
names and emails are never compared. The import marker and checkpoint move to the
member's account, so rerunning the importer does not recreate the placeholder.

```sh
RAILS_ENV=production bundle exec rails runner /path/importer/claim_run.rb          # dry run
RAILS_ENV=production bundle exec rails runner /path/importer/claim_run.rb --apply
```

It is idempotent and only touches staged accounts carrying this importer's marker.
Run it on a schedule (for example every few minutes) for a period after cutover,
so members see their history shortly after signing up. Only run it after cutover:
merging rewrites mentions of the placeholder username in post bodies. Core has no
login hook or workflow action that merges users, so this step needs server access,
like the import itself.
