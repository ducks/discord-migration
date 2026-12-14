use crate::{archive::Archive, hash, plan::Plan};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn message_value(message: &crate::archive::Message) -> Result<Value> {
    let mut value = serde_json::to_value(message)?;
    let object = value.as_object_mut().unwrap();
    object.remove("observed_at");
    object.remove("raw_page");
    Ok(value)
}
fn changes<T: serde::Serialize>(
    before: &BTreeMap<String, T>,
    after: &BTreeMap<String, T>,
) -> Result<Vec<Value>> {
    let mut result = vec![];
    for (id, old) in before {
        match after.get(id) {
            Some(new) if serde_json::to_value(old)? != serde_json::to_value(new)? => {
                result.push(json!({"id":id,"before":old,"after":new}))
            }
            None => result.push(json!({"id":id,"state":"not_observed","before":old})),
            _ => {}
        }
    }
    for (id, new) in after {
        if !before.contains_key(id) {
            result.push(json!({"id":id,"state":"added","after":new}));
        }
    }
    Ok(result)
}
pub fn compare(before: &Archive, after: &Archive, plan: &Plan) -> Result<Value> {
    plan.validate(before)?;
    after.validate()?;
    ensure!(plan.approval.is_some(), "delta baseline must be approved");
    ensure!(
        before.manifest.guild_id == after.manifest.guild_id,
        "cannot compare different guilds"
    );
    ensure!(
        after.manifest.cutoff >= before.manifest.cutoff,
        "new observation has older cutoff"
    );
    let mut added = vec![];
    let mut absent = vec![];
    let mut edited = vec![];
    let mut conflicts = vec![];
    let mut pins = BTreeMap::new();
    for (id, old) in &before.messages {
        match after.messages.get(id) {
            Some(new) => {
                let old = message_value(old)?;
                let new = message_value(new)?;
                if old != new {
                    edited.push(json!({"id":id,"before":old,"after":new}));
                    conflicts.push(format!("message:{id}: review observed changes; existing target content is not overwritten"));
                }
            }
            None => {
                absent.push(id);
                conflicts.push(format!("absence:{id}: not observed is not deletion; retain prior source until disposition is explicit"));
            }
        }
    }
    for id in after.messages.keys() {
        if !before.messages.contains_key(id) {
            added.push(id);
        }
    }
    for topic in &plan.topics {
        for id in &topic.message_ids {
            if let Some(message) = after.messages.get(id) {
                if message.channel_id == topic.channel_id {
                    pins.insert(id.clone(), topic.id.clone());
                } else {
                    conflicts.push(format!(
                        "channel:{id}: source channel changed; cannot reuse prior assignment"
                    ));
                }
            }
        }
    }
    let channel_changes = changes(&before.channels, &after.channels)?;
    let author_changes = changes(&before.authors, &after.authors)?;
    // Expiring transport URLs and download retry state are not source edits.
    let media_view = |archive: &Archive| -> BTreeMap<String, Value> {
        archive.attachments.iter().map(|(id,a)|{
        let checksum=match &a.status {crate::archive::AttachmentState::Downloaded{sha256,..}=>Some(sha256),_=>None};
        (id.clone(),json!({"filename":a.filename,"mime_type":a.mime_type,"declared_bytes":a.declared_bytes,"sha256":checksum}))
    }).collect()
    };
    let media_changes = changes(&media_view(before), &media_view(after))?;
    for (kind, items) in [
        ("channel", &channel_changes),
        ("author", &author_changes),
        ("media", &media_changes),
    ] {
        for item in items {
            conflicts.push(format!(
                "{kind}:{}: review changed source metadata",
                item["id"].as_str().unwrap()
            ));
        }
    }
    let coverage_changed = serde_json::to_value(&before.manifest.scope)?
        != serde_json::to_value(&after.manifest.scope)?
        || before.manifest.access_observations != after.manifest.access_observations;
    if coverage_changed {
        conflicts.push("scope: review changed coverage and permissions".into());
    }
    let mut page_minimum = 0usize;
    for channel in after.channels.keys() {
        let Some(scope) = after.manifest.scope.get(channel) else {
            continue;
        };
        if !matches!(
            scope.state,
            crate::archive::CoverageState::Complete | crate::archive::CoverageState::Partial
        ) {
            continue;
        }

        let count = after
            .messages
            .values()
            .filter(|m| &m.channel_id == channel)
            .count();
        page_minimum += count.div_ceil(100)
            + usize::from(scope.state == crate::archive::CoverageState::Complete);
    }
    let declared_media_bytes = after.attachments.values().try_fold(0u64, |sum, a| {
        sum.checked_add(a.declared_bytes)
            .ok_or_else(|| anyhow::anyhow!("media size overflow"))
    })?;
    let raw_bytes = after.raw_pages.values().try_fold(0u64, |sum, p| {
        sum.checked_add(p.bytes)
            .ok_or_else(|| anyhow::anyhow!("raw page size overflow"))
    })?;
    Ok(json!({
        "schema_version":1,"before_archive_hash":hash(before)?,"after_archive_hash":hash(after)?,"baseline_plan_hash":plan.digest()?,"target":plan.approval.as_ref().unwrap().target_id,
        "cutoff_before":before.manifest.cutoff,"cutoff_after":after.manifest.cutoff,
        "added":added,"edited":edited,"not_observed":absent,"confirmed_deletions":[],
        "channel_changes":channel_changes,"author_changes":author_changes,"media_changes":media_changes,
        "coverage_changed":coverage_changed,"coverage_after":after.manifest.scope,"access_observations_after":after.manifest.access_observations,
        "rebase":{"pinned_assignments":pins,"prior_topics":plan.topics,"prior_exclusions":plan.exclusions,"prior_message_chunks":plan.message_chunks,"new_unassigned":added,"conflicts":conflicts,"approval":null},
        "estimates":{"metadata_bytes":serde_json::to_vec(after)?.len(),"raw_page_bytes":raw_bytes,"declared_media_bytes":declared_media_bytes,"message_page_request_lower_bound":page_minimum,"assumptions":"Full rescan at API page size 100 plus terminal pages. Discovery, retries, database overhead, review revisions and backups are additional; no bandwidth or completion-time guarantee."},
        "policy":"Report only. Never infer deletion, modify approved grouping, overwrite target edits or apply a delta automatically. Re-import the final reviewed snapshot into restored staging in v1."
    }))
}

fn source_features(archive: &Archive, root: &std::path::Path) -> Result<BTreeMap<String, Value>> {
    archive.verify_objects(root)?;
    let mut features = BTreeMap::new();
    let pages: std::collections::BTreeSet<_> =
        archive.messages.values().map(|m| &m.raw_page).collect();
    for page_id in pages {
        let page = &archive.raw_pages[page_id];
        let value: Value = serde_json::from_reader(std::io::BufReader::new(std::fs::File::open(
            crate::object_path(root, &page.path)?,
        )?))?;
        let messages = value
            .as_array()
            .or_else(|| value.get("messages").and_then(Value::as_array));
        for message in messages.into_iter().flatten() {
            let Some(id) = message.get("id").and_then(Value::as_str) else {
                continue;
            };
            if archive
                .messages
                .get(id)
                .is_none_or(|m| &m.raw_page != page_id)
            {
                continue;
            }
            let mut fields = serde_json::Map::new();
            for key in ["reactions", "poll", "sticker_items", "components"] {
                if let Some(value) = message
                    .get(key)
                    .filter(|v| !v.is_null() && **v != json!([]))
                {
                    fields.insert(key.into(), value.clone());
                }
            }
            ensure!(
                features.insert(id.into(), Value::Object(fields)).is_none(),
                "duplicate raw message: {id}"
            );
        }
    }
    Ok(features)
}

pub fn compare_objects(
    before: &Archive,
    after: &Archive,
    plan: &Plan,
    before_root: &std::path::Path,
    after_root: &std::path::Path,
) -> Result<Value> {
    let mut report = compare(before, after, plan)?;
    let old = source_features(before, before_root)?;
    let new = source_features(after, after_root)?;
    let feature_changes = changes(&old, &new)?;
    let conflicts = report["rebase"]["conflicts"].as_array_mut().unwrap();
    for change in &feature_changes {
        conflicts.push(json!(format!(
            "features:{}: review preserved raw interaction changes",
            change["id"].as_str().unwrap()
        )));
    }
    for (label, archive, features) in [("before", before, &old), ("after", after, &new)] {
        for id in archive
            .messages
            .keys()
            .filter(|id| !features.contains_key(*id))
        {
            conflicts.push(json!(format!(
                "features:{label}:{id}: raw message unavailable for interaction comparison"
            )));
        }
    }
    report["raw_feature_changes"] = json!(feature_changes);
    report["raw_feature_coverage"] = json!({"before":old.len(),"after":new.len()});
    Ok(report)
}
