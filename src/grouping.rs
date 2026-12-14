use crate::{
    archive::{Archive, ChannelKind, Content, Message},
    decision::{self, Decider, Protocol},
    evaluation::Run,
    hash,
    plan::{Plan, Topic},
    planner,
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::Instant};
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub model: String,
    pub protocol: Protocol,
    pub threshold: f64,
    pub max_candidates: usize,
    pub recent_seconds: i64,
    pub excerpt_chars: usize,
    /// Channel messages immediately before the current one shown to the model, each
    /// labelled with the conversation it was assigned to.
    pub context_messages: usize,
    /// One or two sentences about the community, so the model can read its subjects.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub community: Option<String>,
    // Provider settings. Unset values are omitted when serialized, so existing request
    // hashes and recorded decisions stay valid.
    /// OpenAI-compatible chat completions URL; defaults to OpenRouter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Environment variable holding the endpoint URL, to keep internal hosts out of config files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_env: Option<String>,
    /// Pace live calls to share a provider politely; unset means no pacing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requests_per_second: Option<f64>,
    /// Environment variable holding the API key; defaults to OPENROUTER_API_KEY.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// Chat output budget; reasoning models need room before the answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Provider-specific request fields merged into chat requests verbatim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<serde_json::Map<String, Value>>,
    /// The provider reports no cost (for example a self-hosted model): continue and
    /// report total cost as unknown instead of halting. Only --max-calls bounds the run.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unpriced: bool,
    /// A second pass that asks whether each inferred topic continues an earlier one in
    /// its channel, joining conversations the per-message pass split. Off when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge: Option<MergeConfig>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MergeConfig {
    /// Minimum confidence to join two topics. A wrong merge mixes conversations, so
    /// this sits above the per-message threshold.
    pub threshold: f64,
    /// Earlier topics offered per decision: those still active nearest in time.
    pub candidates: usize,
    /// Messages shown per topic: its opening two and its latest ones.
    pub messages: usize,
}
impl Default for MergeConfig {
    fn default() -> Self {
        Self {
            threshold: 0.85,
            candidates: 4,
            messages: 8,
        }
    }
}
impl Default for Config {
    fn default() -> Self {
        Self {
            model: "scaledown/classify-1".into(),
            protocol: Protocol::Decisions,
            threshold: 0.85,
            max_candidates: 8,
            recent_seconds: 86400,
            excerpt_chars: 1200,
            context_messages: 10,
            community: None,
            endpoint: None,
            endpoint_env: None,
            requests_per_second: None,
            api_key_env: None,
            max_tokens: None,
            extra_body: None,
            unpriced: false,
            merge: None,
        }
    }
}
/// Request format; candidates carry model titles and decisions return one.
pub const VERSION: &str = "conversation-v5";
impl Config {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.community
                .as_ref()
                .is_none_or(|c| !c.trim().is_empty() && c.chars().count() <= 500),
            "community description must be 1 to 500 characters"
        );
        ensure!(
            self.threshold.is_finite()
                && (0.0..=1.0).contains(&self.threshold)
                && self.max_candidates > 0
                && self.max_candidates <= 8
                && self.recent_seconds > 0
                && self.excerpt_chars > 0
                && self.excerpt_chars <= 1200
                && self.context_messages <= 50,
            "invalid grouping limits"
        );
        ensure!(
            self.max_tokens.is_none_or(|n| (1..=32768).contains(&n)),
            "max_tokens must be between 1 and 32768"
        );
        ensure!(
            (self.endpoint.is_none() && self.endpoint_env.is_none())
                || matches!(self.protocol, Protocol::Chat),
            "a custom endpoint requires the chat protocol"
        );
        ensure!(
            self.endpoint.is_none() || self.endpoint_env.is_none(),
            "set endpoint or endpoint_env, not both"
        );
        if let Some(endpoint) = &self.endpoint {
            check_endpoint(endpoint)?;
        }
        ensure!(
            [&self.api_key_env, &self.endpoint_env]
                .iter()
                .all(|v| v.as_deref().is_none_or(is_env_name)),
            "api_key_env and endpoint_env must be environment variable names"
        );
        ensure!(
            self.requests_per_second
                .is_none_or(|r| r.is_finite() && r > 0.0 && r <= 100.0),
            "requests_per_second must be above 0 and at most 100"
        );
        if let Some(merge) = &self.merge {
            ensure!(
                self.protocol == Protocol::Chat,
                "the merge pass requires the chat protocol"
            );
            ensure!(
                merge.threshold.is_finite() && (0.0..=1.0).contains(&merge.threshold),
                "merge threshold must be between 0 and 1"
            );
            ensure!(
                (1..=8).contains(&merge.candidates) && (2..=20).contains(&merge.messages),
                "merge candidates must be 1 to 8 and messages 2 to 20"
            );
        }
        if let Some(extra) = &self.extra_body {
            ensure!(
                !extra.keys().any(|k| matches!(
                    k.as_str(),
                    "model" | "messages" | "response_format" | "max_tokens"
                )),
                "extra_body cannot override model, messages, response_format or max_tokens"
            );
        }
        Ok(())
    }
    // Only settings that shape what the model is shown. The threshold is applied to the
    // answer afterwards, so it stays out of the request: rescoring at another threshold
    // replays recorded decisions instead of invalidating them. Provider settings are
    // transport details the model has no use for.
    pub(crate) fn model_view(&self) -> Value {
        json!({"max_candidates": self.max_candidates, "recent_seconds": self.recent_seconds, "excerpt_chars": self.excerpt_chars, "context_messages": self.context_messages})
    }
    /// The configured endpoint, reading endpoint_env from the environment when set.
    pub fn resolved_endpoint(&self) -> Result<Option<String>> {
        let Some(name) = &self.endpoint_env else {
            return Ok(self.endpoint.clone());
        };
        let endpoint =
            std::env::var(name).map_err(|_| anyhow::anyhow!("{name} required for endpoint_env"))?;
        let endpoint = endpoint.trim().to_owned();
        check_endpoint(&endpoint)?;
        Ok(Some(endpoint))
    }
    pub fn request_options(&self) -> decision::Options {
        decision::Options {
            max_tokens: self.max_tokens,
            extra_body: self.extra_body.clone(),
        }
    }
}
fn is_env_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}
fn check_endpoint(endpoint: &str) -> Result<()> {
    let url = reqwest::Url::parse(endpoint)?;
    ensure!(
        url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
        "endpoint must be https without embedded credentials"
    );
    Ok(())
}
/// A preceding message as the model sees it: its excerpt plus the conversation it joined,
/// named by candidate choice, or "other" for a conversation not offered as a candidate.
pub(crate) fn context_entry(
    message: &Message,
    author: Option<&str>,
    topic: &str,
    candidates: &[&str],
    limit: usize,
) -> Value {
    let mut entry = excerpt(message, author, limit);
    entry["conversation"] = json!(candidates
        .iter()
        .position(|c| *c == topic)
        .map_or("other".to_owned(), |i| format!("c{i}")));
    entry
}
/// The author's display name travels with the ID: names are what a reader follows.
pub(crate) fn excerpt(message: &Message, author: Option<&str>, limit: usize) -> Value {
    let (text, truncated) = match &message.content {
        Content::Available(body) => (
            body.chars().take(limit).collect::<String>(),
            body.chars().count() > limit,
        ),
        Content::Unavailable(reason) => (format!("[unavailable: {reason}]"), false),
    };
    json!({"id":message.id,"author_id":message.author_id,"author":author,"created_at":message.created_at,"reply_to":message.reply_to,"text":text,"truncated":truncated,"attachment_ids":message.attachment_ids})
}
pub fn group(
    archive: &Archive,
    planning: &planner::Config,
    config: &Config,
    decider: &mut impl Decider,
) -> Result<(Plan, Run)> {
    config.validate()?;
    ensure!(
        planning.destination.is_topics(),
        "chat does not use conversation grouping"
    );
    let started = Instant::now();
    let mut plan = planner::build(archive, planning)?;
    let mut topics: BTreeMap<String, Topic> = plan
        .topics
        .iter()
        .filter(|t| archive.channels[&t.channel_id].kind == ChannelKind::Thread)
        .map(|t| (t.id.clone(), t.clone()))
        .collect();
    let mut assignments: BTreeMap<String, Option<String>> = topics
        .values()
        .flat_map(|t| {
            t.message_ids
                .iter()
                .map(|id| (id.clone(), Some(t.id.clone())))
        })
        .collect();
    let mut candidate_trace = BTreeMap::new();
    let name = |id: &str| {
        archive
            .authors
            .get(&archive.messages[id].author_id)
            .map(|a| a.name.as_str())
    };
    // Processed messages per channel in order, and the conversation each joined.
    let mut history: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut member_of: BTreeMap<String, String> = BTreeMap::new();
    let mut messages: Vec<_> = archive
        .messages
        .values()
        .filter(|m| {
            archive.channels[&m.channel_id].kind != ChannelKind::Thread
                && !plan.exclusions.contains_key(&m.id)
        })
        .collect();
    messages.sort_by_key(|m| (m.created_at, m.id.parse::<u64>().expect("validated ID")));
    for message in messages {
        let new_id = format!("inferred-{}-{}", message.channel_id, message.id);
        let mut uncertain = None;
        let mut failed = false;
        let mut title = None;
        let (group, mut reason) = if let Some(name) = planning.overrides.get(&message.id) {
            (
                format!(
                    "manual-{}-{}",
                    message.channel_id,
                    crate::digest(name.as_bytes())
                ),
                "manual assignment".to_owned(),
            )
        } else if let Some(group) = message
            .reply_to
            .as_ref()
            .and_then(|id| archive.messages.get(id))
            .filter(|m| m.channel_id == message.channel_id)
            .and_then(|m| assignments.get(&m.id))
            .and_then(Option::as_ref)
        {
            candidate_trace.insert(message.id.clone(), vec![message.reply_to.clone().unwrap()]);
            (group.clone(), "explicit same-channel reply".into())
        } else {
            let mut candidates: Vec<_> = topics
                .values()
                .filter(|t| {
                    t.channel_id == message.channel_id
                        && t.message_ids.last().is_some_and(|id| {
                            (message.created_at - archive.messages[id].created_at).num_seconds()
                                <= config.recent_seconds
                        })
                })
                .collect();
            candidates.sort_by_key(|t| {
                let last = &archive.messages[t.message_ids.last().unwrap()];
                std::cmp::Reverse((last.created_at, last.id.parse::<u64>().unwrap()))
            });
            let eligible_count = candidates.len();
            candidates.truncate(config.max_candidates);
            let mut choices = vec!["new".to_owned(), "uncertain".to_owned()];
            let mut state_candidates = vec![];
            let mut seen = vec![];
            for (i, topic) in candidates.iter().enumerate() {
                let key = format!("c{i}");
                choices.push(key.clone());
                let mut ids = vec![topic.message_ids[0].clone()];
                ids.extend(topic.message_ids.iter().rev().take(2).cloned());
                ids.sort_by_key(|id| (archive.messages[id].created_at, id.parse::<u64>().unwrap()));
                ids.dedup();
                seen.extend(ids.clone());
                state_candidates.push(json!({"choice":key,"title":(topic.title_origin == "model").then_some(&topic.title),"messages":ids.iter().map(|id|excerpt(&archive.messages[id],name(id),config.excerpt_chars)).collect::<Vec<_>>()}));
            }
            candidate_trace.insert(message.id.clone(), seen);
            if !matches!(message.content, Content::Available(_)) {
                uncertain = Some("message content unavailable".into());
                (new_id.clone(), "uncertain".into())
            } else if candidates.is_empty() {
                if topics.values().any(|t| t.channel_id == message.channel_id) {
                    uncertain = Some(
                        "older conversations outside candidate window; review boundary".into(),
                    );
                }
                (
                    new_id.clone(),
                    "no eligible candidates; new provisional topic".into(),
                )
            } else {
                let candidate_ids: Vec<&str> = candidates.iter().map(|t| t.id.as_str()).collect();
                let preceding: Vec<Value> = history
                    .get(&message.channel_id)
                    .map(|ids| {
                        let start = ids.len().saturating_sub(config.context_messages);
                        ids[start..]
                            .iter()
                            .map(|id| {
                                context_entry(
                                    &archive.messages[id],
                                    name(id),
                                    &member_of[id],
                                    &candidate_ids,
                                    config.excerpt_chars,
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let state = json!({"version":VERSION,"community":config.community,"preceding":preceding,"current":excerpt(message,name(&message.id),config.excerpt_chars),"candidates":state_candidates,"eligible_candidates":eligible_count,"omitted_candidates":eligible_count.saturating_sub(candidates.len()),"choices":choices,"config":config.model_view()});
                let request = decision::request_with(
                    &config.model,
                    config.protocol,
                    &state,
                    &choices,
                    &config.request_options(),
                );
                match decider.decide(&message.id, &request) {
                    Ok(result)
                        if result.confidence >= config.threshold
                            && result.choice != "uncertain" =>
                    {
                        title = result.title.clone();
                        if result.choice == "new" {
                            (new_id.clone(), "model: new conversation".into())
                        } else if let Some(index) = result
                            .choice
                            .strip_prefix('c')
                            .and_then(|s| s.parse::<usize>().ok())
                            .filter(|i| *i < candidates.len())
                        {
                            (
                                candidates[index].id.clone(),
                                format!("model: {} (score {})", result.choice, result.confidence),
                            )
                        } else {
                            uncertain = Some("model returned unknown candidate".into());
                            (new_id.clone(), "uncertain".into())
                        }
                    }
                    Ok(_) => {
                        uncertain = Some("low score or ambiguous decision".into());
                        (new_id.clone(), "uncertain".into())
                    }
                    Err(error) => {
                        failed = true;
                        uncertain = Some(format!("{error:#}"));
                        (new_id.clone(), "uncertain".into())
                    }
                }
            }
        };
        let title = title.filter(|_| uncertain.is_none());
        if let Some(error) = uncertain {
            // A failed call is not a model judgement: it always needs review.
            if failed || planning.uncertain_policy.blocks() {
                plan.unresolved
                    .push(format!("decision:{}: {error}", message.id));
            } else {
                reason = format!("{}: {error}", crate::plan::UNCERTAIN_REASON);
            }
            assignments.insert(message.id.clone(), None);
        } else {
            assignments.insert(message.id.clone(), Some(group.clone()));
        }
        history
            .entry(message.channel_id.clone())
            .or_default()
            .push(message.id.clone());
        member_of.insert(message.id.clone(), group.clone());
        // Uncertain messages remain visible in provisional singleton topics.
        let topic = topics.entry(group.clone()).or_insert_with(|| Topic {
            id: group,
            channel_id: message.channel_id.clone(),
            title: format!(
                "{} - {}",
                archive.channels[&message.channel_id].name,
                message.created_at.format("%Y-%m-%d %H:%M UTC")
            ),
            title_origin: "deterministic".into(),
            message_ids: vec![],
        });
        if let Some(title) = title {
            topic.title = title;
            topic.title_origin = "model".into();
        }
        topic.message_ids.push(message.id.clone());
        plan.assignment_reasons.insert(message.id.clone(), reason);
    }
    plan.topics = topics.into_values().collect();
    plan.topics.sort_by_key(|t| {
        let m = &archive.messages[&t.message_ids[0]];
        (m.created_at, m.id.parse::<u64>().unwrap())
    });
    plan.grouping_version = VERSION.into();
    plan.plan_id = format!("plan-{}", hash(&(archive, &planning, config))?);
    plan.unresolved.sort();
    plan.unresolved.dedup();
    plan.validate(archive)?;
    Ok((
        plan,
        Run {
            archive_hash: hash(archive)?,
            assignments,
            candidates: candidate_trace,
            cost: None,
            elapsed_ms: started.elapsed().as_millis().try_into()?,
            reviewer_seconds: None,
            error: None,
        },
    ))
}
