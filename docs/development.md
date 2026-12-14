# Development

## Roadmap

Specs follow the standalone ARF format in `~/dev/arf/SPEC.md`: `what`, `why`,
`how`, `backup`, with project extensions under `[context]`. They are planned
work, not completed reasoning records. No ARF orphan branch is needed to read
or validate them.

| Slice | Deliverable | Depends on |
| --- | --- | --- |
| [000](../specs/000-product.arf) | Product scope, architecture, invariants and non-goals | - |
| [001](../specs/001-archive-contract.arf) | Archive/plan schemas, CLI foundation and fixtures | 000 |
| [002](../specs/002-discord-export.arf) | Resumable bot export and scope discovery | 001 |
| [003](../specs/003-attachment-archive.arf) | Durable attachment download and integrity | 002 |
| [004](../specs/004-deterministic-plan.arf) | Native threads, reply handling and baseline plans | 001, 003 |
| [005](../specs/005-grouping-benchmark.arf) | Rules vs ScaleDown vs general-model benchmark | 001, 004 |
| [006](../specs/006-contextual-grouping.arf) | Candidate retrieval, typed decisions and abstention | 005 |
| [007](../specs/007-review-workbench.arf) | Local topic editor, mappings and plan approval | 004, 006 |
| [008](../specs/008-discourse-import.arf) | Target-side Ruby importer and resume | 007 |
| [009](../specs/009-fidelity-reconciliation.arf) | Links, replies, media and fidelity verification | 008 |
| [010](../specs/010-cutover-recovery.arf) | Final delta, cutover and recovery rehearsal | 009 |
| [011](../specs/011-release-readiness.arf) | Packaging, operational testing and release | 010 |
| [012](../specs/012-intermediate-conversion.arf) | Offline native Discourse IntermediateDB conversion | 009 |
| [013](../specs/013-live-rehearsal.arf) | Private test-guild seeding and export reconciliation | 002, 003, 010 |
| [014](../specs/014-native-loader.arf) | Approved native artifact loading and target reconciliation | 008, 012 |
| [015](../specs/015-bounded-memory.arf) | Bounded-memory migration on every production path | 001-014 |
| [016](../specs/016-chat-destination.arf) | Discourse Chat as an alternative destination | 008 |

Slices 001-010 and 012-016 are implemented. 011 (release readiness) and
representative model comparisons on real community data (005) remain open; see
[release gates](release.md). Each slice gets a feature branch and merges with
`--no-ff`. Dependencies require completed contracts, not successful model
adoption: migration works without inference.

## Architecture

Rust owns export, SQLite archive storage, planning, grouping, evaluation and the
local review interface. Ruby owns target-side writes through Discourse's existing
import framework. The interchange bundle is independent of the SQLite schema.
There is no permanent service or Docker requirement; the tool runs manually and
the review server binds to loopback. Working sets are bounded on every path
([bounded memory](bounded-memory.md)).

Offline commands never call model APIs implicitly. Model inference needs `--live`
and `--allow-model-content` and is bounded by call and cost budgets. Credentials
come from the environment (`DISCORD_BOT_TOKEN`, `LLM_API_KEY`,
`OPENROUTER_API_KEY`), never flags or tracked configuration.

An alternative [offline conversion pipeline](intermediate.md) produces the native
Discourse IntermediateDB schema, with a controlled loader that reuses the tested
target writer. The [mock Discord server](mock-discord.md) and
[live rehearsal](live-rehearsal.md) cover export without and with a real guild.

## Checks

```sh
nix-shell
make lint            # Rust tests, fmt, clippy, TOML/ARF checks, whitespace
make test-importer   # importer specs in the discord-migration-test dv container
make review-browser  # Chromium checks of the review workbench
```

`make install-hooks` installs the pre-commit check without changing git
configuration or overwriting an existing hook. `make release RELEASE_DATE=YYYYMMDD`
creates a local candidate from a clean committed checkout; it publishes nothing.
See [release gates](release.md).

Keep real archives, media, exports, model requests/responses and credentials
outside version control. Only synthetic fixtures and redacted aggregate
measurements belong in the repository.

## Open questions for the first real migration

- Which guild/channel scopes and target Discourse revision are representative?
- What merge-error rate and review time are acceptable? Slice 005 proposes
  measurable gates, which need validation against operator expectations.
- How many topics end up tagged `uncertain-grouping` on real history, and what
  does grouping cost in calls and time at that scale?
- Which unsupported Discord features need more than a preserved text fallback?
