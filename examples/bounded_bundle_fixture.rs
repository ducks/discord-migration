//! Prepare synthetic approvals for the bounded bundle benchmark, outside measurement.
use anyhow::{Context, Result};
use discord_migration::{
    archive::{Author, Channel},
    disk_archive::DiskArchive,
    disk_plan::DiskPlan,
    plan::{Approval, Category, Identity},
};
use std::path::Path;
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    let source = args.get(1).context("archive path required")?;
    let output = args.get(2).context("plan output required")?;
    let mut plan = DiskPlan::build(DiskArchive::open(Path::new(source))?, &Default::default())?;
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
        plan.refresh_issues()?;
        Ok(())
    })?;
    plan.header.approval = Some(Approval {
        plan_hash: plan.digest()?,
        target_id: "http://synthetic.invalid".into(),
        reviewer: "synthetic scaling fixture".into(),
    });
    plan.validate()?;
    plan.write_new(Path::new(output))?;
    Ok(())
}
