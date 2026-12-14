# Resource measurements

Run the synthetic metadata benchmark with the release binary:

```sh
nix-shell --run 'make benchmark BENCHMARK_OUTPUT=artifacts/benchmark-new'
```

The output directory must be new. Each volume gets generated metadata, CLI
stdout/stderr and measurements for validation and deterministic planning. The
report includes message count, input/disk bytes, elapsed time, exit/timeout and
Linux child-process peak RSS. Each phase has a 60-second default timeout.

This benchmark does not call Discord or a model, download media, run the review
journal, or import into Discourse. API requests, media bytes and inference cost
are explicitly zero. It measures two known memory-heavy phases, not total
migration capacity. HTTP export/import correctness is exercised separately by
`make test-importer` using the synthetic replay.

The early measurements below describe the implementations before slice 015.
Current production paths use disk indexes and streaming; see the dated bounded
measurements later on this page, [delta](cutover.md#delta-resource-bounds),
[grouping](grouping.md#indexed-grouping-measurements-2026-11-08) and the
[working-set contract](bounded-memory.md). The original message-only benchmark
remains a narrow throughput check, not whole-pipeline qualification.

## 2026-11-06 measurement

Linux x86_64, AMD Ryzen 9 7940HS (16 logical CPUs), release build with the pinned
Nix toolchain. One run per case on a shared development machine, not a
statistical latency claim. Timing resolution is approximately 20 ms. Baseline
source is `f63980b`; the buffered run adds `BufReader` to file-backed JSON reads.
The 100,000-message plan is byte-identical before and after the change.

| Messages | Input MiB | Validate before / after (s) | Plan before / after (s) | Buffered validation / planning peak MiB |
| --- | ---: | ---: | ---: | ---: |
| 1,000 | 0.65 | 0.343 / 0.021 | 0.362 / 0.041 | 6.3 / 7.9 |
| 10,000 | 6.50 | 3.259 / 0.041 | 3.381 / 0.182 | 15.0 / 27.0 |
| 100,000 | 64.95 | 32.196 / 0.363 | 40.687 / 1.792 | 104.1 / 216.2 |

At 100,000 messages the generated metadata, plan and measurement files used
72,102,229 bytes on disk (file lengths, not filesystem allocation). No media,
network or inference work was performed. All measured phases exited zero.
GNU time measures the CLI child, excluding the Python fixture generator's
memory. An earlier direct `wait4` measurement included inherited generator
memory and is intentionally excluded from these results.

Aggregate evidence: [baseline](measurements/20261106-baseline.json) and
[buffered](measurements/20261106-buffered.json). The improvement removes per-byte
file reads; it does not make metadata storage bounded-memory.

## Generated Discord history export

The persistent SQLite simulator now exercises actual HTTP export with seeded
history, replies, attachments, archived/private threads and a second observation
with edits, additions, omissions and permission loss. Same development machine
and release binary as above; one run per case, no live API or model calls.

| Initial generated volume | Observed messages | Export seconds | Peak exporter MiB | Archive disk MiB | REST / media requests |
| --- | ---: | ---: | ---: | ---: | ---: |
| 10,000 before | 10,008 | 2.762 | 19.4 | 16.7 | 121 / not recorded |
| 10,000 after | 8,298 | 2.264 | 18.2 | 13.9 | 104 / not recorded |
| 100,000 before | 100,008 | 37.698 | 89.7 | 167.3 | 1,022 / 1,032 |
| 100,000 after | 83,219 | 29.300 | 77.0 | 139.5 | 854 / 872 |

Counts matched accessible source records and all object hash checks passed.
The second observation excludes a formerly accessible thread, explaining most
of its reduced count. This is not evidence that those messages were deleted.
Disk figures are archive file lengths including SQLite and raw pages; they
exclude the simulator database, target import, backups and filesystem allocation.
Attachments are tiny synthetic text objects, so these figures do not predict
bandwidth or disk for real community media. Memory excludes the simulator and
fixture generator. At that revision, the exporter still materialized metadata at finalization.

Evidence: [10,000](measurements/20261106-history-10000.json) and
[100,000](measurements/20261106-history-100000.json). Reproduce with
`scripts/history_rehearsal.py`; see [simulator instructions](mock-discord.md).

## Streaming export and review history (2026-11-06)

The exporter now validates and serializes messages from SQLite in bounded batches;
it does not assemble the whole message map at publication or resume. Attachment
processing also uses keyset batches and looks up refresh owners in SQLite.
Channels and the scope manifest remain resident. Canonical hashes and portable
bundle output stream JSON instead of allocating archive-sized byte buffers.
Review undo retains revision references/hashes and loads a historical plan only
when needed, rather than retaining a full plan per edit. Journal writes are buffered.

On the generated 100,008-message history, streaming export measured 24.045 seconds
and 13,500 KiB peak RSS; the previous exporter measurement was 91,832 KiB. This is
local HTTP with tiny text attachments, not live Discord throughput. The revised
32-revision replay measured:

| Phase | Seconds | Peak RSS KiB |
| --- | ---: | ---: |
| Export | 24.723 | 14,140 |
| Planning | 1.168 | 143,836 |
| Review, mapping, explicit topic splits and approval | 35.055 | 312,684 |
| Portable bundle | 2.052 | 137,468 |

The synthetic harness explicitly splits topics over 10,000 posts through review
operations. It does not acknowledge size errors away. No model calls were made.
Evidence: `artifacts/history-streaming-100000/rehearsal.json` and
`artifacts/replay-memory-100000-v2/replay.json`.

**This does not close the whole-pipeline bounded-memory gate.** Planning and the
active review plan still materialize metadata; native conversion and target
import do too. These measurements identify the remaining work instead of
extrapolating the exporter result to the rest of the migration.

`python3 scripts/pipeline_benchmark.py --output artifacts/pipeline-load --messages 1000`
adds native conversion and the actual Ruby target apply/verify/retry to the measured
HTTP/review replay. It uses the dedicated disposable Discourse target and private
MinIO, records per-process RSS and elapsed time, and asserts account staging,
private categories, binary hashes, notification suppression and no duplicate writes.
Target RSS includes Rails but excludes PostgreSQL and MinIO process memory.

The complete 1,008-message run passed with 12 verified private uploads. Source
export/planning/review/bundle took 0.163/0.021/0.434/0.041 seconds; native conversion
0.222 seconds. Target apply + verify + repeat took 94.52 seconds, with 639,032 KiB
Ruby-process peak RSS (includes Rails). Local artifacts occupied 12,851,010 bytes.
See `docs/measurements/20261106-pipeline-1000.json` and
`artifacts/pipeline-memory-1000/pipeline.json`. This smaller target test does not
claim that 100,000 posts were imported into Rails.

### Target render retention

The target writer now retains compact post references (IDs, topic/post numbers and
URLs), rather than ActiveRecord posts with their bodies, associations and custom
fields. Fidelity rendering writes a private temporary JSONL spool, validates every
post's rendered size, then applies it one post at a time. This preserves refusal
before any fidelity updates when a later render exceeds the target limit. It adds
temporary disk use proportional to rendered content; allow space for that spool.
Reconciliation also loads individual posts rather than a topic of ActiveRecords.

This is not a constant-memory target loader: source metadata, result maps and the
pinned core import base's existing-target lookup remain resident. A large existing
Discourse database can therefore affect memory independently of source size.

The repeated 1,008-post/12-upload pipeline passed at 569,204 KiB target peak RSS
and 98.35 seconds for apply/verify/retry, versus 639,032 KiB and 94.52 seconds
before this change. These are single local measurements, not confidence intervals
or production sizing guarantees. Evidence:
[`20261106-target-memory-1000.json`](measurements/20261106-target-memory-1000.json).

### Review validation

Review edits now recalculate source-loss and mapping warnings directly instead of
building and discarding another complete grouping plan. Planning shares those
checks. Identity warnings are collected once per author, and review retains its
own grouping decisions, topic-size checks, acknowledgements and final validation.
Tests cover warnings across rename, exclusion and undo as well as the existing
mapping, approval and split workflows. The active archive and plan are still
resident; this removes redundant work without changing the artifact format.

The 100,008-message/32-revision replay measured 19.37 seconds for review, versus
35.06 seconds before this refactor. Peak review RSS was effectively unchanged:
309,804 versus 312,684 KiB. The resident archive and plan snapshots still dominate
that peak; this is primarily a runtime improvement. Planner output was also
compared byte-for-byte with the previous packaged binary on the same archive.
Evidence: [`20261106-review-validation-100000.json`](measurements/20261106-review-validation-100000.json).

## Bounded archive access

`inspect` and `validate` without a plan now stream portable JSON into a private
SQLite index. Scope entries and access observations are indexed individually;
validation uses existence queries rather than loading dependency records. The
SQLite page cache is 8 MiB, memory mapping is disabled, temporary sorts use disk,
and scans use fixed batches. Each input record/key has a 1 MiB encoded input limit;
this is a record limit, not a maximum guild size. Duplicate fields/records fail.
Canonical archive bytes and hashes remain identical to the existing serializer.

`scripts/bounded_benchmark.py` grows channels, authors, messages, attachments,
scope entries and access observations together. Separate-process validation RSS
was 9,708 / 17,384 / 17,500 KiB at 1,000 / 10,000 / 100,000 records per family.
Inspection measured 9,992 / 17,488 / 17,232 KiB. The largest source was 106,989,422
bytes; validation took 5.49 seconds and inspection 7.46 seconds. These measurements
exclude the streaming fixture generator and do not cover maximum-size records.
See [`20261106-bounded-archive.json`](measurements/20261106-bounded-archive.json).

This is the first part of slice 015. Review, conversion, importing,
delta/grouping and the exporter manifest still need to move to bounded access.
`validate --plan` remains on the existing path until disk-backed plan validation
lands. Do not treat these archive-only measurements as whole-pipeline qualification.

### Disk-backed planning

The `plan` command now keeps assignments, membership, mappings, warnings and
ordering in SQLite. It streams plan headers and topic member lists, and retains
only the current channel/recent group during chronological assignment. Canonical
plan bytes and hashes match the prior implementation across threads, replies,
overrides, exclusions, mappings, chunks and warning cases. Planning configuration
input is limited to 1 MiB; larger mapping sets need incremental review operations.

SQLite now also has a 16 MiB soft allocation target and 64 MiB hard ceiling per
process. With that ceiling enabled, planning 1,000 / 10,000 / 100,000 records per
family (and the same counts of topics) measured 11,328 / 17,564 / 17,668 KiB peak
RSS, taking 0.14 / 1.59 / 12.23 seconds. This includes parsing, validation and plan
serialization. Evidence:
[`20261106-bounded-planning.json`](measurements/20261106-bounded-planning.json).

A single-topic run with 1,000,000 records in each family produced a 1,070,889,422
byte source. Planning and serialization completed in 108.20 seconds at 28,124 KiB
peak RSS under the same SQLite ceiling. Its million-member topic remains an
unapproved draft with an explicit topic-size issue; the benchmark does not bypass
the approval limit. Evidence:
[`20261106-bounded-planning-million.json`](measurements/20261106-bounded-planning-million.json).

Review and the remaining stages are still being migrated. This does not yet
qualify the whole workflow; see the [working-set contract](bounded-memory.md).

### Bounded plan input

Final validation measurements with all source record families growing together:
1k/10k/100k messages and separate topics used 12,620/21,104/21,656 KiB peak RSS,
in 0.121/1.066/11.178 seconds. A single topic with one million messages validated
in 98.329 seconds at 24,944 KiB. See measurements/20261106-bounded-plan-input.json
and measurements/20261106-bounded-plan-input-million.json. These measurements
qualify plan input, not the still-unfinished whole-pipeline requirement.

### Bounded review and history

`bounded_review_benchmark.py` runs the production HTTP review command in separate
processes, with messages/authors/channels/attachments/scope/observations all growing.
It records child `/proc` VmHWM, including startup, edits, undo, pages and restart.

| Records per family | Edits | Edit/undo peak KiB | Restart peak KiB | Edit/undo seconds | Restart seconds | Journal bytes |
| --- | --- | --- | --- | --- | --- | --- |
| 1,000 | 8 | 14,964 | 14,628 | 0.708 | 0.640 | 3,518,965 |
| 10,000 | 16 | 25,916 | 24,040 | 13.031 | 13.967 | 63,365,452 |
| 100,000 | 32 | 38,652 | 24,548 | 249.030 | 306.208 | 1,199,897,060 |

Evidence: `measurements/20261107-bounded-review.json`. Compatible full revision
snapshots bound RAM but retain substantial disk and restart costs. These results
qualify review, not conversion, target import or all remaining source commands.

### Bounded portable bundles

Separate-process creation at 1k/10k/100k records per family measured
11,608/19,092/20,552 KiB RSS in 0.343/3.157/45.047 seconds. Validation measured
11,676/18,876/20,960 KiB in 0.222/2.091/28.363 seconds. Every source family and
approved topic/category/identity mapping grows together. Fixture approval is
outside the measured process; archive parsing, object validation and canonical
serialization are included. See `measurements/20261107-bounded-bundle.json`.

### Indexed conversion and preparation

`bounded_conversion_benchmark.py` reuses approved portable bundles and measures
independent Python processes. At 1k/10k/100k records per family, conversion used
31,240/42,544/52,492 KiB RSS in 1.247/11.119/126.738 seconds. Semantic native
preparation used 35,272/47,672/63,888 KiB in 1.931/17.896/329.106 seconds. This
includes source indexing, conversion, provenance and manifest output, and (for
preparation) regeneration, comparison, copying and receipt creation. Rust
validation children have separate bundle measurements. Evidence:
`measurements/20261107-bounded-conversion.json`.

## Bounded Ruby input and target operations, 2026-11-08

Ruby bundle parsing, validation and report serialization at 1,000 / 10,000 /
100,000 records per family peaked at 30,212 / 37,120 / 37,188 KiB. See
[raw measurements](measurements/20261107-bounded-ruby-bundle.json).

Target scaling grows source messages, authors, channels and categories together
at 100 / 1,000 / 10,000, against 1,000 / 10,000 / 100,000 existing target posts.
Each case has a fresh disposable database. Apply, verify and retry run in separate
Rails processes; database seeding is outside the measured process. Existing
counts remain unchanged by verify and retry. Fixtures omit media; media behavior
is covered by the target regression tests.

At the largest volume, topic apply / verify / retry peaked at 528,664 / 332,052 /
491,012 KiB and took 1,535.105 / 231.705 / 481.848 seconds. Chat peaked at
523,556 / 316,784 / 484,648 KiB and took 1,368.658 / 177.925 / 601.856 seconds.
RSS includes Rails, excludes PostgreSQL, and does not imply bounded runtime or
disk. Source export, delta, grouping and final package qualification remain
separate gates. See [target measurements](measurements/20261108-bounded-target.json)
and `scripts/bounded_target_benchmark.py` for reproduction.

## Bounded HTTP discovery and snapshot publication, 2026-11-08

The real export command ran against a local HTTP server generating archived
threads on demand. Threads, coverage entries, messages, authors, attachments,
checkpoints and raw pages all grow; metadata-only export omits binary downloads.
Separate CLI processes include discovery, checkpoint writes, validation and
canonical snapshot publication. Server/generator memory is outside measurement.

| Records per family | HTTP requests | Seconds | Peak RSS KiB |
| --- | --- | --- | --- |
| 1,000 | 2,016 | 5.223 | 12,428 |
| 10,000 | 20,106 | 38.385 | 19,180 |
| 100,000 | 201,006 | 651.293 | 20,300 |

This is local HTTP throughput, not a Discord rate-limit or WAN estimate. The
largest run overlapped other qualification work. See
[measurements](measurements/20261108-bounded-export.json) and
`scripts/bounded_export_benchmark.py`. Legacy aggregate checkpoints additionally
have a 100,000-observation upgrade regression; permission recovery and interrupted
exports run against the HTTP fixture server in the test suite.
