use discord_migration::{
    archive::Archive,
    evaluation::{evaluate, evaluate_runs, score, Run},
    hash,
};
use std::{collections::BTreeMap, path::Path};
fn data() -> (Archive, BTreeMap<String, Option<String>>, Run) {
    let archive = Archive::load(Path::new("fixtures/evaluation/interleaved.json")).unwrap();
    let labels = [("100", "a"), ("101", "b"), ("102", "a"), ("103", "b")]
        .into_iter()
        .map(|(a, b)| (a.into(), Some(b.into())))
        .collect::<BTreeMap<_, _>>();
    let run = Run {
        archive_hash: hash(&archive).unwrap(),
        assignments: labels.clone(),
        candidates: BTreeMap::new(),
        cost: Some(0.0),
        elapsed_ms: 0,
        reviewer_seconds: None,
        error: None,
    };
    (archive, labels, run)
}
#[test]
fn scores_false_merges_fragmentation_abstention_and_failures() {
    let (a, gold, mut run) = data();
    let perfect = score(&gold, &run, &a).unwrap();
    assert_eq!(perfect.pair_precision, Some(1.0));
    assert_eq!(perfect.b3_recall, Some(1.0));
    for label in run.assignments.values_mut() {
        *label = Some("one".into());
    }
    let merged = score(&gold, &run, &a).unwrap();
    assert_eq!(merged.false_merge_pairs, 4);
    assert_eq!(merged.pair_recall, Some(1.0));
    run.assignments = gold
        .keys()
        .map(|id| (id.clone(), Some(id.clone())))
        .collect();
    let split = score(&gold, &run, &a).unwrap();
    assert_eq!(split.missed_same_topic_pairs, 2);
    assert_eq!(split.pair_precision, None);
    run.assignments = gold.clone();
    run.assignments.insert("102".into(), None);
    let abstained = score(&gold, &run, &a).unwrap();
    assert_eq!(abstained.coverage, 0.75);
    assert_eq!(abstained.pair_recall, Some(0.5));
    run.error = Some("provider failed".into());
    assert_eq!(score(&gold, &run, &a).unwrap().coverage, 0.0);
}
#[test]
fn retrieval_is_separate_and_rejects_future_candidate_leakage() {
    let (a, gold, mut run) = data();
    run.candidates.insert("102".into(), vec!["100".into()]);
    run.candidates.insert("103".into(), vec!["100".into()]);
    assert_eq!(score(&gold, &run, &a).unwrap().retrieval_recall, Some(0.5));
    run.candidates.insert("100".into(), vec!["103".into()]);
    assert!(score(&gold, &run, &a).is_err());
    run.candidates.clear();
    run.archive_hash = "0".repeat(64);
    assert!(score(&gold, &run, &a).is_err());
}
#[test]
fn baseline_records_known_interleaving_failures_without_claiming_model_quality() {
    let report = evaluate(
        Path::new("fixtures/evaluation/corpus.json"),
        None,
        "heldout",
    )
    .unwrap();
    assert_eq!(report["cases"].as_array().unwrap().len(), 5);
    assert!(report["aggregate"]["false_merge_pairs"].as_u64().unwrap() > 0);
    assert!(report["release_gate"]
        .as_str()
        .unwrap()
        .starts_with("not established"));
}

#[test]
fn evaluator_rejects_oversized_input_before_parsing() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("corpus.json");
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(16 * 1024 * 1024 + 1).unwrap();
    assert!(evaluate(&path, None, "development")
        .unwrap_err()
        .to_string()
        .contains("exceeds 16 MiB"));
}
#[test]
fn group_reports_score_directly_against_a_corpus_case() {
    let corpus = Path::new("fixtures/evaluation/corpus.json");
    let cases: serde_json::Value = serde_json::from_slice(&std::fs::read(corpus).unwrap()).unwrap();
    let case = cases["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "interleaved")
        .unwrap();
    let archive =
        Archive::load(&Path::new("fixtures/evaluation").join(case["archive"].as_str().unwrap()))
            .unwrap();
    let labels: BTreeMap<String, Option<String>> =
        serde_json::from_value(case["labels"].clone()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("run.json");
    let run = Run {
        archive_hash: hash(&archive).unwrap(),
        assignments: labels,
        candidates: BTreeMap::new(),
        cost: Some(0.01),
        elapsed_ms: 5,
        reviewer_seconds: None,
        error: None,
    };
    std::fs::write(&report, serde_json::to_vec(&run).unwrap()).unwrap();
    let runs = vec![("interleaved".to_owned(), report.clone())];
    let result = evaluate_runs(corpus, &runs, "test/model", "development").unwrap();
    assert_eq!(result["method"], "test/model");
    let scored = result["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["case_id"] == "interleaved")
        .unwrap();
    assert_eq!(scored["score"]["pair_precision"], 1.0);
    // Cases without a run still count as failures rather than disappearing.
    assert!(result["cases"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["error"] == "missing prediction case"));
    let unknown = vec![("nope".to_owned(), report.clone())];
    assert!(evaluate_runs(corpus, &unknown, "m", "development").is_err());
    let twice = vec![runs[0].clone(), runs[0].clone()];
    assert!(evaluate_runs(corpus, &twice, "m", "development").is_err());
}
