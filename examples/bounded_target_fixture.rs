//! Generate a text-only target qualification bundle outside the measured process.
use anyhow::{Context, Result};
use discord_migration::{
    archive::{Author, Channel, Message},
    disk_archive::DiskArchive,
    disk_plan::DiskPlan,
    plan::{Approval, Category, Destination, Identity},
    planner::Config,
};
use std::path::Path;
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    let source = args.get(1).context("archive path required")?;
    let output = args.get(2).context("bundle output required")?;
    let destination = match args.get(3).map(String::as_str) {
        Some("chat") => Destination::Chat,
        Some("topics") | None => Destination::Topics,
        _ => anyhow::bail!("unknown destination"),
    };
    let archive = DiskArchive::open(Path::new(source))?;
    archive.store.transaction(|| {
        archive
            .store
            .db
            .execute("DELETE FROM records WHERE kind='attachment'", [])?;
        archive
            .store
            .for_each::<Message>("message", |id, mut message| {
                message.attachment_ids.clear();
                archive.store.put("message", &id, &message)
            })
    })?;
    let mut plan = DiskPlan::build(
        archive,
        &Config {
            destination,
            ..Default::default()
        },
    )?;
    plan.store().transaction(|| {
        plan.store().for_each::<Channel>("channel", |id, channel| {
            plan.store().put(
                "plan_category",
                &id,
                &Category {
                    target_key: id.clone(),
                    name: channel.name,
                    audience: channel.audience,
                    public: false,
                    target_group_ids: vec![3],
                },
            )
        })?;
        plan.store().for_each::<Author>("author", |id, _| {
            plan.store().put(
                "plan_identity",
                &id,
                &Identity::Placeholder {
                    username: format!("fixture_{id}"),
                },
            )
        })?;
        plan.refresh_issues()?;
        plan.store().for_each::<String>("plan_issue", |id, _| {
            anyhow::ensure!(
                id.starts_with("source-access:"),
                "unexpected synthetic loss: {id}"
            );
            plan.store()
                .put("plan_ack", &id, &"synthetic scaling fixture")
        })?;
        plan.refresh_issues()
    })?;
    plan.header.approval = Some(Approval {
        plan_hash: plan.digest()?,
        target_id: "http://test.localhost".into(),
        reviewer: "synthetic scaling fixture".into(),
    });
    discord_migration::disk_bundle::build(&mut plan, Path::new("fixtures"), Path::new(output))
}
