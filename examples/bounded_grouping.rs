//! Exercise the production grouping engine with a long conversation and offline decisions.
use anyhow::{ensure, Result};
use discord_migration::{
    archive::Message,
    decision::{Decider, Decision},
    disk_archive::DiskArchive,
    disk_grouping, grouping, planner,
};
use serde_json::Value;
use std::path::Path;
struct Continue;
impl Decider for Continue {
    fn decide(&mut self, _: &str, request: &Value) -> Result<Decision> {
        ensure!(
            serde_json::to_vec(request)?.len() <= 48000,
            "context exceeds production budget"
        );
        Ok(Decision {
            choice: "c0".into(),
            confidence: 1.0,
            title: None,
        })
    }
}
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    ensure!(args.len() == 2, "expected archive and output directory");
    let archive = DiskArchive::open(Path::new(&args[0]))?;
    let channel: String = archive.store.db.query_row(
        "SELECT id FROM records WHERE kind='channel' ORDER BY id LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    archive.store.transaction(|| {
        archive
            .store
            .for_each::<Message>("message", |id, mut message| {
                message.channel_id = channel.clone();
                message.reply_to = None;
                archive.store.put("message", &id, &message)
            })
    })?;
    let (plan, run) = disk_grouping::group(
        archive,
        &planner::Config::default(),
        &grouping::Config::default(),
        &mut Continue,
    )?;
    ensure!(plan.topic_count()? == 1, "conversation fragmented");
    let output = Path::new(&args[1]);
    plan.write_new(&output.join("plan.jsonl"))?;
    run.write_new(&plan, &output.join("report.json"))?;
    Ok(())
}
