use discord_migration::{
    archive::Archive,
    decision::{self, Decider, Decision, Ledger, Protocol, Record},
    grouping::{self, Config},
    hash, planner,
};
use serde_json::{json, Value};
use std::{collections::VecDeque, path::Path};
struct Scripted {
    choices: VecDeque<String>,
    requests: Vec<Value>,
    records: Option<std::path::PathBuf>,
}
impl Decider for Scripted {
    fn decide(&mut self, id: &str, request: &Value) -> anyhow::Result<Decision> {
        self.requests.push(request.clone());
        let scripted = self.choices.pop_front().expect("unexpected model call");
        // "choice=Title" also returns a title, as the chat protocol can.
        let (choice, title) = match scripted.split_once('=') {
            Some((choice, title)) => (
                choice.to_owned(),
                Some(title.to_owned()).filter(|t| !t.is_empty()),
            ),
            None => (scripted, None),
        };
        if choice == "failure" {
            anyhow::bail!("test provider unavailable")
        }
        if let Some(root) = &self.records {
            let labels = request["questions"]["assignment"]["criteria"]
                .as_object()
                .unwrap();
            let probabilities: serde_json::Map<_, _> = labels
                .keys()
                .map(|key| (key.clone(), json!(if *key == choice { 1.0 } else { 0.0 })))
                .collect();
            let response = json!({"answers":{"assignment":{"type":"choice","choice":choice,"probabilities":probabilities}},"usage":{"cost":0.001}});
            let record = Record {
                request_sha256: hash(request)?,
                request: request.clone(),
                response: Some(response),
                error: None,
                elapsed_ms: 1,
            };
            discord_migration::evaluation::write_report(
                &serde_json::to_value(record)?,
                &root.join(format!("{id}.json")),
            )?;
        }
        Ok(Decision {
            choice,
            confidence: 1.0,
            title,
        })
    }
}
fn script(choices: &[&str]) -> Scripted {
    Scripted {
        choices: choices.iter().map(|c| c.to_string()).collect(),
        requests: vec![],
        records: None,
    }
}
fn archive() -> Archive {
    Archive::load(Path::new("fixtures/evaluation/interleaved.json")).unwrap()
}
#[test]
fn contextual_choices_rejoin_nonadjacent_conversations_and_replay_exactly() {
    let a = archive();
    let cfg = Config::default();
    let dir = tempfile::tempdir().unwrap();
    let mut scripted = script(&["new", "c1", "c1"]);
    scripted.records = Some(dir.path().into());
    let (plan, run) =
        grouping::group(&a, &planner::Config::default(), &cfg, &mut scripted).unwrap();
    assert_eq!(plan.topics.len(), 2);
    assert_eq!(run.assignments["100"], run.assignments["102"]);
    assert_eq!(run.assignments["101"], run.assignments["103"]);
    assert_ne!(run.assignments["100"], run.assignments["101"]);
    let third: Value =
        serde_json::from_str(scripted.requests[1]["state"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(third["candidates"].as_array().unwrap().len(), 2);
    let mut ledger = Ledger::new(dir.path(), Protocol::Decisions, false, 10, 1.0).unwrap();
    let (replayed, _) =
        grouping::group(&a, &planner::Config::default(), &cfg, &mut ledger).unwrap();
    assert_eq!(plan.digest().unwrap(), replayed.digest().unwrap());
    assert_eq!(ledger.calls, 3);
    assert_eq!(ledger.reported_cost(), Some(0.003));
    disk_replay_parity(&a, &cfg, dir.path(), 10, &plan, &run);
    let mut changed = scripted.requests[0].clone();
    changed["model"] = json!("other/model");
    assert!(ledger.decide("101", &changed).is_err());
}
#[test]
fn failures_and_ambiguous_choices_are_preserved_without_assigning_confidence() {
    let a = archive();
    let mut scripted = script(&["uncertain", "failure", "invented"]);
    let (plan, run) = grouping::group(
        &a,
        &planner::Config::default(),
        &Config::default(),
        &mut scripted,
    )
    .unwrap();
    assert_eq!(
        plan.topics
            .iter()
            .map(|t| t.message_ids.len())
            .sum::<usize>(),
        4
    );
    let issue = |plan: &discord_migration::plan::Plan, id: &str| {
        plan.unresolved
            .iter()
            .any(|s| s.starts_with(&format!("decision:{id}:")))
    };
    // Abstentions (101 ambiguous, 103 unknown candidate) become tagged provisional topics;
    // a failed call (102) is not a judgement and still blocks.
    for id in ["101", "102", "103"] {
        assert_eq!(run.assignments[id], None);
    }
    for id in ["101", "103"] {
        assert!(!issue(&plan, id));
        assert!(
            plan.assignment_reasons[id].starts_with("uncertain: "),
            "{id}"
        );
    }
    assert!(issue(&plan, "102"));
    let review = planner::Config {
        uncertain_policy: discord_migration::plan::UncertainPolicy::Review,
        ..Default::default()
    };
    let mut scripted = script(&["uncertain", "failure", "invented"]);
    let (blocking, _) = grouping::group(&a, &review, &Config::default(), &mut scripted).unwrap();
    for id in ["101", "102", "103"] {
        assert!(issue(&blocking, id), "{id}");
    }
    plan.validate(&a).unwrap();
}
#[test]
fn old_explicit_reply_overrides_window_and_empty_window_is_not_a_new_topic_claim() {
    let mut a = archive();
    let late = a.messages["100"].created_at + chrono::Duration::days(2);
    a.manifest.cutoff = late;
    a.messages.get_mut("102").unwrap().created_at = late;
    a.messages.get_mut("103").unwrap().created_at = late;
    a.messages.get_mut("102").unwrap().reply_to = Some("100".into());
    let mut scripted = script(&["new", "new"]);
    let (_, run) = grouping::group(
        &a,
        &planner::Config::default(),
        &Config::default(),
        &mut scripted,
    )
    .unwrap();
    assert_eq!(run.assignments["100"], run.assignments["102"]);
    assert_eq!(scripted.requests.len(), 2);
    a.messages.get_mut("102").unwrap().reply_to = None;
    let mut scripted = script(&["new", "new"]);
    let (plan, run) = grouping::group(
        &a,
        &planner::Config::default(),
        &Config::default(),
        &mut scripted,
    )
    .unwrap();
    assert_eq!(run.assignments["102"], None);
    assert!(plan.assignment_reasons["102"].contains("outside candidate window"));
}
#[test]
fn response_contract_rejects_unknown_labels_truncation_and_bad_probabilities() {
    let choices = vec!["new".into(), "uncertain".into(), "c0".into()];
    let request = decision::request(
        "scaledown/classify-1",
        Protocol::Decisions,
        &json!({}),
        &choices,
    );
    let response = json!({"answers":{"assignment":{"type":"choice","choice":"c0","probabilities":{"new":0.1,"uncertain":0.0,"c0":0.9}}}});
    assert_eq!(
        decision::parse(&response, Protocol::Decisions, &request)
            .unwrap()
            .choice,
        "c0"
    );
    let mut bad = response.clone();
    bad["answers"]["assignment"]["probabilities"]["c0"] = json!(3);
    assert!(decision::parse(&bad, Protocol::Decisions, &request).is_err());
    let request = decision::request("baseline", Protocol::Chat, &json!({}), &choices);
    let response = json!({"choices":[{"finish_reason":"length","message":{"content":"{}"}}]});
    assert!(decision::parse(&response, Protocol::Chat, &request).is_err());
}

#[test]
fn replay_call_budget_leaves_remaining_messages_unassigned() {
    let a = archive();
    let dir = tempfile::tempdir().unwrap();
    let mut scripted = script(&["new", "c1", "c1"]);
    scripted.records = Some(dir.path().into());
    grouping::group(
        &a,
        &planner::Config::default(),
        &Config::default(),
        &mut scripted,
    )
    .unwrap();
    let mut ledger = Ledger::new(dir.path(), Protocol::Decisions, false, 1, 1.0).unwrap();
    let (plan, run) = grouping::group(
        &a,
        &planner::Config::default(),
        &Config::default(),
        &mut ledger,
    )
    .unwrap();
    assert_eq!(ledger.calls, 1);
    disk_replay_parity(&a, &Config::default(), dir.path(), 1, &plan, &run);
    assert_eq!(run.assignments["102"], None);
    assert!(plan
        .unresolved
        .iter()
        .any(|s| s.contains("budget exhausted")));
}

fn disk_parity(a: &Archive, planning: &planner::Config, config: &Config, choices: &[&str]) {
    use discord_migration::{disk_archive::DiskArchive, disk_grouping};
    let mut expected_decider = script(choices);
    let (expected, mut expected_run) =
        grouping::group(a, planning, config, &mut expected_decider).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("archive.json");
    std::fs::write(&path, serde_json::to_vec(a).unwrap()).unwrap();
    let mut actual_decider = script(choices);
    let (actual, mut actual_run) = disk_grouping::group(
        DiskArchive::open(&path).unwrap(),
        planning,
        config,
        &mut actual_decider,
    )
    .unwrap();
    assert_eq!(actual.digest().unwrap(), expected.digest().unwrap());
    assert_eq!(actual_decider.requests, expected_decider.requests);
    expected_run.elapsed_ms = 0;
    actual_run.elapsed_ms = 0;
    let mut bytes = Vec::new();
    actual_run.write(&actual, &mut bytes).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        serde_json::to_value(expected_run).unwrap()
    );
}

#[test]
fn indexed_grouping_preserves_requests_plans_abstention_and_explicit_replies() {
    let mut a = archive();
    let p = planner::Config::default();
    let c = Config::default();
    disk_parity(&a, &p, &c, &["new", "c1", "c1"]);
    disk_parity(&a, &p, &c, &["uncertain", "failure", "invented"]);
    let late = a.messages["100"].created_at + chrono::Duration::days(2);
    a.manifest.cutoff = late;
    a.messages.get_mut("102").unwrap().created_at = late;
    a.messages.get_mut("103").unwrap().created_at = late;
    a.messages.get_mut("102").unwrap().reply_to = Some("100".into());
    disk_parity(&a, &p, &c, &["new", "new"]);
    a.messages.get_mut("102").unwrap().reply_to = None;
    disk_parity(&a, &p, &c, &["new", "new"]);
    let mut p = planner::Config::default();
    p.overrides.insert("100".into(), "manual".into());
    p.exclusions.insert("101".into(), "test excluded".into());
    disk_parity(&archive(), &p, &c, &["c0", "new"]);
    let a = Archive::load(Path::new("fixtures/archive.json")).unwrap();
    disk_parity(&a, &planner::Config::default(), &c, &["new", "new", "new"]);
}

#[test]
fn oversized_replay_record_is_rejected_before_parsing() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("100.json"),
        " ".repeat(2 * 1024 * 1024 + 1),
    )
    .unwrap();
    let mut ledger = Ledger::new(root.path(), Protocol::Decisions, false, 10, 1.0).unwrap();
    assert!(ledger
        .decide("100", &json!({}))
        .unwrap_err()
        .to_string()
        .contains("exceeds 2 MiB"));
}

fn disk_replay_parity(
    a: &Archive,
    config: &Config,
    records: &Path,
    calls: usize,
    expected: &discord_migration::plan::Plan,
    run: &discord_migration::evaluation::Run,
) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("archive.json");
    std::fs::write(&path, serde_json::to_vec(a).unwrap()).unwrap();
    let mut ledger = Ledger::new(records, Protocol::Decisions, false, calls, 1.0).unwrap();
    let (plan, mut actual) = discord_migration::disk_grouping::group(
        discord_migration::disk_archive::DiskArchive::open(&path).unwrap(),
        &planner::Config::default(),
        config,
        &mut ledger,
    )
    .unwrap();
    assert_eq!(plan.digest().unwrap(), expected.digest().unwrap());
    let mut expected = serde_json::to_value(run).unwrap();
    expected["elapsed_ms"] = json!(0);
    actual.elapsed_ms = 0;
    let mut bytes = Vec::new();
    actual.write(&plan, &mut bytes).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
}

#[test]
fn indexed_candidate_window_preserves_omitted_counts_and_recent_context() {
    let mut a = archive();
    let template = a.messages["100"].clone();
    a.messages.clear();
    for i in 0..24 {
        let mut message = template.clone();
        message.id = (100 + i).to_string();
        message.created_at += chrono::Duration::seconds(i);
        a.messages.insert(message.id.clone(), message);
    }
    a.manifest.cutoff = template.created_at + chrono::Duration::seconds(24);
    let mut choices = vec!["new"; 23];
    choices[22] = "c7";
    disk_parity(
        &a,
        &planner::Config::default(),
        &Config::default(),
        &choices,
    );
}
#[test]
fn threshold_and_provider_settings_stay_out_of_requests_so_records_replay() {
    let a = archive();
    let dir = tempfile::tempdir().unwrap();
    let mut scripted = script(&["new", "c1", "c1"]);
    scripted.records = Some(dir.path().into());
    grouping::group(
        &a,
        &planner::Config::default(),
        &Config::default(),
        &mut scripted,
    )
    .unwrap();
    let state: Value =
        serde_json::from_str(scripted.requests[0]["state"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(state["version"], grouping::VERSION);
    assert_eq!(
        state["config"],
        json!({"max_candidates": 8, "recent_seconds": 86400, "excerpt_chars": 1200, "context_messages": 10})
    );
    // A different threshold replays the same recorded decisions without new calls.
    let rescored = Config {
        threshold: 0.5,
        ..Default::default()
    };
    let mut ledger = Ledger::new(dir.path(), Protocol::Decisions, false, 10, 1.0).unwrap();
    grouping::group(&a, &planner::Config::default(), &rescored, &mut ledger).unwrap();
    assert_eq!(ledger.calls, 3);
    // Settings that change what the model sees still invalidate records.
    let narrower = Config {
        excerpt_chars: 100,
        ..Default::default()
    };
    let mut ledger = Ledger::new(dir.path(), Protocol::Decisions, false, 10, 1.0).unwrap();
    let (plan, _) =
        grouping::group(&a, &planner::Config::default(), &narrower, &mut ledger).unwrap();
    assert!(plan
        .unresolved
        .iter()
        .any(|i| i.contains("replay request changed")));
}

fn preceding(request: &Value) -> Vec<(String, String)> {
    let state: Value = serde_json::from_str(request["state"]["text"].as_str().unwrap()).unwrap();
    state["preceding"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["id"].as_str().unwrap().to_owned(),
                m["conversation"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}
#[test]
fn requests_show_preceding_channel_messages_labelled_by_conversation() {
    let a = archive();
    let mut scripted = script(&["new", "c1", "c1"]);
    grouping::group(
        &a,
        &planner::Config::default(),
        &Config::default(),
        &mut scripted,
    )
    .unwrap();
    // 101 starts a topic; 102 rejoins 100 (c1); 103 rejoins 101 (c1).
    let pairs = |v: &[(&str, &str)]| -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    };
    assert_eq!(preceding(&scripted.requests[0]), pairs(&[("100", "c0")]));
    assert_eq!(
        preceding(&scripted.requests[1]),
        pairs(&[("100", "c1"), ("101", "c0")])
    );
    assert_eq!(
        preceding(&scripted.requests[2]),
        pairs(&[("100", "c0"), ("101", "c1"), ("102", "c0")])
    );
    // Conversations not offered as candidates are labelled other, and the window is bounded.
    let narrow = Config {
        max_candidates: 1,
        context_messages: 2,
        ..Default::default()
    };
    let mut scripted = script(&["new", "new", "c0"]);
    grouping::group(&a, &planner::Config::default(), &narrow, &mut scripted).unwrap();
    assert_eq!(
        preceding(&scripted.requests[2]),
        pairs(&[("101", "other"), ("102", "c0")])
    );
    disk_parity(
        &a,
        &planner::Config::default(),
        &narrow,
        &["new", "new", "c0"],
    );
    let none = Config {
        context_messages: 0,
        ..Default::default()
    };
    disk_parity(&a, &planner::Config::default(), &none, &["new", "c1", "c1"]);
}

#[test]
fn requests_carry_author_display_names() {
    let a = archive();
    let mut scripted = script(&["new", "c1", "c1"]);
    grouping::group(
        &a,
        &planner::Config::default(),
        &Config::default(),
        &mut scripted,
    )
    .unwrap();
    let state: Value =
        serde_json::from_str(scripted.requests[0]["state"]["text"].as_str().unwrap()).unwrap();
    let author = &a.authors[&a.messages["101"].author_id].name;
    assert_eq!(state["current"]["author"], json!(author));
    assert!(state["preceding"][0]["author"].is_string());
    assert!(state["candidates"][0]["messages"][0]["author"].is_string());
}
#[test]
fn group_cli_sizes_the_call_budget_to_the_archive_by_default() {
    let a = archive();
    let records = tempfile::tempdir().unwrap();
    let mut scripted = script(&["new", "c1", "c1"]);
    scripted.records = Some(records.path().into());
    grouping::group(
        &a,
        &planner::Config::default(),
        &Config::default(),
        &mut scripted,
    )
    .unwrap();
    let out = tempfile::tempdir().unwrap();
    let run = |extra: &[&str]| -> Value {
        let tag = extra.len().to_string();
        let output = out.path().join(format!("plan-{tag}.jsonl"));
        let status = std::process::Command::new(env!("CARGO_BIN_EXE_discord-migration"))
            .args([
                "group",
                "--archive",
                "fixtures/evaluation/interleaved.json",
                "--config",
                "fixtures/grouping/scaledown.toml",
                "--records",
            ])
            .arg(records.path())
            .arg("--output")
            .arg(&output)
            .arg("--report")
            .arg(out.path().join(format!("report-{tag}.json")))
            .args(extra)
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "{}",
            String::from_utf8_lossy(&status.stderr)
        );
        let first = std::fs::read_to_string(&output).unwrap();
        serde_json::from_str(first.lines().next().unwrap()).unwrap()
    };
    let exhausted = |header: &Value| {
        header["value"]["unresolved"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i.as_str().unwrap().contains("budget exhausted"))
    };
    // Three recorded decisions fit the default budget of one call per archived message.
    assert!(!exhausted(&run(&[])));
    assert!(exhausted(&run(&["--max-calls", "1"])));
}

#[test]
fn shipped_configs_parse_and_partial_configs_stay_provider_neutral() {
    for entry in std::fs::read_dir("fixtures/grouping").unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        toml::from_str::<Config>(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    }
    let own: Config =
        toml::from_str(&std::fs::read_to_string("fixtures/grouping/self-hosted.toml").unwrap())
            .unwrap();
    assert_eq!(own.protocol, Protocol::Chat);
    assert_eq!(own.endpoint_env.as_deref(), Some("LLM_ENDPOINT"));
    assert!(own.unpriced && own.requests_per_second.is_some());
    // Field defaults name no provider, so a partial config never reaches another endpoint.
    let partial: Config =
        toml::from_str("model = \"openai/gpt-4.1-mini\"\nprotocol = \"chat\"").unwrap();
    assert!(partial.endpoint_env.is_none() && partial.api_key_env.is_none());
    // There is no default provider: grouping names its config explicitly.
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_discord-migration"))
        .args(["group", "--archive", "fixtures/evaluation/interleaved.json"])
        .args([
            "--records",
            "unused",
            "--output",
            "unused",
            "--report",
            "unused",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--config"));
}
#[test]
fn decisions_title_new_conversations_and_refine_them_as_they_continue() {
    let a = archive();
    let p = planner::Config::default();
    let c = Config {
        community: Some("An ops team chat about backups and releases.".into()),
        ..Default::default()
    };
    // 100 opens the channel without a model call; 101 starts a titled conversation;
    // 102 continues 100's and names it; 103 continues 101's without a better title.
    let choices = [
        "new=Release date for the next version",
        "c1=Backup job failures and timeout",
        "c1=",
    ];
    let mut scripted = script(&choices);
    let (plan, _) = grouping::group(&a, &p, &c, &mut scripted).unwrap();
    let titles: Vec<(&str, &str)> = plan
        .topics
        .iter()
        .map(|t| (t.title.as_str(), t.title_origin.as_str()))
        .collect();
    assert_eq!(
        titles,
        [
            ("Backup job failures and timeout", "model"),
            ("Release date for the next version", "model")
        ]
    );
    let state = |i: usize| -> Value {
        serde_json::from_str(scripted.requests[i]["state"]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(state(0)["community"], c.community.clone().unwrap());
    // Untitled candidates show null; later requests carry the model's titles.
    assert_eq!(state(0)["candidates"][0]["title"], Value::Null);
    let last = state(2);
    let last: Vec<&Value> = last["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| &c["title"])
        .collect();
    assert_eq!(
        last,
        [
            &json!("Backup job failures and timeout"),
            &json!("Release date for the next version")
        ]
    );
    disk_parity(&a, &p, &c, &choices);

    // A title never comes from an uncertain or rejected decision.
    let mut scripted = script(&[
        "uncertain=Should not apply here",
        "invented=Nor should this one",
        "uncertain=Nor this one either",
    ]);
    let (plan, _) = grouping::group(&a, &p, &Config::default(), &mut scripted).unwrap();
    assert!(plan
        .topics
        .iter()
        .all(|t| t.title_origin == "deterministic"));
}

fn merged(
    first: &[&str],
    merges: &[&str],
) -> (Value, Vec<Value>, discord_migration::disk_merge::Summary) {
    use discord_migration::{disk_archive::DiskArchive, disk_grouping, disk_merge};
    let config = Config {
        protocol: Protocol::Chat,
        merge: Some(Default::default()),
        ..Default::default()
    };
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("archive.json");
    std::fs::write(&path, serde_json::to_vec(&archive()).unwrap()).unwrap();
    let (mut plan, run) = disk_grouping::group(
        DiskArchive::open(&path).unwrap(),
        &planner::Config::default(),
        &config,
        &mut script(first),
    )
    .unwrap();
    let mut decider = script(merges);
    let summary = disk_merge::merge(
        &mut plan,
        &config,
        config.merge.as_ref().unwrap(),
        &mut decider,
    )
    .unwrap();
    let mut bytes = Vec::new();
    run.write(&plan, &mut bytes).unwrap();
    let mut jsonl = Vec::new();
    plan.write_jsonl(&mut jsonl).unwrap();
    let topics: Vec<Value> = String::from_utf8(jsonl)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["type"] == "topic")
        .map(|line| line["value"].clone())
        .collect();
    let mut report: Value = serde_json::from_slice(&bytes).unwrap();
    report["topics"] = json!(topics);
    (report, decider.requests, summary)
}

#[test]
fn merge_pass_rejoins_a_split_conversation_and_places_its_uncertain_message() {
    // 100 and 102 are one conversation, 101 and 103 another. The first pass leaves 102
    // uncertain in a topic of its own.
    let (report, requests, summary) = merged(
        &["new", "uncertain", "c1"],
        &["separate", "c1=Release checklist and tagging schedule"],
    );
    let a = &report["assignments"];
    assert_eq!(a["100"], a["102"]);
    assert_eq!(a["101"], a["103"]);
    assert_ne!(a["100"], a["101"]);
    assert_eq!(
        (summary.decisions, summary.merged, summary.confirmed),
        (2, 1, 1)
    );
    // The first topic has nothing earlier to join, so it is never asked about. 101's topic
    // is offered the first; 102's is offered both, latest activity first.
    let state = |r: &Value| -> Value {
        serde_json::from_str(r["messages"][1]["content"].as_str().unwrap()).unwrap()
    };
    assert_eq!(
        state(&requests[0])["candidates"].as_array().unwrap().len(),
        1
    );
    let second = state(&requests[1]);
    assert_eq!(second["version"], "merge-v1");
    assert_eq!(second["choices"], json!(["separate", "c0", "c1"]));
    assert_eq!(second["current"]["messages"][0]["id"], "102");
    assert_eq!(second["candidates"][1]["messages"][0]["id"], "100");
    let topics = report["topics"].as_array().unwrap();
    assert_eq!(topics.len(), 2);
    let joined = topics.iter().find(|t| t["id"] == a["100"]).unwrap();
    assert_eq!(joined["title"], "Release checklist and tagging schedule");
    assert_eq!(joined["title_origin"], "model");
}

#[test]
fn merge_pass_keeps_topics_separate_on_separate_or_failed_decisions() {
    let (report, _, summary) = merged(&["new", "new", "c1"], &["separate", "failure"]);
    let a = &report["assignments"];
    assert_ne!(a["100"], a["102"]);
    assert_eq!(a["101"], a["103"]);
    assert_eq!(
        (summary.decisions, summary.merged, summary.failed),
        (2, 0, 1)
    );
    assert_eq!(report["topics"].as_array().unwrap().len(), 3);
}
