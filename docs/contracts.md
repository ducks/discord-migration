# Archive and plan contracts, schema 1

The Rust types in `src/archive.rs` and `src/plan.rs` define the wire contract.
`fixtures/archive.json` is a complete synthetic example, with provenance and
attachment objects alongside it. Source snowflakes are canonical nonzero u64
strings. Timestamps are RFC3339 and normalized to UTC. Available empty content
is valid, including attachment-only posts; unavailable content carries a reason.
Unknown major versions fail. Unknown additive JSON fields are ignored by this
reader; do not use them for authoritative migration behavior without extending
the schema/types. Hashes cover the recognized normalized representation, not
arbitrary input formatting or ignored fields.

An archive is currently a portable JSON metadata document. Large-run SQLite
storage and export checkpoints are implemented in the export slice. Maps are
ordered by key for deterministic serialization. The archive hash is SHA-256 of
compact serde JSON for the typed document, including all recognized fields and
provenance hashes. Raw page/media bytes have their own SHA-256 hashes and sizes.
`validate --objects ROOT` checks every downloaded object, rejects paths escaping
ROOT (including symlinks), and detects missing or corrupt files. A filename is
metadata, never an object path. Missing reply targets are allowed because scope
and access can exclude them; missing authors require an explicit unknown-author
record rather than an orphaned reference.

Plans use JSONL: first a `{"type":"plan","value":...}` record with an empty
`topics` array, then one `{"type":"topic","value":...}` per ordered topic.
The header contains source archive hash, mappings, exclusions, unresolved
questions, reviewer edits and optional approval. Topic membership references
original source messages, so there is no model-authored replacement body.
Consumers need the matching archive and objects as well as the plan. Bundle
packaging will add these artifacts in the importer slice.

The plan digest is SHA-256 of compact typed JSON with `approval` set to null.
Approval binds that digest, reviewer and target identity. Structural validation
rejects duplicate/missing assignments, unknown messages, cross-channel groups,
unsorted topic messages and stale approval. Pending mappings can exist in a draft
but not an approved plan. Target capability checks, acknowledged media loss and
complete audience policy are later review/import deliverables; current validation
alone is not authorization to import.

Exit codes: success 0, validation/I/O failure 1, CLI argument errors 2. Errors go
to stderr, output to stdout. No command in this slice performs network requests
or changes source files.
