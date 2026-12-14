//! Conversation grouping with indexed history and a bounded candidate window.
use crate::{
    archive::{Author, Channel, Content, Message},
    decision::{self, Decider},
    disk_archive::DiskArchive,
    disk_plan::DiskPlan,
    grouping::{context_entry, excerpt, Config},
    planner,
    store::Store,
};
use anyhow::{ensure, Context, Result};
use rusqlite::params;
use serde::{ser::SerializeMap, Serialize};
use serde_json::{json, Value};
use std::{io::Write, path::Path, time::Instant};

struct Map<'a>(&'a Store, &'a str);
impl Serialize for Map<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut out = s.serialize_map(None)?;
        self.0
            .for_each::<Value>(self.1, |id, value| {
                out.serialize_entry(&id, &value)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                Ok(())
            })
            .map_err(serde::ser::Error::custom)?;
        out.end()
    }
}
pub struct Run {
    pub archive_hash: String,
    pub cost: Option<f64>,
    pub elapsed_ms: u64,
}
impl Run {
    pub fn write(&self, plan: &DiskPlan, writer: impl Write) -> Result<()> {
        #[derive(Serialize)]
        struct View<'a> {
            archive_hash: &'a str,
            assignments: Map<'a>,
            candidates: Map<'a>,
            cost: Option<f64>,
            elapsed_ms: u64,
            reviewer_seconds: Option<f64>,
            error: Option<String>,
        }
        serde_json::to_writer(
            writer,
            &View {
                archive_hash: &self.archive_hash,
                assignments: Map(plan.store(), "group_assignment"),
                candidates: Map(plan.store(), "group_candidates"),
                cost: self.cost,
                elapsed_ms: self.elapsed_ms,
                reviewer_seconds: None,
                error: None,
            },
        )?;
        Ok(())
    }
    pub fn write_new(&self, plan: &DiskPlan, path: &Path) -> Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        {
            let mut writer = std::io::BufWriter::new(&mut file);
            self.write(plan, &mut writer)?;
            writer.flush()?;
        }
        file.as_file().sync_all()?;
        file.persist_noclobber(path)?;
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    }
}
struct Candidate {
    id: String,
    first: String,
    last: String,
    previous: Option<String>,
    title: Option<String>,
}

pub fn group(
    archive: DiskArchive,
    planning: &planner::Config,
    config: &Config,
    decider: &mut impl Decider,
) -> Result<(DiskPlan, Run)> {
    config.validate()?;
    ensure!(
        planning.destination.is_topics(),
        "chat does not use conversation grouping"
    );
    let started = Instant::now();
    let plan_id = format!("plan-{}", crate::hash(&(&archive, planning, config))?);
    let mut plan = DiskPlan::build(archive, planning)?;
    plan.store().transaction(|| {
        let s=plan.store();
        let name=|author:&str|->Result<Option<String>>{Ok(s.get::<Author>("author",author)?.map(|a|a.name))};
        s.db.execute_batch("DELETE FROM members WHERE topic IN (SELECT t.id FROM topics t JOIN records c ON c.kind='channel' AND c.id=t.channel WHERE json_extract(c.json,'$.kind')!='thread');
DELETE FROM topics WHERE id NOT IN (SELECT topic FROM members);
INSERT INTO records SELECT 'group_assignment',message_id,json_quote(topic) FROM members;
CREATE TABLE group_topics(id TEXT PRIMARY KEY,channel TEXT NOT NULL,first TEXT NOT NULL,last TEXT NOT NULL,previous TEXT,seconds INTEGER NOT NULL,nanos INTEGER NOT NULL,numeric_id TEXT NOT NULL);
CREATE INDEX group_recent ON group_topics(channel,seconds DESC,nanos DESC,numeric_id DESC);")?;
        let mut statement=s.db.prepare("SELECT m.id FROM message_order m JOIN records c ON c.kind='channel' AND c.id=m.channel WHERE json_extract(c.json,'$.kind')!='thread' AND NOT EXISTS(SELECT 1 FROM records e WHERE e.kind='plan_exclusion' AND e.id=m.id) ORDER BY m.seconds,m.nanos,m.numeric_id")?;
        let mut rows=statement.query([])?;
        while let Some(row)=rows.next()? {
            let id:String=row.get(0)?;
            let message:Message=s.get("message",&id)?.context("message missing")?;
            let channel:Channel=s.get("channel",&message.channel_id)?.context("channel missing")?;
            let new_id=format!("inferred-{}-{}",message.channel_id,id);
            let reply=match message.reply_to.as_ref() {
                Some(reply) if s.get::<Message>("message",reply)?.is_some_and(|m|m.channel_id==message.channel_id)=>s.get::<Option<String>>("group_assignment",reply)?.flatten(),
                _=>None,
            };
            let mut uncertain=None;let mut failed=false;let mut title=None;
            let (group,mut reason)=if let Some(name)=planning.overrides.get(&id) {
                (format!("manual-{}-{}",message.channel_id,crate::digest(name.as_bytes())),"manual assignment".to_owned())
            } else if let Some(group)=reply {
                s.put("group_candidates",&id,&vec![message.reply_to.clone().unwrap()])?;
                (group,"explicit same-channel reply".into())
            } else {
                let cutoff=message.created_at.timestamp().saturating_sub(config.recent_seconds);
                let filter="channel=?1 AND (seconds>=?2 OR (seconds=?3 AND nanos>?4))";
                let eligible:u64=s.db.query_row(&format!("SELECT count(*) FROM group_topics WHERE {filter}"),params![message.channel_id,cutoff,cutoff.saturating_sub(1),message.created_at.timestamp_subsec_nanos()],|r|r.get(0))?;
                let mut stmt=s.db.prepare(&format!("SELECT id,first,last,previous,(SELECT t.title FROM topics t WHERE t.id=group_topics.id AND t.origin='model') FROM group_topics WHERE {filter} ORDER BY seconds DESC,nanos DESC,numeric_id DESC LIMIT ?5"))?;
                let candidates=stmt.query_map(params![message.channel_id,cutoff,cutoff.saturating_sub(1),message.created_at.timestamp_subsec_nanos(),config.max_candidates as u64],|r|Ok(Candidate{id:r.get(0)?,first:r.get(1)?,last:r.get(2)?,previous:r.get(3)?,title:r.get(4)?}))?.collect::<rusqlite::Result<Vec<_>>>()?;
                let mut choices=vec!["new".to_owned(),"uncertain".to_owned()];
                let mut state_candidates=vec![];let mut seen=vec![];
                for (i,topic) in candidates.iter().enumerate(){
                    let key=format!("c{i}");choices.push(key.clone());
                    let mut ids=vec![topic.first.clone(),topic.last.clone()];ids.extend(topic.previous.clone());
                    let mut messages=ids.iter().map(|id|s.get::<Message>("message",id)?.context("candidate message missing")).collect::<Result<Vec<_>>>()?;
                    messages.sort_by_key(|m|(m.created_at,m.id.parse::<u64>().expect("validated id")));
                    messages.dedup_by(|a,b|a.id==b.id);
                    seen.extend(messages.iter().map(|m|m.id.clone()));
                    state_candidates.push(json!({"choice":key,"title":topic.title,"messages":messages.iter().map(|m|Ok(excerpt(m,name(&m.author_id)?.as_deref(),config.excerpt_chars))).collect::<Result<Vec<_>>>()?}));
                }
                s.put("group_candidates",&id,&seen)?;
                if !matches!(message.content,Content::Available(_)) {
                    uncertain=Some("message content unavailable".into());(new_id.clone(),"uncertain".into())
                } else if candidates.is_empty() {
                    let any:bool=s.db.query_row("SELECT EXISTS(SELECT 1 FROM group_topics WHERE channel=?)",[&message.channel_id],|r|r.get(0))?;
                    if any {uncertain=Some("older conversations outside candidate window; review boundary".into());}
                    (new_id.clone(),"no eligible candidates; new provisional topic".into())
                } else {
                    let candidate_ids:Vec<&str>=candidates.iter().map(|t|t.id.as_str()).collect();
                    let numeric=format!("{:020}",id.parse::<u64>()?);
                    let mut stmt=s.db.prepare("SELECT m.id,mb.topic FROM message_order m JOIN members mb ON mb.message_id=m.id WHERE m.channel=?1 AND (m.seconds,m.nanos,m.numeric_id)<(?2,?3,?4) ORDER BY m.seconds DESC,m.nanos DESC,m.numeric_id DESC LIMIT ?5")?;
                    let mut rows=stmt.query_map(params![message.channel_id,message.created_at.timestamp(),message.created_at.timestamp_subsec_nanos(),numeric,config.context_messages as u64],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
                    rows.reverse();
                    let preceding=rows.iter().map(|(mid,topic)|{let m=s.get::<Message>("message",mid)?.context("context message missing")?;Ok(context_entry(&m,name(&m.author_id)?.as_deref(),topic,&candidate_ids,config.excerpt_chars))}).collect::<Result<Vec<_>>>()?;
                    let state=json!({"version":crate::grouping::VERSION,"community":config.community,"preceding":preceding,"current":excerpt(&message,name(&message.author_id)?.as_deref(),config.excerpt_chars),"candidates":state_candidates,"eligible_candidates":eligible,"omitted_candidates":eligible.saturating_sub(candidates.len() as u64),"choices":choices,"config":config.model_view()});
                    let request=decision::request_with(&config.model,config.protocol,&state,&choices,&config.request_options());
                    match decider.decide(&id,&request) {
                        Ok(result) if result.confidence>=config.threshold && result.choice!="uncertain"=>{title=result.title.clone();
                            if result.choice=="new" {(new_id.clone(),"model: new conversation".into())}
                            else if let Some(index)=result.choice.strip_prefix('c').and_then(|s|s.parse::<usize>().ok()).filter(|i|*i<candidates.len()) {
                                (candidates[index].id.clone(),format!("model: {} (score {})",result.choice,result.confidence))
                            } else {uncertain=Some("model returned unknown candidate".into());(new_id.clone(),"uncertain".into())}
                        },
                        Ok(_)=>{uncertain=Some("low score or ambiguous decision".into());(new_id.clone(),"uncertain".into())},
                        Err(error)=>{failed=true;uncertain=Some(format!("{error:#}"));(new_id.clone(),"uncertain".into())},
                    }
                }
            };
            let assignment=if let Some(error)=uncertain {if failed || planning.uncertain_policy.blocks() {plan.issue(&format!("decision:{id}: {error}"))?;} else {reason=format!("{}: {error}",crate::plan::UNCERTAIN_REASON);} None}else{Some(group.clone())};
            s.put("group_assignment",&id,&assignment)?;
            let seconds=message.created_at.timestamp();let nanos=message.created_at.timestamp_subsec_nanos();let numeric=format!("{:020}",id.parse::<u64>()?);
            s.db.execute("INSERT OR IGNORE INTO topics VALUES(?1,?2,?3,'deterministic',?4,?5,?6)",params![group,message.channel_id,format!("{} - {}",channel.name,message.created_at.format("%Y-%m-%d %H:%M UTC")),seconds,nanos,numeric])?;
            if let Some(title)=title.filter(|_|assignment.is_some()) {s.db.execute("UPDATE topics SET title=?2,origin='model' WHERE id=?1",params![group,title])?;}
            s.db.execute("INSERT INTO members VALUES(?1,?2)",params![id,group])?;
            s.db.execute("INSERT INTO group_topics VALUES(?1,?2,?3,?3,NULL,?4,?5,?6) ON CONFLICT(id) DO UPDATE SET previous=last,last=excluded.last,seconds=excluded.seconds,nanos=excluded.nanos,numeric_id=excluded.numeric_id",params![group,message.channel_id,id,seconds,nanos,numeric])?;
            s.put("plan_reason",&id,&reason)?;
        }
        Ok(())
    })?;
    plan.header.grouping_version = crate::grouping::VERSION.into();
    plan.header.plan_id = plan_id;
    plan.validate()?;
    let run = Run {
        archive_hash: plan.header.archive_hash.clone(),
        cost: None,
        elapsed_ms: started.elapsed().as_millis().try_into()?,
    };
    Ok((plan, run))
}
