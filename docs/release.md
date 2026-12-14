# Local candidates and release gates

The tool is a synthetic-tested thread/manual migration alpha. Model grouping is
optional and experimental. A production release is not yet qualified.

## Build and verification

`shell.nix` pins nixpkgs by revision and content hash. `Cargo.lock` pins Rust
libraries. The importer requires Discourse `2026.11.0-latest` or newer and checks
the core interfaces it uses at preflight ([importing](importing.md)). First-time Nix and Cargo dependency
fetches require network access. After populating those caches, Rust build and
contract tests can run with `--offline`; HTTP tests use loopback only.

```sh
nix-shell
make lint
make review-browser
make test-importer
DISCORD_MIGRATION_RECOVERY_DRILL=1 make test-importer
```

`make verify-release` runs lint (including seed/export HTTP tests), browser checks,
native intermediate reader compatibility, controlled native target loading, importer integration and the PostgreSQL
restore drill. The native reader requires the isolated gem setup described in
[intermediate conversion](intermediate.md). It does
not certify the human/live-source gates below. Integration uses the dedicated
`discord-migration-test` dv container, PostgreSQL and short-lived private MinIO.
The dv container must already exist at a tested core revision. Override `DV_BIN`
and `DISCORD_MIGRATION_TEST_AGENT` only for another disposable test environment.

`make test-importer` generates a synthetic mock export, uses real review HTTP
operations for mappings, confirmations and target approval, builds the bundle,
and imports/verifies/retries it against Discourse with private media. Its
fixture-only automated acknowledgements are not a live migration workflow.
Artifacts include the archive, review journal, approved bundle and request
counts. `make review-browser` separately captures desktop/mobile screenshots
of empty, uncertain, interleaved and restricted review scenarios.

## Package without publishing

From a clean committed checkout:

```sh
make release RELEASE_DATE=20261106
python3 scripts/package.py --verify artifacts/packages/discord-migration-20261106-x86_64-linux.tar.gz
```

This creates a local candidate archive and SHA256 receipt. It never tags,
pushes, publishes or overwrites an existing package. Files come from an explicit
set of tracked source directories plus the freshly built binary. The manifest
records source revision, schema, compiler and supported Discourse revision.
Every payload file has a checksum. Archives, generated screenshots, model
responses, environment files and ignored working data are not included.

The binary is built inside Nix and needs its Nix store runtime paths. It is not
a portable static binary or an installation bundle for arbitrary Linux hosts.
Use the included source and pinned shell on another Nix host. The source bundle
does not vendor Cargo dependencies or contain a Nix closure; populate caches
before an offline build. Reproducible archive metadata does not establish
cross-host bit-for-bit compiler reproducibility.

A release cut requires an explicit request: new release branch, required
verification, `--no-ff` merge, YYYYMMDD tag and publication. No tag or publication
is implied by creating a local candidate.

## Capability matrix

| Capability | Current evidence / limitation |
| --- | --- |
| Bot export and resume | Official-schema synthetic HTTP fixtures, retries, permissions and interrupted pages; live Discord pending |
| Archived public/private threads and forums | Mock discovery and replay; actual guild membership/permissions pending |
| Ordinary chat grouping | Deterministic replies/time gaps and manual review; interleaving needs review |
| Model grouping | Explicit opt-in, replay and budgets; representative held-out evaluation pending |
| Accounts and audience | Explicit mappings, suspended staged placeholders, staff-only staging, read-only final audience audit |
| Media | Private MinIO uploads, hashes, SVG transformation evidence, corruption detection and restore; production provider restore pending |
| Fidelity | Reference/reply conversion, reviewed chunks, preserved metadata; see fidelity report for unsupported features |
| Recovery | Separate-session lock, category/post SIGKILL, actual PostgreSQL backup/restore, upload interruption/retry |
| UI | Local plain HTML/JS review workbench, Chromium desktop/mobile scenarios |
| Large guilds | Bounded production paths, configurable SQLite budgets and increasing-volume measurements qualified under [015](bounded-memory.md) |
| Test-guild seeding | Explicit bot writes, journal, bounded counts and export reconciliation tested locally; live API pending |
| Native IntermediateDB | Conversion, reader/resolver and controlled artifact loader tested with Rails/private media; requires approved source bundle; stock disco import unqualified |

## Outstanding gates

- Rehearse an authorized staging guild with private scope, archived threads,
  interleaved chat and representative allowed/disallowed users.
- Record final source freeze, cutoff, losses and target audience verification.
- Rehearse the actual target provider's database and object-storage restoration.
- Complete representative grouping quality evaluation before promoting model
  grouping beyond experimental.

See [cutover](cutover.md), [fidelity](fidelity.md), [evaluation](evaluation.md)
and [resource measurements](benchmarks.md).

For a small first trial, use the [live rehearsal handoff](live-rehearsal.md).
Topic, native and chat routes passed extracted-package qualification. The first
live trial remains an alpha test, not a production qualification claim.

## Exercise the extracted candidate

After building a candidate from a clean commit, run:

```sh
PACKAGE=artifacts/packages/discord-migration-20261106-x86_64-linux.tar.gz make test-package
```

This verifies checksums, extracts into a fresh private directory, and uses only
its binary, source scripts, fixtures and Ruby importer for a 248-message HTTP
export/review/bundle/convert/import/verify/resume rehearsal. No Cargo build is
performed. The target uses the pinned disposable Discourse container and real
private MinIO storage. Assertions cover accounting, placeholder accounts,
restricted categories, notification suppression, attachment hashes/anonymous
403s and duplicate-free replay. Evidence records the package checksum, source
revision and target results under `artifacts/package-replay-*/evidence.json`.
This verifies the Nix-built package in the local runtime environment, not
portability to hosts without its Nix store dependencies.

Set `PACKAGE_NATIVE=1` with `make test-package` to additionally exercise the
extracted native preparation/loader code, reviewed chunks, existing-user mappings,
large embedded BLOBs and recovery tests. This needs the clean pinned Discourse
checkout and isolated Extralite library described in `docs/intermediate.md`.

The extracted-package test also exports, reviews and imports a chat destination
using only the candidate's binary and source. It checks private media, source
timestamps, explicit private-thread exclusions, reconciliation and duplicate-free
retry. The evidence file records topic, native (when enabled) and chat results.
