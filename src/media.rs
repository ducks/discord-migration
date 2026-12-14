use crate::{
    archive::{Attachment, AttachmentState, Message},
    discord::Discord,
    store::Store,
};
use anyhow::{ensure, Context, Result};
use reqwest::{blocking::Client, Url};
use std::{
    io::{Read, Write},
    net::ToSocketAddrs,
    path::Path,
    time::Duration,
};

pub struct Downloader {
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    mock_origin: Option<Url>,
}
impl Downloader {
    pub fn new(max_file_bytes: u64, max_total_bytes: u64, mock_api: Option<&str>) -> Result<Self> {
        let mock_origin = if let Some(url) = mock_api {
            Discord::mock(url)?;
            Some(Url::parse(url)?)
        } else {
            None
        };
        Ok(Self {
            max_file_bytes,
            max_total_bytes,
            mock_origin,
        })
    }
    fn client(&self, url: &Url) -> Result<Client> {
        ensure!(
            url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
            "invalid media URL"
        );
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10));
        if let Some(origin) = &self.mock_origin {
            ensure!(
                url.origin() == origin.origin(),
                "mock media must use the configured loopback origin"
            );
        } else {
            ensure!(
                url.scheme() == "https" && url.port_or_known_default() == Some(443),
                "media requires HTTPS on port 443"
            );
            let host = url.host_str().context("missing media host")?;
            ensure!(
                matches!(host, "cdn.discordapp.com" | "media.discordapp.net"),
                "unapproved media host"
            );
            let addresses: Vec<_> = (host, 443).to_socket_addrs()?.collect();
            ensure!(!addresses.is_empty(), "media host has no addresses");
            for address in &addresses {
                ensure!(
                    public_ip(address.ip()),
                    "media host resolved to a nonpublic address"
                );
            }
            builder = builder.resolve_to_addrs(host, &addresses);
        }
        Ok(builder.build()?)
    }
    fn fetch(&self, attachment: &Attachment, root: &Path) -> Result<AttachmentState> {
        let url = Url::parse(&attachment.source_url).context("invalid attachment URL")?;
        let response = self
            .client(&url)?
            .get(url)
            .send()
            .map_err(|_| anyhow::anyhow!("attachment transport failed"))?;
        ensure!(
            response.status().is_success(),
            "attachment HTTP {}",
            response.status().as_u16()
        );
        if let Some(length) = response.content_length() {
            ensure!(
                length == attachment.declared_bytes,
                "attachment Content-Length differs from declaration"
            );
        }
        if let (Some(expected), Some(actual)) = (
            &attachment.mime_type,
            response.headers().get("content-type"),
        ) {
            let actual = actual.to_str()?.split(';').next().unwrap_or("").trim();
            ensure!(
                expected
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .eq_ignore_ascii_case(actual),
                "attachment MIME type differs from declaration"
            );
        }
        let objects = root.join("objects");
        std::fs::create_dir_all(&objects)?;
        ensure!(
            objects.canonicalize()?.starts_with(root.canonicalize()?),
            "objects directory escapes archive"
        );
        let mut temporary = tempfile::NamedTempFile::new_in(&objects)?;
        let mut body = response.take(self.max_file_bytes.saturating_add(1));
        let bytes = std::io::copy(&mut body, &mut temporary)?;
        ensure!(
            bytes <= self.max_file_bytes && bytes == attachment.declared_bytes,
            "attachment length mismatch"
        );
        temporary.flush()?;
        temporary.as_file().sync_all()?;
        let (hash, actual) = crate::file_digest(temporary.path())?;
        let path = format!("objects/{hash}");
        let target = root.join(&path);
        if target.exists() {
            ensure!(
                crate::file_digest(&crate::object_path(root, &path)?)? == (hash.clone(), actual),
                "existing media object corrupted"
            );
        } else {
            temporary.persist_noclobber(&target)?;
        }
        Ok(AttachmentState::Downloaded {
            path,
            sha256: hash,
            bytes,
        })
    }
    pub fn drain(&self, store: &Store, api: &Discord) -> Result<()> {
        let mut used = 0u64;
        store.for_each::<Attachment>("attachment", |_, a| {
            if let AttachmentState::Downloaded { bytes, .. } = a.status {
                used = used.checked_add(bytes).context("media size overflow")?;
            }
            Ok(())
        })?;
        store.for_each::<Attachment>("attachment", |id, mut attachment| {
            if let AttachmentState::Downloaded {
                path,
                sha256,
                bytes,
            } = &attachment.status
            {
                ensure!(
                    crate::file_digest(&crate::object_path(&store.root, path)?)?
                        == (sha256.clone(), *bytes),
                    "downloaded attachment corrupted: {id}"
                );
                return Ok(());
            }
            if attachment.declared_bytes > self.max_file_bytes
                || attachment.declared_bytes > self.max_total_bytes.saturating_sub(used)
            {
                attachment.status = AttachmentState::Excluded {
                    reason: "configured media byte budget exceeded; explicit review required"
                        .into(),
                };
                store.put("attachment", &id, &attachment)?;
                return Ok(());
            }
            if !matches!(attachment.status, AttachmentState::Pending) {
                return Ok(());
            }
            let first = self.fetch(&attachment, &store.root);
            let result = match first {
                Ok(status) => Ok(status),
                Err(first_error) => {
                    if first_error.downcast_ref::<std::io::Error>().is_some() {
                        return Err(first_error);
                    }
                    // One authorized refresh can recover an expired signed media URL.
                    let refreshed = refresh(store, api, &attachment);
                    match refreshed {
                        Ok(url) => {
                            attachment.source_url = url;
                            self.fetch(&attachment, &store.root)
                        }
                        Err(_) => Err(first_error),
                    }
                }
            };
            match result {
                Ok(status) => {
                    used += attachment.declared_bytes;
                    attachment.status = status;
                }
                Err(error) => {
                    if error.downcast_ref::<std::io::Error>().is_some() {
                        return Err(error);
                    }
                    attachment.status = AttachmentState::Missing {
                        reason: format!("{error:#}"),
                    }
                }
            }
            store.put("attachment", &id, &attachment)?;
            Ok(())
        })?;
        Ok(())
    }
}
fn refresh(store: &Store, api: &Discord, attachment: &Attachment) -> Result<String> {
    let json: String = store.db.query_row("SELECT r.json FROM records r, json_each(r.json, '$.attachment_ids') a WHERE r.kind='message' AND a.value=? LIMIT 1", [&attachment.id], |row| row.get(0)).context("attachment has no source message")?;
    let source: Message = serde_json::from_str(&json)?;
    let response = api.get(
        &format!("channels/{}/messages/{}", source.channel_id, source.id),
        &[],
    )?;
    ensure!(
        response["id"].as_str() == Some(&source.id)
            && response["channel_id"].as_str() == Some(&source.channel_id),
        "refresh returned wrong message"
    );
    let fresh = response["attachments"]
        .as_array()
        .context("missing refresh attachments")?
        .iter()
        .find(|a| a["id"].as_str() == Some(&attachment.id))
        .context("attachment removed from source")?;
    ensure!(
        fresh["size"].as_u64() == Some(attachment.declared_bytes),
        "source attachment changed; create a new observation"
    );
    Ok(fresh["url"]
        .as_str()
        .context("missing refreshed URL")?
        .into())
}
pub fn public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v) => {
            !v.is_private()
                && !v.is_loopback()
                && !v.is_link_local()
                && !v.is_unspecified()
                && !v.is_broadcast()
                && !v.is_multicast()
                && !v.is_documentation()
                && v.octets()[0] != 0
                && v.octets()[0] < 240
                && !(v.octets()[0] == 198 && (18..=19).contains(&v.octets()[1]))
                && !(v.octets()[0] == 192 && v.octets()[1] == 0 && v.octets()[2] == 0)
                && !(v.octets()[0] == 192 && v.octets()[1] == 88 && v.octets()[2] == 99)
                && !(v.octets()[0] == 100 && (64..=127).contains(&v.octets()[1]))
        }
        std::net::IpAddr::V6(v) => v
            .to_ipv4_mapped()
            .map(|v| public_ip(v.into()))
            .unwrap_or_else(|| {
                let s = v.segments();
                s[0] & 0xe000 == 0x2000
                    && s[0] != 0x2002
                    && !(s[0] == 0x2001 && (s[1] < 0x0200 || s[1] == 0x0db8))
            }),
    }
}
pub fn download(
    api: &Discord,
    root: &Path,
    downloader: &Downloader,
) -> Result<crate::snapshot::Summary> {
    let store = Store::open(root)?;
    if store.get::<bool>("meta", "publishing")?.unwrap_or(false) {
        crate::snapshot::publish(&store)?;
    }
    crate::snapshot::validate(&store, true)?;
    if let Some(expected) = store.get::<String>("meta", "published_hash")? {
        ensure!(
            crate::file_digest(&root.join("archive.json"))?.0 == expected,
            "published archive changed"
        );
    }
    store.for_each::<Attachment>("attachment", |id, mut attachment| {
        if !matches!(attachment.status, AttachmentState::Downloaded { .. }) {
            attachment.status = AttachmentState::Pending;
            store.put("attachment", &id, &attachment)?;
        }
        Ok(())
    })?;
    downloader.drain(&store, api)?;
    crate::snapshot::publish(&store)
}
