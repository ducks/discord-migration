# Fidelity and reconciliation

The importer runs a second pass after all posts exist. It rewrites same-guild
Discord message URLs to target posts and sets the native reply relationship when
the parent is an earlier post in the same topic; Discourse shows that reply, so
no text is added. A reply to a post elsewhere gets an "In reply to @user" link.
Missing/out-of-scope replies are labeled as not imported, with their source ID.
Links to a chunked message resolve to its first target post.

Known user mentions become their explicitly mapped target username. Unmapped
users, roles, channel mentions and custom emoji become labeled source-ID text.
Custom emoji binaries are not fetched. Spoilers become Discourse spoiler markup.
Source spoilers require the bundled spoiler-alert plugin; preflight verifies
actual target rendering before any writes.
Fenced and indented code stay untouched. Lines containing inline backticks are
conservatively left unchanged, including any prose references on that line.
This favors source preservation over speculative Markdown parsing.

Embeds, reactions, polls, stickers and components are retained as labeled JSON
metadata where present in the archived message response. System message types
are labeled similarly. Reactions never create Discourse likes; no native polls,
stickers, role permissions or edit histories are fabricated. Original message
JSON and raw pages remain in the bundle. Thread lock/archive state and tags stay
in source provenance; they are not automatically translated to target settings.

## Explicit message chunks

The review page can split one selected source message at a chosen maximum number
of Unicode characters. Every part is displayed for review and the action clears
approval. Exact parts can also be supplied in planning config under
`message_chunks` as source-ID-to-string-array mappings. Parts must concatenate
exactly to the original available body, with no gaps, reordering or empty parts.
Excluded messages cannot have chunks. Topic limits count resulting target posts,
not only source messages.

This is an explicit text partition. Review boundaries carefully for Markdown,
code, links and combining characters: splitting within syntax can change how an
individual part renders. Choose appropriate boundaries in the planning config
when needed. The importer never silently truncates or partitions messages.
Leave room below the target post limit for attachment links, reply links and
preserved metadata. Rendered bodies exceeding the limit fail explicitly.

The first part keeps the source marker. Later parts use stable `:part:N` markers,
keep the same author/date/topic, and link back to the first part. Attachments,
reply metadata and unsupported-feature metadata belong to the first part.
The reconciliation report enumerates every target part per source message.

## Read-only verification

```sh
RAILS_ENV=production bundle exec rails runner /path/importer/run.rb \
  --bundle /path/bundle --verify > reconciliation.json
```

Verification loads existing mappings without creating or repairing anything.
It checks target ownership, dates, exact expected rendered raw content, reply
relationships, topic membership/counts, staff-only staging permissions and
attachment references. Operator changes fail rather than getting overwritten.
The report includes source cutoff, exclusions, accepted losses, target IDs/URLs,
message parts, preserved feature types and binary evidence.

Each upload records its source SHA256 and the actual bytes read back from target
storage immediately after creation. If Discourse transforms an upload, both
hashes and the pinned processing revision are recorded. Later verification reads
the actual target object again and compares it with that creation evidence.
Unexpected changes fail. This costs a full read of each referenced target binary;
it is deliberately not inferred from database hashes or filenames.

Tests use real Discourse and a private local MinIO bucket. They cover literal
code, Unicode, spoilers, mentions, metadata, cross-topic replies, source chunks,
attachment-only messages, no fabricated likes/alerts, real SVG sanitization,
anonymous object denial and detection of corrupted target bytes. Run
`nix-shell --run 'make test-importer'`.

The slice does not establish representative Discord export completeness or
production cutover safety. Those remain live-source and operational gates.
