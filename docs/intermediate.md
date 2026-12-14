# Offline conversion to Discourse IntermediateDB

This path produces Discourse's native **migration interchange SQLite schema**.
It does not generate production PostgreSQL SQL, restore a Discourse backup,
boot Rails or write to a running site. Target loading is a separate operation.

## Run

Start with an approved portable bundle from the existing archive/review flow:

```sh
nix-shell
cargo build --locked
python3 scripts/convert_intermediate.py \
  --bundle artifacts/approved-bundle \
  --output artifacts/discourse-converted \
  --validator target/debug/discord-migration
```

The validator can also be an installed `discord-migration` binary on PATH.
`validate-bundle --bundle PATH` independently validates detached approval,
accounting and object integrity. Conversion rechecks approval and source bytes
before publishing. The destination must not exist; its parent must exist.
Python uses only its standard library. Neither Discord access nor a Discourse
checkout is needed to convert: the native SQL schema is vendored and pinned.

Output:

| File | Contents |
| --- | --- |
| `intermediate.db` | Native users, categories, topics, posts, upload sources and deferred embed rows |
| `mappings.db` | Native explicit source-user to existing-target-user mappings, when approved |
| `manifest.json` | Schema revision, approval/target binding, counts, file hashes, intended audiences, source channel/media metadata and accepted losses |
| `provenance.json` | Exact source message ID and original fields for each target post part |

Downloaded media is embedded in native `upload_sources.data` BLOBs, written in
64 KiB chunks and checked against its archived size/hash. This makes the database
portable without absolute paths or expiring CDN URLs. It duplicates media bytes
from the source bundle, so provision space for both. Only attachments used by
included messages are materialized; unavailable attachments remain visible text
and their accepted losses stay in the manifest.

Original IDs are namespaced strings. Numeric-looking unsigned Discord IDs can
otherwise be rounded by SQLite's NUMERIC affinity. Reviewed message parts get
stable suffixes, chronological post numbers and original content in
`posts.original_raw`. Shared target category keys produce one category; conflicting approved names
for the same key must be resolved before conversion.

Links, mentions and uploads use native placeholder/linkage rows; their target
IDs/URLs resolve later. Code blocks and lines with inline code remain untouched,
matching the existing conservative fidelity policy. Unsupported Discord metadata
is retained in text. Input containing U+E000 is rejected explicitly because the
native resolver strips unknown placeholders with that delimiter. Native importer
support for spoilers and other rendering remains a target qualification check.

## Target loading

The native schema/reader/resolver is pinned to Discourse
`96ce8d44401a8a568ecc71561c26dca8ec6bfeb8` (see `vendor/discourse/schema.json`
for the exact revision). The controlled artifact loader reuses our tested Ruby
target writer and its core compatibility check ([importing](importing.md)). It reads converted
post bodies and BLOB uploads, resolves native placeholders with the pinned
upstream resolver, and retains the writer's account staging, staff category
grants, private uploads, notification suppression, checkpoints and reconciliation.

The original approved bundle is required as the source of authority. Preparation
regenerates the conversion and compares the schema and every row, normalizing
only random placeholder nonces. It compares media BLOB bytes in chunks and rejects
modified native data even when an artifact's checksums have been recomputed.
Prepared copies contain both the bundle and artifact with a file-hash receipt;
the target verifies that receipt before writes. Provision space for these copies.

```sh
python3 scripts/prepare_native.py \
  --bundle artifacts/approved-bundle --artifact artifacts/discourse-converted \
  --output artifacts/native-prepared --validator target/debug/discord-migration
python3 scripts/native_runtime.py --core ~/discourse/discourse \
  --output artifacts/native-runtime
```

The runtime helper requires a clean checkout at the schema pin. It copies the
upstream core and resolver with their license and checksums. On the target, install
`extralite-bundle` 3.1.1 for its Ruby version and make its `lib` directory available
via `--sqlite-lib` if it is not already on the Ruby load path. Copy the importer,
prepared input and runtime into the pinned disposable Discourse target. The
working index additionally requires `sqlite3`, as described in
[import setup](importing.md). Set `DISCORD_MIGRATION_SQLITE_LIB` or pass
`--index-sqlite-lib /path/to/sqlite3/lib`; this is separate from the pinned native
reader's `--sqlite-lib` path. Then run:

```sh
RAILS_ENV=production bundle exec rails runner /path/importer/native_run.rb \
  --prepared /path/native-prepared --runtime /path/native-runtime \
  --sqlite-lib /path/to/extralite-bundle-3.1.1/lib
# Repeat with --apply to import, --verify to reconcile, or --audit-audience.
```

The first command is read-only preflight. Approval must match the target's exact
base URL. The target must have outbound email disabled, no active webhooks, and
secure external uploads when importing media. Placeholder accounts are staged,
inactive and suspended; approved existing IDs must exist. Categories start with
staff-only grants. Final audience auditing is read-only, as with the regular
adapter. A separate native lineage namespace prevents checkpoints being confused
with the regular route; choose one route per migration rather than importing both.

`make test-native-loader` covers actual Rails import, native link/mention/upload
resolution, reviewed chunks, existing users, private binary hashes/anonymous 403s,
notification suppression, retry, interrupted-post rollback, corrupt prepared
inputs, wrong-target rejection and audience widening detection. This is synthetic
qualification for our controlled loader, not approval to run stock `disco import`
on these databases. The stock pinned Users step omits `staged` from copied target
columns, and its upload step requires a separate FilesDB pipeline. Our loader
uses the tested target writer for those operations instead.

Placeholder rows are inactive, unapproved, non-staff, staged and suspended, with
no guessed emails. Existing users are represented by explicit mappings; conversion
cannot check whether those destination IDs exist or belong to the intended
instance. Do not substitute usernames or email matching for that check.

No import command is run automatically. Keep the manifest and mapping database
with the intermediate database, and keep the immutable source bundle for audit.

## Verification

`make lint` includes offline conversion tests: native schema, detached approval,
corruption, source ID precision, chunks, shared categories, existing users,
portable binary bytes and reserved-placeholder rejection.

`make test-intermediate-native` additionally reads a copy using the pinned
Discourse migration library and actual placeholder resolver. It uses synthetic
in-memory destination maps to exercise deferred rendering; it does not insert
rows into Rails/PostgreSQL. It requires a clean Discourse checkout at the schema
pin (`DISCOURSE_SOURCE`), the dedicated dv test container and the optional native
SQLite gem. One-time isolated dependency setup:

```sh
~/discourse/dv/dv run --name discord-migration-test -- \
  gem install extralite-bundle -v 3.1.1 \
  --install-dir /tmp/discord-intermediate-gems --no-document
nix-shell --run 'make test-intermediate-native'
```

The checker operates on a copy because the native SQLite reader may update
journal metadata. It records evidence under `artifacts/intermediate-*/`.
