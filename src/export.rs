use crate::{
    archive::*,
    discord::{Discord, HttpStatus},
    store::Store,
    validate_id,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Scope {
    pub guild_id: String,
    pub channel_ids: Vec<String>,
}
fn string(v: &Value, key: &str) -> Result<String> {
    Ok(v[key]
        .as_str()
        .with_context(|| format!("missing string {key}"))?
        .to_owned())
}
fn date(v: &Value, key: &str) -> Result<DateTime<Utc>> {
    Ok(DateTime::parse_from_rfc3339(&string(v, key)?)?.with_timezone(&Utc))
}
fn array<'a>(v: &'a Value, key: &str) -> Result<&'a Vec<Value>> {
    v[key]
        .as_array()
        .with_context(|| format!("missing array {key}"))
}

pub fn run(
    api: &Discord,
    scope: &Scope,
    root: &Path,
    downloader: Option<&crate::media::Downloader>,
) -> Result<crate::snapshot::Summary> {
    validate_id(&scope.guild_id)?;
    ensure!(!scope.channel_ids.is_empty(), "empty export scope");
    for id in &scope.channel_ids {
        validate_id(id)?;
    }
    ensure!(
        scope
            .channel_ids
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == scope.channel_ids.len(),
        "duplicate scope channels"
    );
    api.doctor()?;
    let store = Store::open(root)?;
    if let Some(saved) = store.get::<Scope>("meta", "scope")? {
        ensure!(
            saved == *scope,
            "scope changed; use a fresh archive directory"
        );
    } else {
        let now = Utc::now();
        store.transaction(|| {
            store.put("meta", "scope", scope)?;
            store.put(
                "meta",
                "manifest",
                &Manifest {
                    schema_version: 1,
                    archive_id: format!(
                        "{}-{}",
                        scope.guild_id,
                        now.timestamp_nanos_opt().context("time out of range")?
                    ),
                    guild_id: scope.guild_id.clone(),
                    exporter_version: env!("CARGO_PKG_VERSION").into(),
                    started_at: now,
                    completed_at: None,
                    cutoff: now,
                    scope: BTreeMap::new(),
                    access_observations: vec![],
                },
            )
        })?;
    }
    crate::disk_archive::index_manifest(&store)?;
    let mut manifest: Manifest = store.get("meta", "manifest")?.context("manifest missing")?;
    if store.get::<bool>("meta", "publishing")?.unwrap_or(false) {
        crate::snapshot::publish(&store)?;
    }
    if manifest.completed_at.is_some() && root.join("archive.json").exists() {
        if let Some(expected) = store.get::<String>("meta", "published_hash")? {
            ensure!(
                crate::file_digest(&root.join("archive.json"))?.0 == expected,
                "published archive changed"
            );
            crate::snapshot::validate(&store, true)?;
            return crate::snapshot::summary(&store);
        }
        // Upgrade old checkpoints through the same streaming publication path.
        return crate::snapshot::publish(&store);
    }
    let bot = api.get("users/@me", &[])?;
    let bot_id = string(&bot, "id")?;
    let roles = api.get(&format!("guilds/{}/roles", scope.guild_id), &[])?;
    let member = api.get(&format!("guilds/{}/members/{bot_id}", scope.guild_id), &[])?;
    for id in &scope.channel_ids {
        let route = format!("channels/{id}");
        let channel = match api.get(&route, &[]) {
            Ok(c) => c,
            Err(e) if inaccessible(&e) => {
                store.put(
                    "scope",
                    id,
                    &Coverage {
                        state: CoverageState::Inaccessible,
                        reason: Some(e.to_string()),
                    },
                )?;
                continue;
            }
            Err(e) => return Err(e),
        };
        ensure!(
            string(&channel, "guild_id")? == scope.guild_id,
            "channel belongs to another guild"
        );
        let permissions = permissions(&scope.guild_id, &bot_id, &roles, &member, &channel)?;
        if permissions & ((1 << 10) | (1 << 16)) != ((1 << 10) | (1 << 16)) {
            store.put(
                "scope",
                id,
                &Coverage {
                    state: CoverageState::Inaccessible,
                    reason: Some("View Channel and Read Message History required".into()),
                },
            )?;
            continue;
        }
        let normalized = normalize_channel(&channel)?;
        ensure!(
            normalized.kind != ChannelKind::Thread,
            "select parent channels, not individual threads"
        );
        store.put("channel", id, &normalized)?;
        if store
            .get::<Coverage>("scope", id)?
            .is_none_or(|c| c.state == CoverageState::Inaccessible)
        {
            store.put(
                "scope",
                id,
                &Coverage {
                    state: CoverageState::Partial,
                    reason: Some("export pending".into()),
                },
            )?;
        }
    }
    store.put("meta", "manifest", &manifest)?;
    let active = api.get(&format!("guilds/{}/threads/active", scope.guild_id), &[])?;
    save_threads(&store, array(&active, "threads")?, scope)?;
    for id in &scope.channel_ids {
        let Some(channel) = store.get::<Channel>("channel", id)? else {
            continue;
        };
        let mut endpoints = vec![format!("channels/{id}/threads/archived/public")];
        if channel.kind == ChannelKind::Text {
            endpoints.push(format!("channels/{id}/threads/archived/private"));
            endpoints.push(format!("channels/{id}/users/@me/threads/archived/private"));
        }
        for endpoint in endpoints {
            loop {
                let (cursor, done) = store.job(&endpoint)?;
                if done {
                    break;
                }
                let mut query = vec![("limit", "100".into())];
                if let Some(c) = &cursor {
                    query.push(("before", c.clone()));
                }
                let response = match api.get(&endpoint, &query) {
                    Ok(v) => v,
                    Err(e) if inaccessible(&e) => {
                        store.put("observation", &endpoint, &format!("{endpoint}: {e}; undiscoverable threads excluded from completeness claim"))?;
                        store.failure(&endpoint, &e.to_string())?;
                        break;
                    }
                    Err(e) => {
                        store.failure(&endpoint, &e.to_string())?;
                        return Err(e);
                    }
                };
                let prefix = format!("{endpoint}:");
                store.db.execute("DELETE FROM records WHERE kind='observation' AND substr(json_extract(json,'$'),1,?1)=?2", rusqlite::params![prefix.len(),prefix])?;
                let threads = array(&response, "threads")?;
                let more = response["has_more"].as_bool().context("missing has_more")?;
                let next = if more {
                    let last = threads.last().context("empty thread page with has_more")?;
                    Some(if endpoint.contains("/@me/") {
                        string(last, "id")?
                    } else {
                        string(&last["thread_metadata"], "archive_timestamp")?
                    })
                } else {
                    None
                };
                ensure!(
                    !more || next != cursor,
                    "thread pagination made no progress"
                );
                let page = store.page(&response)?;
                store.transaction(|| {
                    save_threads(&store, threads, scope)?;
                    store.put("page", &page.sha256, &page)?;
                    store.progress(&endpoint, next.as_deref(), !more)?;
                    store.put("meta", "manifest", &manifest)
                })?;
            }
        }
    }
    store.put("meta", "manifest", &manifest)?;
    store.for_each::<Channel>("channel", |id, channel| {
        if store
            .get::<Coverage>("scope", &id)?
            .is_some_and(|c| c.state == CoverageState::Inaccessible)
        {
            return Ok(());
        }
        if let Some(parent) = &channel.parent_id {
            if store
                .get::<Coverage>("scope", parent)?
                .is_some_and(|c| c.state == CoverageState::Inaccessible)
            {
                store.put(
                    "scope",
                    &id,
                    &Coverage {
                        state: CoverageState::Inaccessible,
                        reason: Some("parent channel inaccessible during resume".into()),
                    },
                )?;
                return Ok(());
            }
        }
        if channel.kind == ChannelKind::Forum {
            store.put(
                "scope",
                &id,
                &Coverage {
                    state: CoverageState::Complete,
                    reason: None,
                },
            )?;
            return Ok(());
        }
        let endpoint = format!("channels/{id}/messages");
        loop {
            let (cursor, done) = store.job(&endpoint)?;
            if done {
                store.put(
                    "scope",
                    &id,
                    &Coverage {
                        state: CoverageState::Complete,
                        reason: None,
                    },
                )?;
                break;
            }
            let mut query = vec![("limit", "100".into())];
            if let Some(c) = &cursor {
                query.push(("before", c.clone()));
            }
            let response = match api.get(&endpoint, &query) {
                Ok(v) => v,
                Err(e) if inaccessible(&e) => {
                    store.put(
                        "scope",
                        &id,
                        &Coverage {
                            state: CoverageState::Inaccessible,
                            reason: Some(e.to_string()),
                        },
                    )?;
                    store.failure(&endpoint, &e.to_string())?;
                    break;
                }
                Err(e) => {
                    store.failure(&endpoint, &e.to_string())?;
                    return Err(e);
                }
            };
            let messages = response
                .as_array()
                .context("messages response is not an array")?;
            let next = messages
                .iter()
                .map(|m| string(m, "id")?.parse::<u64>().map_err(Into::into))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .min()
                .map(|i| i.to_string());
            if let (Some(old), Some(new)) = (&cursor, &next) {
                ensure!(
                    new.parse::<u64>()? < old.parse::<u64>()?,
                    "message pagination made no progress"
                );
            }
            let page = store.page(&response)?;
            store.transaction(|| {
                store.put("page", &page.sha256, &page)?;
                for msg in messages {
                    ensure!(
                        string(msg, "channel_id")? == id,
                        "message returned from wrong channel"
                    );
                    if date(msg, "timestamp")? <= manifest.cutoff {
                        save_message(&store, msg, &page.sha256)?;
                    }
                }
                store.progress(&endpoint, next.as_deref(), messages.is_empty())?;
                store.put(
                    "checkpoint",
                    &endpoint,
                    &Checkpoint {
                        endpoint: endpoint.clone(),
                        cursor: next.clone(),
                        page_hash: page.sha256.clone(),
                        retries: 0,
                        last_error: None,
                    },
                )?;
                Ok(())
            })?;
            eprintln!(
                "checkpoint channel={id} observed_messages={} complete={}",
                messages.len(),
                messages.is_empty()
            );
            if let Some(downloader) = downloader {
                downloader.drain(&store, api)?;
            }
            if messages.is_empty() {
                store.put(
                    "scope",
                    &id,
                    &Coverage {
                        state: CoverageState::Complete,
                        reason: None,
                    },
                )?;
                break;
            }
        }
        store.put("meta", "manifest", &manifest)?;
        Ok(())
    })?;
    store.transaction(|| {
        store.db.execute_batch("CREATE TEMP TABLE sorted_observations(value TEXT PRIMARY KEY); INSERT OR IGNORE INTO sorted_observations SELECT json_extract(json,'$') FROM records WHERE kind='observation'; DELETE FROM records WHERE kind='observation'; INSERT INTO records SELECT 'observation',printf('%020d',row_number() OVER (ORDER BY value)-1),json_quote(value) FROM sorted_observations; DROP TABLE sorted_observations;")?;
        Ok(())
    })?;
    let incomplete: bool = store.db.query_row("SELECT EXISTS(SELECT 1 FROM records WHERE kind='scope' AND json_extract(json,'$.state')!='complete')", [], |row| row.get(0))?;
    if !incomplete && store.count("observation")? == 0 {
        manifest.completed_at.get_or_insert_with(Utc::now);
    }
    store.put("meta", "manifest", &manifest)?;
    crate::snapshot::publish(&store)
}
fn inaccessible(e: &anyhow::Error) -> bool {
    e.downcast_ref::<HttpStatus>()
        .is_some_and(|s| s.0 == 403 || s.0 == 404)
}
fn normalize_channel(v: &Value) -> Result<Channel> {
    let id = string(v, "id")?;
    let kind = match v["type"].as_u64() {
        Some(0) => ChannelKind::Text,
        Some(5) => ChannelKind::Announcement,
        Some(15) => ChannelKind::Forum,
        Some(10..=12) => ChannelKind::Thread,
        _ => anyhow::bail!("unsupported channel type"),
    };
    Ok(Channel {
        id: id.clone(),
        name: string(v, "name")?,
        kind,
        parent_id: v["parent_id"].as_str().map(str::to_owned),
        archived: v["thread_metadata"]["archived"].as_bool().unwrap_or(false),
        locked: v["thread_metadata"]["locked"].as_bool().unwrap_or(false),
        tags: v["applied_tags"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        audience: format!("source-channel:{id}"),
        permission_evidence: v["permission_overwrites"].clone(),
    })
}
fn save_threads(store: &Store, threads: &[Value], scope: &Scope) -> Result<()> {
    for thread in threads {
        if thread["parent_id"]
            .as_str()
            .is_some_and(|p| scope.channel_ids.iter().any(|c| c == p))
        {
            let mut c = normalize_channel(thread)?;
            let Some(parent) = store.get::<Channel>(
                "channel",
                c.parent_id.as_ref().context("thread parent missing")?,
            )?
            else {
                continue;
            };
            // Public/announcement threads inherit visibility; private threads require membership.
            if matches!(thread["type"].as_u64(), Some(10 | 11)) {
                c.audience = parent.audience;
            }
            if store
                .get::<Coverage>("scope", &c.id)?
                .is_none_or(|coverage| coverage.state == CoverageState::Inaccessible)
            {
                store.put(
                    "scope",
                    &c.id,
                    &Coverage {
                        state: CoverageState::Partial,
                        reason: Some("thread export pending".into()),
                    },
                )?;
            }
            store.put("channel", &c.id, &c)?;
        }
    }
    Ok(())
}
fn save_message(store: &Store, v: &Value, page: &str) -> Result<()> {
    let author = &v["author"];
    let author_id = string(author, "id")?;
    store.put(
        "author",
        &author_id,
        &Author {
            id: author_id.clone(),
            name: string(author, "username")?,
            kind: if v["webhook_id"].is_string() {
                AuthorKind::Webhook
            } else if author["bot"].as_bool() == Some(true) {
                AuthorKind::Bot
            } else {
                AuthorKind::User
            },
            avatar: author["avatar"].as_str().map(str::to_owned),
        },
    )?;
    let mut attachments = vec![];
    for a in array(v, "attachments")? {
        let id = string(a, "id")?;
        attachments.push(id.clone());
        let existing = store.get::<Attachment>("attachment", &id)?;
        store.put(
            "attachment",
            &id,
            &Attachment {
                id: id.clone(),
                filename: string(a, "filename")?,
                mime_type: a["content_type"].as_str().map(str::to_owned),
                declared_bytes: a["size"].as_u64().context("missing attachment size")?,
                source_url: string(a, "url")?,
                status: existing
                    .map(|a| a.status)
                    .unwrap_or(AttachmentState::Pending),
            },
        )?;
    }
    let id = string(v, "id")?;
    store.put(
        "message",
        &id,
        &Message {
            id: id.clone(),
            channel_id: string(v, "channel_id")?,
            author_id,
            source_type: v["type"]
                .as_u64()
                .context("missing message type")?
                .try_into()?,
            content: Content::Available(string(v, "content")?),
            created_at: date(v, "timestamp")?,
            edited_at: if v["edited_timestamp"].is_null() {
                None
            } else {
                Some(date(v, "edited_timestamp")?)
            },
            reply_to: v["message_reference"]["message_id"]
                .as_str()
                .map(str::to_owned),
            flags: v["flags"].as_u64().unwrap_or(0),
            attachment_ids: attachments,
            embeds: array(v, "embeds")?.clone(),
            observed_at: Utc::now(),
            raw_page: page.into(),
        },
    )
}
fn bits(v: &Value, key: &str) -> Result<u64> {
    Ok(string(v, key)?.parse()?)
}
pub fn permissions(
    guild: &str,
    bot: &str,
    roles: &Value,
    member: &Value,
    channel: &Value,
) -> Result<u64> {
    let member_roles = array(member, "roles")?;
    let roles = roles.as_array().context("roles must be an array")?;
    let mut permissions = 0;
    for r in roles {
        let id = string(r, "id")?;
        if id == guild || member_roles.iter().any(|r| r.as_str() == Some(&id)) {
            permissions |= bits(r, "permissions")?;
        }
    }
    if permissions & 8 != 0 {
        return Ok(u64::MAX);
    }
    let overwrites = channel["permission_overwrites"]
        .as_array()
        .context("missing channel permission overwrites")?;
    for o in overwrites {
        if o["id"].as_str() == Some(guild) {
            permissions = (permissions & !bits(o, "deny")?) | bits(o, "allow")?;
        }
    }
    let (mut deny, mut allow) = (0, 0);
    for o in overwrites {
        if o["type"] == 0 && member_roles.iter().any(|r| r == &o["id"]) {
            deny |= bits(o, "deny")?;
            allow |= bits(o, "allow")?;
        }
    }
    permissions = (permissions & !deny) | allow;
    for o in overwrites {
        if o["type"] == 1 && o["id"].as_str() == Some(bot) {
            permissions = (permissions & !bits(o, "deny")?) | bits(o, "allow")?;
        }
    }
    Ok(permissions)
}
