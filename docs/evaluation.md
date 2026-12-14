# Conversation grouping evaluation

```sh
cargo run -- evaluate --corpus fixtures/evaluation/corpus.json \
  --split heldout --output /tmp/discord-baseline.json
```

Without `--predictions`, this evaluates the actual deterministic planner.
It makes no model requests. The checked-in corpus has 40 synthetic messages in
10 development/held-out windows, covering interleaving, short acknowledgments,
code/logs, multilingual text, ambiguous replies and instructions embedded in
source content. It is a regression suite, not the planned representative
300-message real-history pilot. Native threads, old explicit replies and missing
media are independently covered by planner/export tests.

A corpus declares its provenance and cases. Each case has `id`, `split`,
`block_id`, relative archive filename and a `labels` map for every message ID.
Labels are conversation identifiers, or null for genuinely ambiguous messages.
No block ID may occur across both splits. Operators must also check for semantic
near-duplicates; the validator cannot infer whether two differently named blocks
are independent. Case archives are limited to 1000 messages for bounded pairwise
scoring. Archive paths cannot escape the corpus directory.

`--run CASE_ID=REPORT` (repeatable, with an optional `--method` label) scores the
`--report` file written by `group` directly; the evaluator binds it to the corpus.

`--predictions FILE` scores recorded output with this shape:

```json
{
  "corpus_hash": "HASH_OF_TYPED_CORPUS",
  "method": "provider/model + prompt/config revision",
  "cases": {
    "case-id": {
      "archive_hash": "HASH_OF_TYPED_ARCHIVE",
      "assignments": {"100": "conversation-A", "101": null},
      "candidates": {"100": [], "101": ["100"]},
      "cost": 0.001,
      "elapsed_ms": 500,
      "reviewer_seconds": null,
      "error": null
    }
  }
}
```

This is a format example, not a measured model result. Slice 006 supplies the
provider adapters and request-bound replay ledger. Gold labels are consumed by
the scorer only, never sent to providers. Any provider error should be retained
in `error` with cost/latency; its assignments count as abstentions. Missing cases
also count as failures rather than disappearing from coverage. Invalid/stale
prediction artifacts fail validation. Unknown costs and unmeasured human time
are null, never invented as zero.

Metrics:

- Pair precision penalizes merging different gold conversations; pair recall
  penalizes splitting a gold conversation or abstaining from its members.
- False-merge and missed-same-topic pair counts remain visible alongside ratios.
- B-cubed precision/recall average per-message cluster overlap; abstentions
  contribute zero. Per-case scores remain separate to expose weak windows.
- Coverage is assigned / adjudicated messages. Null gold labels are excluded
  from these quality metrics; they are still retained in the source archive.
- Candidate retrieval is measured separately from assignment when a candidate
  trace is supplied. All eligible labeled messages are in its denominator,
  including omitted trace entries. No trace means unavailable, not perfect.
  Candidates must be earlier same-channel source messages; future evidence is
  rejected to prevent leakage.

No report currently certifies a release quality gate. Representative real
history, confidence intervals across independent windows, per-conversation
review, repeated provider runs and measured human correction time remain
required before enabling automatic grouping by default. Tune prompts and
thresholds only on development data. Costs include retries and failed calls;
measure total workflow time separately from API-call latency.

Evaluation is for annotated windows: each corpus, predictions file and case
archive has a 16 MiB input bound checked before JSON parsing. Cases retain their
1,000-message limit, checked before baseline planning. Split larger evaluations
into separate inputs; these limits do not restrict migration archive size.
