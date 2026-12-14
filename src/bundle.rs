use crate::{
    archive::{Archive, AttachmentState},
    plan::Plan,
};
use anyhow::{ensure, Context, Result};
use std::{io::Write, path::Path};

pub fn build(archive: &Archive, plan: &Plan, objects: &Path, destination: &Path) -> Result<()> {
    plan.validate(archive)?;
    let approval = plan
        .approval
        .as_ref()
        .context("bundle requires an approved plan")?;
    archive.verify_objects(objects)?;
    ensure!(!destination.exists(), "bundle destination already exists");
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let temp = tempfile::Builder::new()
        .prefix(".bundle-")
        .tempdir_in(parent)?;
    let mut payload = plan.clone();
    payload.approval = None;
    write_json(&temp.path().join("archive.json"), archive)?;
    write_json(&temp.path().join("plan.json"), &payload)?;
    write_json(&temp.path().join("approval.json"), approval)?;
    for item in archive.attachments.values() {
        if let AttachmentState::Downloaded { path, .. } = &item.status {
            copy(objects, temp.path(), path)?;
        }
    }
    for page in archive.raw_pages.values() {
        copy(objects, temp.path(), &page.path)?;
    }
    // The private temporary directory becomes the immutable portable bundle.
    std::fs::rename(temp.path(), destination)?;
    Ok(())
}
fn write_json(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    file.get_ref().sync_all()?;
    Ok(())
}
fn copy(root: &Path, target: &Path, path: &str) -> Result<()> {
    let source = crate::object_path(root, path)?;
    let dest = target.join(path);
    std::fs::create_dir_all(dest.parent().context("object parent missing")?)?;
    std::fs::copy(source, &dest)?;
    std::fs::File::open(dest)?.sync_all()?;
    Ok(())
}

pub fn validate(root: &Path) -> Result<(Archive, Plan)> {
    let archive = Archive::load(&crate::object_path(root, "archive.json")?)?;
    let mut plan: Plan = serde_json::from_reader(std::io::BufReader::new(std::fs::File::open(
        crate::object_path(root, "plan.json")?,
    )?))?;
    ensure!(
        plan.approval.is_none(),
        "bundle plan must use detached approval"
    );
    plan.approval = Some(serde_json::from_reader(std::io::BufReader::new(
        std::fs::File::open(crate::object_path(root, "approval.json")?)?,
    ))?);
    ensure!(
        crate::file_digest(&crate::object_path(root, "plan.json")?)?.0
            == plan.approval.as_ref().unwrap().plan_hash,
        "bundle plan byte hash mismatch"
    );
    ensure!(
        crate::file_digest(&crate::object_path(root, "archive.json")?)?.0 == plan.archive_hash,
        "bundle archive byte hash mismatch"
    );
    plan.validate(&archive)?;
    archive.verify_objects(root)?;
    Ok((archive, plan))
}
