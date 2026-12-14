# Local migration review

Run `discord-migration review --archive archive.json --plan plan.jsonl
--journal review-journal` and open the URL printed by the command. The server
binds only to 127.0.0.1 (default port 8766). It serves plain HTML, CSS and
JavaScript; there is no frontend build, hosted service, or external asset.
The underlying editing module is independent of HTTP.

The URL contains a random session token in its fragment. The page removes it
from the address bar and keeps it in memory. Reload using the page's Reload
button; reopening the printed URL also works. A process restart generates a
new token. Treat the printed URL as private. API requests require the token;
mutations also require the exact origin, and every request checks Host.
Source messages and names are rendered as text, never HTML or remote media.

Select messages across pages, then split them into a new topic or move them to
an existing topic ID. Merge topics by entering the destination ID. Source
chronology and authorship are preserved. Cross-channel moves are rejected.
Uncertain groupings import as topics tagged `uncertain-grouping` unless the
planning config sets `uncertain_policy = "review"`; confirming one here removes
the tag. Exclusions and
accepted source losses require reasons. Size limits require edits or an
explicitly regenerated plan, rather than an acknowledgement. Select one message
and set a character limit to review exact message chunks; choose boundaries that
preserve Markdown syntax, and leave room for imported metadata.

By default each channel with imported messages gets its own category, named after
the channel and readable by staff only; admins open categories up in Discourse
after import. Threads follow their parent channel, except private threads whose
audience differs, which still need a mapping so they cannot become visible when
the parent category is opened. Override exceptions in the category mapping, which
shows the source audience and its permission evidence: enter the target category
key and target group IDs, or explicitly select public. Set
`category_policy = "explicit"` to require a mapping for every channel.
Target permission validation still belongs to the importer; entering a mapping
here does not establish that the target is safe. By default every author who posted gets a placeholder account named after their
Discord display name (lowercased, made valid, at most 20 characters, numbered on
collision in source-ID order). Reviewers only override exceptions with an existing
Discourse user ID or another placeholder username; names are never matched to
existing accounts. Set `identity_policy = "explicit"` in the planning config to
require a decision for every author instead.

Approval requires no unresolved issues and binds the exact plan hash and target
instance identifier. Approval is not a signature or permission to publish from
the browser. Any edit, including undo, creates a new revision and clears it.
Export writes a versioned JSONL file within the journal directory.

Each successful edit creates a private immutable revision file with the previous
hash and complete resulting plan. On restart the journal is validated and
replayed, including undo history. A stale revision cannot overwrite another
edit. Files are atomically persisted without overwriting existing files; a
failed write leaves the previous revision active. This is process-crash recovery,
not a claim of power-loss durability. Do not edit journal files manually.

Topic lists, issues, mappings and messages are paginated in groups of 50.
Active metadata and undo indexes live in SQLite. Revision files remain complete
plan snapshots, streamed on write and restart; disk use grows with plan size times
revision count. See the [working-set contract](bounded-memory.md).
Archive changes require a new baseline and journal. Automatic rebase of manual
edits is not implemented; delta comparison is tracked in slice 010.

## Verification

`make lint` includes Rust revision/accounting/approval tests and real HTTP tests
for authentication, origin checks, stale edits, export and restart recovery.
`make review-browser` runs Chromium against synthetic empty, uncertain,
interleaved and restricted archives, checks hostile content rendering and
split/undo interactions, and saves desktop/mobile screenshots under
`artifacts/review-*/`. It requires the project Nix shell's browser tooling.
No private transcript or live API credential is used.
