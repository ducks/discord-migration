# Discord migration

Moves a Discord server's history into Discourse. Each channel becomes a
category, the conversations inside it become topics with titles, and members
become placeholder accounts they claim later by logging in with Discord.

**Status: alpha.** The whole pipeline runs end to end against a seeded test
server and a staging Discourse. It has not migrated a real community yet. See
the [quickstart](docs/quickstart.md#known-limits) for known limits.

Start with the [quickstart](docs/quickstart.md).

## How it works

```text
export      Discord bot -> local archive + attachments
group       messages -> conversations -> titled topics (model-assisted, recorded)
review      local workbench: fix groupings and mappings, approve for one site
bundle      approved plan + archive + attachments, hash-bound
import      Rails runner on the Discourse server, resumable, staff-only
claim       members log in with Discord; placeholders merge into their accounts
```

Native threads and forum posts are already topics. Ordinary channel chat
interleaves several conversations at once, so a model reads each message with its
recent context and decides which conversation it continues, or starts a new one
and names it. Every request and answer is recorded and can be replayed offline.
The model is optional: `plan` groups by threads, replies and time gaps instead.

Review is by exception. Defaults cover the common case (staff-only category per
channel, placeholder per author, low-confidence groupings tagged
`uncertain-grouping` instead of blocking), so an operator only handles what they
want to change.

## Principles

- Original bodies, authors, times, source IDs and media are preserved. Model
  output decides grouping and titles, never message text.
- Every source message is accounted for: imported, or excluded with a recorded
  reason. A channel the bot cannot read is not an empty channel.
- Nothing becomes public by default. Imports land in staff-only categories, no
  email or notifications are sent, and no staff rights come from Discord roles.
- Identities are never guessed from names or emails. Placeholders merge only
  when Discord login proves the user ID.
- Model calls are opt-in, budgeted and recorded. A migration never requires one.
- Only core Discourse features are used.

## Documentation

- [Quickstart](docs/quickstart.md): export to claimed accounts
- [Planning](docs/planning.md): deterministic plans, policies, exclusions
- [Grouping](docs/grouping.md): model grouping, titles, providers, measurements
- [Review](docs/review.md): the local workbench and approval
- [Importing](docs/importing.md): target requirements, what gets created, claiming
- [Fidelity](docs/fidelity.md): links, replies, attachments, reconciliation
- [Cutover](docs/cutover.md): deltas, final snapshot, recovery
- [Chat destination](docs/chat.md): importing into Discourse Chat instead
- [Development](docs/development.md): roadmap, architecture, checks

## Development

```sh
nix-shell
make lint
```

See [development](docs/development.md) for the roadmap and test targets. Keep
real archives, exports, model records and credentials out of version control.
