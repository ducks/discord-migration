# Final observation, staging replacement and recovery

V1 uses a final reviewed snapshot and a fresh/restored staging target. It does
not apply edits or deletions in place to a partially migrated community, and it
does not promise an atomic Discord snapshot or continuous synchronization.

## Final observation and delta review

1. Keep the initial archive, approved plan and reconciliation report immutable.
2. Arrange a source read-only interval with the Discord server operator. Include
   thread creation/replies and relevant integrations; the exporter does not
   change Discord permissions. Record the interval in UTC.
3. Export into a new directory with the same intended scope. Run doctor and
   verify complete history access again. Retain all incomplete/failed scope
   records and inspect observed permission changes.
4. Compare the two observations against the original approved plan:

```sh
discord-migration delta --before initial/archive.json \
  --after final/archive.json --plan initial-approved.jsonl --output delta.json
```

The private report includes new messages, semantic edits, messages not observed,
changed authors/channels/media/coverage, preserved reactions/polls/stickers/components,
and prior manual assignments and chunks. Keep raw pages and media adjacent to
each archive as exported; object integrity is checked before comparison. Missing
raw message evidence creates a review conflict instead of implying no change.
Transport timestamps and expiring media URLs do not count as content edits.
Estimates cover portable metadata, raw pages, declared media and a lower bound
on message-page requests. Discovery, retries, SQLite/WAL space, review journals,
backups and target processing add to those estimates.

Absence is not proof of deletion. Lost permissions, incomplete discovery or a
changed scope can produce the same observation. Resolve every absence against
the prior archive before replacing staging. If a deletion is independently
confirmed, record the explicit target disposition and evidence in the audit
record. Retain prior content unless a deliberate disposition says otherwise.
The tool does not manufacture deletion records or delete target posts.

The delta report never mutates the approved plan. Use its pinned assignments as
planning overrides for unchanged messages, preserve manual titles/chunks, and
review new messages and changed boundaries explicitly. Changed chunk bodies
must be partitioned again. Approval never carries over to the new archive.
A final snapshot that cannot account for retained history is not ready for
replacement; preserve the initial snapshot and resolve it first.

## Back up before initial import

Use a dedicated, pinned Discourse staging instance. Record the core revision,
plugin set, target base URL, database backup timestamp/hash, and matching upload
storage backup or bucket-version snapshot. Include relevant storage policies
and configuration. A database dump alone cannot restore uploaded objects.
Restrict access to backups, archives, reports and logs.

Keep an untouched pre-import backup. For the final full snapshot, restore that
baseline into staging or prepare an equivalent fresh instance with the same
explicit account/group mappings. Re-review the final plan for that target,
build its bundle, import it and run `--verify`. Never force a changed bundle
through the same import namespace by deleting markers.

No generic rollback command deletes target records. Imported objects may have
become shared or manually edited. Restore the recorded staging baseline instead
of guessing which rows or files to remove. Keep interrupted private uploads
until storage reconciliation proves they are unreferenced; do not blindly prune
a shared bucket.

## Interrupted runs

Rerun the same bundle after fixing the reported cause. Source objects are copied
to temporary files before Discourse processing, so image optimization cannot
mutate the archived originals. Entity creation and its checkpoint share a
transaction. Source markers recover already committed work; a lineage advisory
lock rejects another importer immediately rather than waiting indefinitely.

Exporter checkpoint progress and importer stage progress go to stderr. CLI
results and target reports remain JSON on stdout. Capture both streams in the
audit directory. Target-body, ownership, category, reply or binary changes fail
verification; resolve them explicitly before continuing.

Run the isolated recovery drill with:

```sh
DISCORD_MIGRATION_RECOVERY_DRILL=1 nix-shell --run 'make test-importer'
```

It creates its own scratch PostgreSQL database from the dedicated test database,
records a pre-import backup hash, sends SIGKILL during category and post
transactions, resumes each import, restores the backup and checks the original
counts. Only its newly created scratch database is removed. The test workflow
saves JSON evidence under `artifacts/importer-*/recovery.json`.

The MinIO integration tests additionally interrupt upload checkpoints, verify
source immutability and retry, and detect/restore corrupted target object bytes.
These are synthetic local drills, not proof of a production provider's backup,
versioning or disaster-recovery policy.

## Final access checklist

Before the operator opens access, retain an audit directory containing both
observations, delta review/dispositions, final review journal/approved bundle,
pre-import backup receipt, tool/core versions, logs, screenshots and final
reconciliation JSON. Check:

- The source freeze/cutoff and final export coverage match the intended scope.
- Every new, changed or absent source item has an explicit reviewed outcome.
- Source accounting, target parts, authors, dates, links and binary evidence pass.
- No unresolved review item remains; accepted losses are recorded by reason.
- Intended category names and audiences match the approved mappings.
- Representative allowed users can read each scope, disallowed users cannot,
  and actual attachment URLs have the same access boundary.

Apply final category names/permissions manually while staging remains isolated.
Then run the read-only audience audit:

```sh
RAILS_ENV=production bundle exec rails runner /path/importer/run.rb \
  --bundle /path/final-bundle --audit-audience > audience-report.json
```

This verifies the configured approved category audience, guest visibility,
content and binary integrity. It does not configure ingress, publish a site,
change category permissions, restore backups or substitute for representative
user/browser and storage-provider checks. Keep emails/webhooks disabled through
these checks. Opening access and reenabling outbound integrations are separate
operator actions after the checklist passes.

## Delta resource bounds

The CLI indexes both snapshots and the approved plan, compares records through
SQLite, and streams the report into a temporary file before atomic publication.
Assignment pins, changes and review conflicts stay on disk. A change envelope can
contain two 1 MiB source records and is bounded to 3 MiB; raw API pages are bounded
to 16 MiB. Report size can grow with source size without collecting the report in
RAM. Missing source messages still mean “not observed,” never confirmed deletion.
The baseline approval and both snapshots' object hashes are verified first.

Separate-process comparisons at 1,000 / 10,000 / 100,000 records per family used
13,784 / 27,404 / 34,380 KiB peak RSS and took 0.504 / 4.483 / 188.067 seconds.
These compare identical approved snapshots, growing pins, prior topics, source
metadata and missing-raw-feature conflicts. Changed-record semantics are checked
against the previous implementation in regression tests. Fixtures and earlier
failed benchmark attempts are excluded from the measured process; the largest
run overlapped compilation and grouping qualification. See
[measurements](measurements/20261108-bounded-delta.json) and
`scripts/bounded_delta_benchmark.py`.
