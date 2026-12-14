# Discourse IntermediateDB schema snapshot

Generated SQL from Discourse revision
`96ce8d44401a8a568ecc71561c26dca8ec6bfeb8`:

- `migrations/core/db/intermediate_db_schema/*.sql`
- `migrations/core/db/mappings_db_schema/*.sql`

Upstream: https://github.com/discourse/discourse

`schema.json` records vendored SHA256 integrity and the upstream SHA1 values
expected by the native migration ledger. Redundant final blank lines are
normalized to pass repository whitespace checks; the original SHA256 is also
recorded for any normalized file. No schema statements are changed. `LICENSE.txt` is upstream's GPL version 2 license.
These tables belong to the migration interchange format, not Discourse's
production PostgreSQL schema. Update this pin only with corresponding native
reader/resolver compatibility checks. It is independent of the existing
Rails adapter's supported revision.
