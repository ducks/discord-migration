//! Portable bundle operations over bounded archive and plan indexes.
use crate::{
    archive::{Attachment, AttachmentState, RawPage},
    disk_archive::DiskArchive,
    disk_plan::DiskPlan,
    plan::Approval,
};
use anyhow::{ensure, Context, Result};
use std::{
    io::{Read, Write},
    path::Path,
};

pub fn validate(root: &Path) -> Result<DiskPlan> {
    let archive = DiskArchive::open(&crate::object_path(root, "archive.json")?)?;
    let mut plan = DiskPlan::read_json(archive, &crate::object_path(root, "plan.json")?)?;
    ensure!(
        plan.header.approval.is_none(),
        "bundle plan must use detached approval"
    );
    let mut bytes = Vec::new();
    std::fs::File::open(crate::object_path(root, "approval.json")?)?
        .take((crate::disk_archive::MAX_RECORD_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= crate::disk_archive::MAX_RECORD_BYTES,
        "approval exceeds record limit"
    );
    let approval: Approval = serde_json::from_slice(&bytes)?;
    ensure!(
        plan.source_hash.as_deref() == Some(&approval.plan_hash),
        "bundle plan byte hash mismatch"
    );
    ensure!(
        plan.archive.source_hash == plan.header.archive_hash,
        "bundle archive byte hash mismatch"
    );
    plan.header.approval = Some(approval);
    plan.validate()?;
    plan.archive.validate(Some(root))?;
    Ok(plan)
}
fn write(
    path: &Path,
    action: impl FnOnce(&mut std::io::BufWriter<std::fs::File>) -> Result<()>,
) -> Result<()> {
    let mut writer = std::io::BufWriter::new(std::fs::File::create(path)?);
    action(&mut writer)?;
    writer.flush()?;
    writer.get_ref().sync_all()?;
    Ok(())
}
fn copy(source: &Path, root: &Path, path: &str) -> Result<()> {
    ensure!(
        !["archive.json", "plan.json", "approval.json"].contains(&path),
        "object conflicts with bundle metadata"
    );
    let input = crate::object_path(source, path)?;
    let target = root.join(path);
    std::fs::create_dir_all(target.parent().context("missing object parent")?)?;
    if target.exists() {
        return Ok(());
    }
    std::fs::copy(input, &target)?;
    std::fs::File::open(target)?.sync_all()?;
    Ok(())
}
pub fn build(plan: &mut DiskPlan, objects: &Path, destination: &Path) -> Result<()> {
    plan.validate()?;
    let approval = plan
        .header
        .approval
        .clone()
        .context("bundle requires an approved plan")?;
    plan.archive.validate(Some(objects))?;
    ensure!(!destination.exists(), "bundle destination already exists");
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let temp = tempfile::Builder::new()
        .prefix(".bundle-")
        .tempdir_in(parent)?;
    plan.header.approval = None;
    let result = (|| {
        write(&temp.path().join("archive.json"), |writer| {
            plan.archive.write(writer)
        })?;
        write(&temp.path().join("plan.json"), |writer| {
            plan.write_json(writer)
        })?;
        write(&temp.path().join("approval.json"), |writer| {
            serde_json::to_writer(writer, &approval)?;
            Ok(())
        })?;
        plan.store()
            .for_each::<Attachment>("attachment", |_, attachment| {
                if let AttachmentState::Downloaded { path, .. } = attachment.status {
                    copy(objects, temp.path(), &path)?;
                }
                Ok(())
            })?;
        plan.store()
            .for_each::<RawPage>("page", |_, page| copy(objects, temp.path(), &page.path))?;
        // Verify the copied objects, not merely the source paths checked before copying.
        plan.archive.validate(Some(temp.path()))?;
        ensure!(
            crate::file_digest(&temp.path().join("plan.json"))?.0 == approval.plan_hash,
            "bundle plan byte hash mismatch"
        );
        ensure!(
            crate::file_digest(&temp.path().join("archive.json"))?.0 == plan.header.archive_hash,
            "bundle archive byte hash mismatch"
        );
        std::fs::rename(temp.path(), destination)?;
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    plan.header.approval = Some(approval);
    result
}
