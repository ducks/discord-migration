use crate::{archive::Archive, hash, object_path, planner};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::Path,
    time::Instant,
};
#[derive(Debug, Serialize, Deserialize)]
pub struct Corpus {
    pub schema_version: u32,
    pub provenance: String,
    pub cases: Vec<Case>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Case {
    pub id: String,
    pub split: String,
    pub block_id: String,
    pub archive: String,
    pub labels: BTreeMap<String, Option<String>>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Predictions {
    pub corpus_hash: String,
    pub method: String,
    pub cases: BTreeMap<String, Run>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Run {
    pub archive_hash: String,
    pub assignments: BTreeMap<String, Option<String>>,
    #[serde(default)]
    pub candidates: BTreeMap<String, Vec<String>>,
    pub cost: Option<f64>,
    pub elapsed_ms: u64,
    pub reviewer_seconds: Option<f64>,
    pub error: Option<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Score {
    pub labeled_messages: usize,
    pub assigned_messages: usize,
    pub coverage: f64,
    pub true_positive_pairs: usize,
    pub false_merge_pairs: usize,
    pub missed_same_topic_pairs: usize,
    pub pair_precision: Option<f64>,
    pub pair_recall: Option<f64>,
    pub b3_precision: Option<f64>,
    pub b3_recall: Option<f64>,
    pub retrieval_hits: usize,
    pub retrieval_eligible: usize,
    pub retrieval_recall: Option<f64>,
}
fn ratio(n: usize, d: usize) -> Option<f64> {
    if d == 0 {
        None
    } else {
        Some(n as f64 / d as f64)
    }
}
pub fn score(
    labels: &BTreeMap<String, Option<String>>,
    run: &Run,
    archive: &Archive,
) -> Result<Score> {
    ensure!(
        run.archive_hash == hash(archive)?,
        "prediction bound to different archive"
    );
    ensure!(
        archive.messages.len() <= 1000,
        "evaluation case exceeds 1000 messages; split into annotated windows"
    );
    ensure!(
        labels.keys().eq(archive.messages.keys()),
        "labels must account for every source message (null means ambiguous)"
    );
    ensure!(
        labels.values().flatten().all(|s| !s.trim().is_empty()),
        "empty gold label"
    );
    for (id, group) in &run.assignments {
        ensure!(
            archive.messages.contains_key(id)
                && group.as_ref().is_none_or(|s| !s.trim().is_empty()),
            "invalid prediction ID or label"
        );
    }
    if let Some(cost) = run.cost {
        ensure!(cost.is_finite() && cost >= 0.0, "invalid cost");
    }
    if let Some(seconds) = run.reviewer_seconds {
        ensure!(
            seconds.is_finite() && seconds >= 0.0,
            "invalid review duration"
        );
    }
    let mut assigned_groups: BTreeMap<&str, &str> = BTreeMap::new();
    for (id, group) in &run.assignments {
        if let Some(group) = group {
            let channel = &archive.messages[id].channel_id;
            if let Some(previous) = assigned_groups.insert(group, channel) {
                ensure!(previous == channel, "prediction crosses channel boundary");
            }
        }
    }
    for (id, candidates) in &run.candidates {
        let current = archive
            .messages
            .get(id)
            .context("unknown candidate query")?;
        let mut seen = BTreeSet::new();
        for candidate in candidates {
            let message = archive
                .messages
                .get(candidate)
                .context("unknown candidate source")?;
            ensure!(
                seen.insert(candidate)
                    && message.channel_id == current.channel_id
                    && (message.created_at, candidate.parse::<u64>()?)
                        < (current.created_at, id.parse::<u64>()?),
                "candidate must be an earlier same-channel message"
            );
        }
    }
    let labeled: Vec<_> = labels
        .iter()
        .filter_map(|(id, label)| label.as_ref().map(|label| (id, label)))
        .collect();
    let prediction = |id: &String| {
        if run.error.is_some() {
            None
        } else {
            run.assignments.get(id).and_then(Option::as_ref)
        }
    };
    let assigned = labeled
        .iter()
        .filter(|(id, _)| prediction(id).is_some())
        .count();
    let (mut tp, mut fp, mut missed) = (0, 0, 0);
    for (i, (left, label)) in labeled.iter().enumerate() {
        for (right, other) in &labeled[i + 1..] {
            let same_prediction =
                prediction(left).is_some() && prediction(left) == prediction(right);
            match (label == other, same_prediction) {
                (true, true) => tp += 1,
                (false, true) => fp += 1,
                (true, false) => missed += 1,
                _ => {}
            }
        }
    }
    let (mut precision_sum, mut recall_sum) = (0.0, 0.0);
    for (id, label) in &labeled {
        if let Some(group) = prediction(id) {
            let gold_count = labeled.iter().filter(|(_, g)| g == label).count();
            let predicted_count = labeled
                .iter()
                .filter(|(i, _)| prediction(i) == Some(group))
                .count();
            let intersection = labeled
                .iter()
                .filter(|(i, g)| g == label && prediction(i) == Some(group))
                .count();
            precision_sum += intersection as f64 / predicted_count as f64;
            recall_sum += intersection as f64 / gold_count as f64;
        }
    }
    let (mut hits, mut eligible) = (0, 0);
    for (id, label) in &labeled {
        if run.candidates.is_empty() {
            break;
        }
        let candidates = run.candidates.get(*id).cloned().unwrap_or_default();
        let current = &archive.messages[*id];
        let earlier = labeled.iter().any(|(other, g)| {
            *g == *label
                && archive.messages[*other].channel_id == current.channel_id
                && (
                    archive.messages[*other].created_at,
                    other.parse::<u64>().unwrap(),
                ) < (current.created_at, id.parse::<u64>().unwrap())
        });
        if earlier {
            eligible += 1;
            if candidates
                .iter()
                .any(|c| labels.get(c).and_then(Option::as_ref) == Some(*label))
            {
                hits += 1;
            }
        }
    }
    Ok(Score {
        labeled_messages: labeled.len(),
        assigned_messages: assigned,
        coverage: ratio(assigned, labeled.len()).unwrap_or(0.0),
        true_positive_pairs: tp,
        false_merge_pairs: fp,
        missed_same_topic_pairs: missed,
        pair_precision: ratio(tp, tp + fp),
        pair_recall: ratio(tp, tp + missed),
        b3_precision: if labeled.is_empty() {
            None
        } else {
            Some(precision_sum / labeled.len() as f64)
        },
        b3_recall: if labeled.is_empty() {
            None
        } else {
            Some(recall_sum / labeled.len() as f64)
        },
        retrieval_hits: hits,
        retrieval_eligible: eligible,
        retrieval_recall: ratio(hits, eligible),
    })
}
fn read_input<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 16 * 1024 * 1024,
        "evaluation input exceeds 16 MiB; split annotated windows"
    );
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn evaluate(corpus_path: &Path, predictions: Option<&Path>, split: &str) -> Result<Value> {
    let predictions: Option<Predictions> = predictions.map(read_input).transpose()?;
    evaluate_with(corpus_path, predictions, split)
}

// Scores `group` reports directly, binding them to this corpus so no predictions file
// has to be assembled by hand.
pub fn evaluate_runs(
    corpus_path: &Path,
    runs: &[(String, std::path::PathBuf)],
    method: &str,
    split: &str,
) -> Result<Value> {
    let corpus: Corpus = read_input(corpus_path)?;
    let mut cases = BTreeMap::new();
    for (case, path) in runs {
        ensure!(
            corpus.cases.iter().any(|c| &c.id == case),
            "unknown evaluation case {case}"
        );
        let run: Run = read_input(path)?;
        ensure!(
            cases.insert(case.clone(), run).is_none(),
            "duplicate run for case {case}"
        );
    }
    let predictions = Predictions {
        corpus_hash: hash(&corpus)?,
        method: method.to_owned(),
        cases,
    };
    evaluate_with(corpus_path, Some(predictions), split)
}

fn evaluate_with(
    corpus_path: &Path,
    predictions: Option<Predictions>,
    split: &str,
) -> Result<Value> {
    ensure!(
        matches!(split, "development" | "heldout"),
        "split must be development or heldout"
    );
    let corpus: Corpus = read_input(corpus_path)?;
    ensure!(
        corpus.schema_version == 1 && !corpus.cases.is_empty(),
        "invalid evaluation corpus"
    );
    let corpus_hash = hash(&corpus)?;
    if let Some(p) = &predictions {
        ensure!(
            p.corpus_hash == corpus_hash,
            "predictions bound to different corpus"
        );
    }
    let mut blocks = BTreeMap::new();
    let mut ids = BTreeSet::new();
    for case in &corpus.cases {
        ensure!(
            !case.id.is_empty()
                && !case.block_id.is_empty()
                && matches!(case.split.as_str(), "development" | "heldout")
                && ids.insert(&case.id),
            "invalid or duplicate evaluation case"
        );
        if let Some(previous) = blocks.insert(&case.block_id, &case.split) {
            ensure!(
                previous == &case.split,
                "block leaks across development and heldout"
            );
        }
    }
    let root = corpus_path.parent().unwrap_or_else(|| Path::new("."));
    let mut results = vec![];
    let mut scores = vec![];
    for case in corpus.cases.iter().filter(|c| c.split == split) {
        let archive: Archive = read_input(&object_path(root, &case.archive)?)?;
        archive.validate()?;
        ensure!(
            archive.messages.len() <= 1000,
            "evaluation case exceeds 1000 messages; split into annotated windows"
        );
        let run = if let Some(predictions) = &predictions {
            predictions.cases.get(&case.id).cloned().unwrap_or(Run {
                archive_hash: hash(&archive)?,
                assignments: BTreeMap::new(),
                candidates: BTreeMap::new(),
                cost: None,
                elapsed_ms: 0,
                reviewer_seconds: None,
                error: Some("missing prediction case".into()),
            })
        } else {
            let start = Instant::now();
            let plan = planner::build(&archive, &planner::Config::default())?;
            Run {
                archive_hash: hash(&archive)?,
                assignments: plan
                    .topics
                    .iter()
                    .flat_map(|t| {
                        t.message_ids
                            .iter()
                            .map(|id| (id.clone(), Some(t.id.clone())))
                    })
                    .collect(),
                candidates: BTreeMap::new(),
                cost: Some(0.0),
                elapsed_ms: start.elapsed().as_millis().try_into()?,
                reviewer_seconds: None,
                error: None,
            }
        };
        let scored = score(&case.labels, &run, &archive)?;
        results.push(json!({"case_id":case.id,"archive_hash":run.archive_hash,"score":scored,"cost":run.cost,"elapsed_ms":run.elapsed_ms,"reviewer_seconds":run.reviewer_seconds,"error":run.error}));
        scores.push(scored);
    }
    ensure!(!scores.is_empty(), "no cases in requested split");
    let total: usize = scores.iter().map(|s| s.labeled_messages).sum();
    let assigned: usize = scores.iter().map(|s| s.assigned_messages).sum();
    let tp = scores.iter().map(|s| s.true_positive_pairs).sum();
    let fp: usize = scores.iter().map(|s| s.false_merge_pairs).sum();
    let missed: usize = scores.iter().map(|s| s.missed_same_topic_pairs).sum();
    Ok(
        json!({"schema_version":1,"corpus_hash":corpus_hash,"provenance":corpus.provenance,"split":split,"method":predictions.as_ref().map(|p|p.method.as_str()).unwrap_or("deterministic-v1"),"cases":results,"aggregate":{"labeled_messages":total,"coverage":ratio(assigned,total),"pair_precision":ratio(tp,tp+fp),"pair_recall":ratio(tp,tp+missed),"false_merge_pairs":fp,"missed_same_topic_pairs":missed},"release_gate":"not established: requires representative held-out real data and measured human correction time"}),
    )
}
pub fn write_report(report: &impl serde::Serialize, path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    {
        use std::io::Write;
        let mut writer = std::io::BufWriter::new(&mut file);
        serde_json::to_writer_pretty(&mut writer, report)?;
        writer.flush()?;
    }
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    Ok(())
}
