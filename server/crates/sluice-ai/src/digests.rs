//! Digest mode: a channel's posts summarised into digest entries of that
//! channel on a schedule, plus the map/reduce writer briefings and
//! catch-ups share (see [`crate::mapreduce`]).

use std::sync::Arc;

use sluice_core::time;
use sluice_store::{
    BRIEFING_TYPE, ChannelDigest, DigestMeta, DigestSchedule, DigestSection, Entry,
    NewGeneratedEntry, RETRY_MINUTES, StoreError,
};

use crate::mapreduce::{self, Item, Topic};
use crate::{Ai, AiError, Completion, Job, Resolved};

/// Model calls and tokens a digest took.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Tally {
    pub calls: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

impl Tally {
    fn add(&mut self, c: &Completion) {
        self.calls += 1;
        self.prompt_tokens += c.prompt_tokens;
        self.completion_tokens += c.completion_tokens;
    }
}

/// A written digest: overview, sections and what it cost.
#[derive(Debug, Clone)]
pub struct Written {
    pub overview: String,
    pub sections: Vec<DigestSection>,
    pub tally: Tally,
}

impl Written {
    /// The entry's metadata.
    pub fn meta(&self, kind: &str, covered_ids: Vec<i64>, model: Option<String>) -> DigestMeta {
        DigestMeta {
            kind: kind.to_owned(),
            covered_ids,
            generated_at: time::now_string(),
            model,
            feed_id: None,
            overview: self.overview.clone(),
            sections: self.sections.clone(),
            calls: self.tally.calls,
            prompt_tokens: self.tally.prompt_tokens,
            completion_tokens: self.tally.completion_tokens,
        }
    }

    pub fn html(&self) -> String {
        ammonia::clean(&mapreduce::render_html(&self.overview, &self.sections))
    }
}

/// Errors that end a digest run (the endpoint is down or over the limit);
/// anything else (an unusable reply) is worked around.
fn fatal(e: &AiError) -> bool {
    e.is_transient()
        || matches!(
            e,
            AiError::DailyLimit(_)
                | AiError::NotConfigured
                | AiError::NoModel(_)
                | AiError::Store(_)
                | AiError::Status { .. }
                | AiError::OnlyThinking
        )
}

impl Ai {
    /// Map then reduce: every item in `summarise` gets a summary (stored
    /// as its entry's summary), the model groups them into topics and
    /// writes the overview, and the sections are assembled so that no item
    /// is dropped. `pinned` go first ("Top stories"); `listed` are only
    /// listed.
    pub(crate) async fn write_digest(
        &self,
        user_id: i64,
        r: &Resolved,
        name: &str,
        items: &mut [Item],
        pinned: &[usize],
        listed: &[usize],
    ) -> Result<Written, AiError> {
        let mut tally = Tally::default();
        let summarise: Vec<usize> = (0..items.len()).filter(|i| !listed.contains(i)).collect();

        // Map.
        let mut needs = Vec::new();
        for &i in &summarise {
            if items[i].summary.is_some() {
                continue;
            }
            if items[i].is_short() {
                let text = items[i].text.trim().to_owned();
                items[i].summary = Some(text).filter(|t| !t.is_empty());
            } else {
                needs.push(i);
            }
        }
        for batch in mapreduce::map_batches(items, &needs) {
            let prompt = mapreduce::map_prompt(items, &batch);
            let max_tokens = u32::try_from(260 * batch.len() + 120).unwrap_or(2000);
            let c = self
                .call(
                    user_id,
                    r,
                    Job::Summary,
                    mapreduce::MAP_SYSTEM,
                    &prompt,
                    max_tokens,
                )
                .await?;
            tally.add(&c);
            let got = mapreduce::parse_map(&c.text, batch.len());
            for (slot, &i) in got.into_iter().zip(&batch) {
                let summary = match slot {
                    Some(s) => Some(s),
                    // Left out of a batch: ask about it alone.
                    None if batch.len() > 1 => {
                        let prompt = mapreduce::map_prompt(items, &[i]);
                        match self
                            .call(
                                user_id,
                                r,
                                Job::Summary,
                                mapreduce::MAP_SYSTEM,
                                &prompt,
                                400,
                            )
                            .await
                        {
                            Ok(c) => {
                                tally.add(&c);
                                mapreduce::parse_map(&c.text, 1).remove(0)
                            }
                            Err(e) if fatal(&e) => return Err(e),
                            Err(_) => None,
                        }
                    }
                    None => None,
                };
                // Still none: the assembled digest shows the post's excerpt.
                if let Some(s) = summary {
                    self.store.set_summary(items[i].entry_id, &s).await?;
                    items[i].summary = Some(s);
                }
            }
        }

        // Reduce.
        let mut overview = String::new();
        let mut topics: Vec<Topic> = Vec::new();
        if summarise.len() >= 2 {
            let chunks = mapreduce::reduce_chunks(items, &summarise);
            let mut chunk_overviews = Vec::new();
            for chunk in &chunks {
                let prompt = mapreduce::reduce_prompt(name, items, chunk);
                let max_tokens = u32::try_from(40 * chunk.len() + 400).unwrap_or(1600);
                match self
                    .call(
                        user_id,
                        r,
                        Job::Digest,
                        mapreduce::REDUCE_SYSTEM,
                        &prompt,
                        max_tokens,
                    )
                    .await
                {
                    Ok(c) => {
                        tally.add(&c);
                        let (ov, t) = mapreduce::parse_reduce(&c.text, chunk);
                        chunk_overviews.extend(ov);
                        topics.extend(t);
                    }
                    Err(e) if fatal(&e) => return Err(e),
                    Err(e) => tracing::debug!(error = %e, "digest reduce failed"),
                }
            }
            topics = mapreduce::merge_topics(topics);
            if chunks.len() == 1 {
                overview = chunk_overviews.pop().unwrap_or_default();
            } else if !topics.is_empty() || !chunk_overviews.is_empty() {
                let mut prompt = format!("Digest: {name}\nTopics:\n");
                for t in &topics {
                    let titles: Vec<&str> = t
                        .members
                        .iter()
                        .filter_map(|&i| items.get(i).map(|it| it.title.trim()))
                        .take(8)
                        .collect();
                    prompt.push_str(&format!("- {}: {}\n", t.title, titles.join("; ")));
                }
                prompt.push_str("\nNotes:\n");
                for o in &chunk_overviews {
                    prompt.push_str(&format!("- {o}\n"));
                }
                match self
                    .call(
                        user_id,
                        r,
                        Job::Digest,
                        mapreduce::OVERVIEW_SYSTEM,
                        &prompt,
                        400,
                    )
                    .await
                {
                    Ok(c) => {
                        tally.add(&c);
                        overview = mapreduce::clean_text(&c.text);
                    }
                    Err(e) if fatal(&e) => return Err(e),
                    Err(_) => overview = chunk_overviews.join(" "),
                }
            }
        }
        let sections = mapreduce::assemble(items, pinned, &topics, listed);
        Ok(Written {
            overview,
            sections,
            tally,
        })
    }

    /// Writes digests of a channel's waiting posts now: one per
    /// `max_posts` of them. Returns the entries written (none when nothing
    /// was waiting).
    pub async fn run_channel_digest(
        &self,
        user_id: i64,
        channel_id: i64,
    ) -> Result<Vec<Entry>, AiError> {
        let d = self
            .store
            .channel_digest(channel_id)
            .await?
            .ok_or(AiError::Store(StoreError::NotFound))?;
        let channel = self.store.channel(user_id, channel_id).await?;
        let r = self.resolve(user_id).await?;
        if r.endpoint.is_none() {
            return Err(AiError::NotConfigured);
        }
        let model = r
            .model(Job::Digest)
            .ok_or(AiError::NoModel(Job::Digest.name()))?
            .to_owned();
        let pending = self
            .store
            .pending_digest_posts(channel_id, &d.covers_from, 5_000)
            .await?;
        if pending.is_empty() {
            return Ok(Vec::new());
        }
        let schedule = d.schedule();
        let size = usize::try_from(d.max_posts.max(1)).unwrap_or(40);
        let parts: Vec<&[i64]> = pending.chunks(size).collect();
        let name = channel.display_title().to_owned();
        let mut written = Vec::new();
        for (n, part) in parts.iter().enumerate() {
            let mut items = Vec::with_capacity(part.len());
            let mut covered = Vec::with_capacity(part.len());
            for id in *part {
                let Ok(e) = self.store.entry(user_id, *id).await else {
                    continue;
                };
                covered.push(e.id);
                items.push(Item::new(&e, &name, e.summary.clone(), None));
            }
            if items.is_empty() {
                continue;
            }
            let w = self
                .write_digest(user_id, &r, &name, &mut items, &[], &[])
                .await?;
            let local = (time::now() + chrono::Duration::minutes(schedule.utc_offset_minutes()))
                .naive_utc();
            let title = mapreduce::digest_title(
                &name,
                local,
                matches!(schedule, DigestSchedule::Daily { .. }),
                items.len(),
                Some((n + 1, parts.len())),
            );
            let entry = self
                .store
                .add_generated_entry(
                    user_id,
                    &NewGeneratedEntry {
                        channel_id,
                        title,
                        content: w.html(),
                        url: String::new(),
                        meta: w.meta("channel", covered, Some(model.clone())),
                        mark_covered: true,
                    },
                )
                .await?;
            written.push(entry);
        }
        Ok(written)
    }

    /// Whether `d` should run now (the SQL already picked daily and
    /// every-hours schedules that are due; every-posts ones wait for
    /// enough posts, and for the retry time after a failure).
    async fn digest_due(&self, d: &ChannelDigest) -> bool {
        match d.schedule() {
            DigestSchedule::EveryPosts { count, .. } => {
                let now = time::now_string();
                if d.next_run_at.as_deref().is_some_and(|t| t > now.as_str()) {
                    return false;
                }
                self.store
                    .pending_digest_posts(d.channel_id, &d.covers_from, count)
                    .await
                    .is_ok_and(|p| i64::try_from(p.len()).unwrap_or(0) >= count)
            }
            _ => true,
        }
    }

    /// Whether a digest (or briefing) of this channel is being written.
    pub fn is_running(&self, channel_id: i64) -> bool {
        self.running
            .lock()
            .map(|r| r.contains(&format!("channel:{channel_id}")))
            .unwrap_or(false)
    }

    /// Starts a channel's digest (or a briefing channel's briefing) in the
    /// background, then records the run and schedules the next. False when
    /// one is already running.
    pub fn start_channel_digest(self: &Arc<Self>, user_id: i64, channel_id: i64) -> bool {
        let key = format!("channel:{channel_id}");
        if !self.claim(&key) {
            return false;
        }
        let ai = Arc::clone(self);
        tokio::spawn(async move {
            let briefing = ai
                .store
                .channel(user_id, channel_id)
                .await
                .is_ok_and(|c| c.channel_type == BRIEFING_TYPE);
            let result = if briefing {
                ai.run_briefing(user_id, channel_id)
                    .await
                    .map(|e| e.into_iter().collect::<Vec<_>>())
            } else {
                ai.run_channel_digest(user_id, channel_id).await
            };
            let schedule = ai
                .store
                .channel_digest(channel_id)
                .await
                .ok()
                .flatten()
                .map(|d| d.schedule())
                .unwrap_or_default();
            let now = time::now();
            let next = schedule.next_run(now, Some(now));
            let (entry_id, error, next) = match &result {
                Ok(entries) => {
                    tracing::info!(channel_id, written = entries.len(), "digest run");
                    (entries.last().map(|e| e.id), None, next)
                }
                Err(e) => {
                    tracing::warn!(channel_id, error = %e, "digest failed");
                    let retry = now + chrono::Duration::minutes(RETRY_MINUTES);
                    (
                        None,
                        Some(e.to_string()),
                        Some(next.map_or(retry, |n| n.min(retry))),
                    )
                }
            };
            let next = next.map(time::format);
            if let Err(e) = ai
                .store
                .finish_channel_digest_run(channel_id, entry_id, error.as_deref(), next.as_deref())
                .await
            {
                tracing::error!(channel_id, error = %e, "could not record digest run");
            }
            ai.release(&key);
        });
        true
    }

    pub(crate) fn claim(&self, key: &str) -> bool {
        self.running
            .lock()
            .map(|mut r| r.insert(key.to_owned()))
            .unwrap_or(false)
    }

    pub(crate) fn release(&self, key: &str) {
        if let Ok(mut r) = self.running.lock() {
            r.remove(key);
        }
    }

    /// Starts every digest and briefing that is due.
    pub(crate) async fn start_due_digests(self: &Arc<Self>) {
        match self.store.due_channel_digests().await {
            Ok(due) => {
                for d in due {
                    if self.digest_due(&d).await {
                        self.start_channel_digest(d.user_id, d.channel_id);
                    }
                }
            }
            Err(e) => tracing::error!(error = %e, "could not list due digests"),
        }
    }
}
