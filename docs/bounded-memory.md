# Bounded migration working sets

Slice 015 is implemented. Export, archive indexing, planning, review, bundles,
conversion, target import, delta and optional grouping use bounded access paths.
Increasing-volume measurements and final package/recovery qualification passed.

## Resource contract

Working memory must depend on fixed parser records, batches, database caches,
request bodies and response pages. It must not depend on total messages, authors,
channels, topics, history revisions, uploaded files or existing target posts.
Disk use and runtime may grow with those totals.

Portable archive inputs retain the existing JSON shape and canonical hashes.
They are indexed through streaming visitors, including nested manifest scope and
observations. Individual encoded input records and keys are limited to 1 MiB;
an archive may contain arbitrarily many such records. Duplicate records fail.
By default, each working database uses an 8 MiB page cache, disk temporary storage
and no memory mapping. SQLite defaults to a 16 MiB soft allocation target and
64 MiB hard ceiling for its allocations. The hard ceiling is a guard, not evidence of scalability: valid large
fixtures must complete successfully under it.

Planning reads chronological indexes and keeps only the current channel and
recent conversation in memory. Assignments, membership, warnings and mappings
live in SQLite. Topic member lists and plan maps serialize from cursors, including
when a topic exceeds the approval limit and needs review splitting. The planning
TOML configuration has a 1 MiB input bound. Large mapping sets must use incremental
review operations rather than a dataset-sized configuration file.

## Final qualification

The extracted candidate from commit `606ea732201a1c8488812e1360f509bd208da2de`
passed topic, native IntermediateDB and chat imports, including private media,
verification and retry. See [package evidence](measurements/20261108-bounded-package.json).
The final importer regression suite and eight chat cases passed. Actual SIGKILL
after category/post writes resumed without duplicates; PostgreSQL restore returned
to baseline in both cases ([recovery evidence](measurements/20261108-bounded-recovery.json)).
Native reader and placeholder checks also passed
([reader evidence](measurements/20261108-bounded-native-reader.json)).
Live Discord and production-provider restoration remain release gates under 011.

## Qualification

Run separate processes against increasing volumes and capture RSS, disk and
elapsed time. Grow channels, authors, scope, observations and topics as well as
messages. Include one very large topic, large individual records, long review
history, and a populated target. The fixture generator must stream and stay
outside the measured process.

Small-fixture canonical output must match the existing implementation, which
serves as a compatibility oracle during the transition. Test corrupt references,
duplicate input, oversized records, stale review requests, journal tampering and
interruption. Finally run topic, native and chat routes from an extracted package.

Current phase measurements and their limitations are in [benchmarks](benchmarks.md).

The plan-input follow-up now streams JSON and JSONL headers, memberships,
warning/edit arrays and individual chunk parts into SQLite. It preserves canonical
ordering and validates approved plans without collecting their maps or member
lists. A million-message single-topic plan validated in 98.329 seconds at
24,944 KiB peak RSS.

## Review state and history

The production review command uses SQLite for active assignments, mappings,
issues, chunks and the undo index. SQL queries bound pages to 50 items and stop
at byte budgets: up to 8 MiB of message items, or 4 MiB each for topic/issue and
channel/author lists. Envelope metadata adds at most the bounded source/header
records. Attachments and message parts have separate paginated endpoints; a
message with many of either does not expand one response without limit. The
browser advances by the returned page length, not an assumed 50 records.

Revision files retain the existing portable format and are written and read as
streams. Each edit validates inside a temporary SQLite transaction and publishes
its revision atomically; reopening verifies the hash chain and rebuilds the
SQLite undo index without a resident history vector. Undo verifies the restored
revision hash. Publication/commit ambiguity requires restarting the session.
Existing journals remain readable, and parity tests compare every action's
canonical plan hash against the previous implementation.

This bounds RAM, not journal disk use or restart work. Compatible revision files
remain complete snapshots, so disk use grows with plan size times edit count,
and reopening reads that history. Incremental journal compaction is a separate
storage/runtime improvement, not a claim made by this implementation.

## Portable bundles

Creation and validation stream archive and plan records through their indexes.
Detached approvals bind exact canonical file bytes; copied media and raw pages
are verified before the private staging directory is published. Existing output
directories are refused. Approval records retain the 1 MiB bound.
Creation and validation at 100,000 records per family used 20,552 and 20,960 KiB
peak RSS respectively. Conversion and target measurements are recorded separately.

## Conversion and native preparation

Python conversion indexes archive/plan collections, topic members, chunks and raw
page messages. Post lookups, provenance, used-media sets and category mappings
live in SQLite. The parser limits individual encoded values to 1 MiB and reads
16 KiB blocks, while nested guild-wide collections stream without a total-size
limit. Each SQLite connection has an 8 MiB cache, no mmap and disk temporary
storage, with the process-wide 16 MiB soft / 64 MiB hard SQLite allocation bounds.

Native preparation still regenerates the approved conversion and compares schema,
ordered rows, streamed BLOB hashes, provenance and manifest semantics. It indexes
manifest maps and receipt coverage, streams directory enumeration and verifies
copied inputs before publication. Rehashed changed rows, media, provenance and
mapping metadata are rejected. Existing native reader/placeholder tests pass.

At 100,000 records per family, conversion measured 52,492 KiB and native
preparation 63,888 KiB peak RSS. These are independent Python processes; their Rust
validation subprocesses are covered by the separate bundle measurements. The Ruby
target adapter is described below.

## Target import and reconciliation

Ruby indexes bundle records, topic members, chunks, target IDs and report entries
in private SQLite databases. The importer bypasses the base importer global
lookup container and disables Active Record query caching during operations.
Membership updates use batches of 100; index iteration uses batches of 16.
JSON records have a 1 MiB bound and SQLite uses the same cache/allocation limits.
Reports serialize from indexes before their owners close them. Completion markers
store counts and hashes rather than complete reports. Reconciliation resets its
working state on every invocation, including reuse of an importer instance.

Working indexes use the sqlite3 gem. The native upstream reader retains its
separate Extralite dependency. Topic, chat and native regression tests cover
retry, mapping policy, privacy, media and target drift. Increasing-volume target
runs use disposable databases with up to 100,000 unrelated existing posts;
apply, verify and retry run in independent Rails processes. Final package and
kill/retry qualification passed as recorded above.

## Export checkpoints and snapshots

Discovery stores each channel's coverage and access observations in SQLite.
Messages, authors, attachments and raw page metadata already use indexed records;
validation and canonical snapshot publication now share the archive index path.
Channel iteration uses 16-record batches. JSON API responses are capped at 16 MiB,
export scope configuration at 1 MiB and individual stored records at 1 MiB.
Observation sorting and deduplication run in SQLite.

Existing checkpoints with aggregate manifests upgrade through a SQLite blob reader
and temporary stream inside a transaction. The upgrade preserves scope ordering,
observation ordering and canonical output without loading the old manifest into
RAM. Interrupted export and permission recovery tests exercise actual HTTP replay.

## Configuring SQLite memory

Set these variables before starting a command, including the Rails importer:

```sh
export DISCORD_MIGRATION_SQLITE_CACHE_MIB=16
export DISCORD_MIGRATION_SQLITE_SOFT_LIMIT_MIB=64
export DISCORD_MIGRATION_SQLITE_HARD_LIMIT_MIB=256
```

Defaults are 8, 16 and 64 MiB respectively. Rust archive/review commands, Python
conversion/preparation and Ruby importers use the same settings. The cache is per
connection; soft and hard limits apply to allocations in each loaded SQLite
library across its connections. These are not whole-process or whole-machine RAM
limits. Rails, parsed records and other processes consume additional memory.
The native Ruby reader and working indexes use separate SQLite libraries.

Values must be positive integer MiB, with cache <= soft <= hard. The upper bound
is 2,097,151 MiB to keep cache KiB within SQLite's signed integer range. Invalid
settings fail explicitly. SQLite can lower an established hard limit within a
process but cannot raise it through this pragma; restart with the new environment
when increasing the budget. No machine-size detection overrides your choices.

Smaller caches can increase disk I/O. A hard limit below the operation's working
set produces an explicit allocation error; it does not truncate the migration.
All published measurements use the defaults unless stated otherwise. Input record
and API response safety limits remain independent of these runtime budgets.

## Delta and optional grouping

Delta comparisons index changes, pins, interaction features and conflicts, then
stream the complete report before publishing it. At 100,000 records per family,
comparison peaked at 34,380 KiB. See [cutover](cutover.md#delta-resource-bounds).

Optional grouping keeps complete assignments and topic membership on disk while
loading at most eight candidates and three context messages per candidate. Its
100,000-record many-channel CLI run peaked at 28,788 KiB; a single long conversation
using the production engine and an offline continuation decider peaked at 22,392
KiB. Replay/configuration bounds and parity tests are documented in
[grouping](grouping.md#indexed-grouping-measurements-2026-11-08).
