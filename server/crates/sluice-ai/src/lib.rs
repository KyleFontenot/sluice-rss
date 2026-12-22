//! Bring-your-own-LLM features for Sluice: triage of new entries (keep, ad,
//! low value), entry summaries, and digests of feeds or Hacker News.
//!
//! Sluice only calls an OpenAI-compatible endpoint it is given. With none
//! configured every feature here is off and the rest of Sluice is unaffected;
//! when the endpoint is down, entries stay visible and are retried later.

pub mod client;
pub mod digest;
pub mod hn;
pub mod json;
pub mod summary;
pub mod triage;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sluice_core::config::AiDefaults;
use sluice_core::time;
use sluice_sources::Fetcher;
use sluice_store::{AiSettings, Digest, Entry, NewDigestEntry, Store, TriageCandidate};
use tokio::sync::{Notify, watch};

pub use client::{AiError, Completion, Endpoint, LlmClient};

/// Entries sent to the model in one triage call.
const BATCH: usize = 6;
/// Entries looked at per user per pass.
const PER_PASS: i64 = 36;
/// Failed attempts before an entry is left untriaged for good.
const MAX_ATTEMPTS: i64 = 5;
/// How often the worker looks for work when nothing wakes it.
const TICK: Duration = Duration::from_secs(30);
/// Triage never reaches further back than this, whatever the settings say.
const LOOKBACK_HOURS: i64 = 48;
/// Most Hacker News stories in one digest (each costs a model call).
const HN_MAX_STORIES: usize = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    Triage,
    Summary,
    Digest,
}

impl Job {
    fn name(self) -> &'static str {
        match self {
            Self::Triage => "triage",
            Self::Summary => "summaries",
            Self::Digest => "digests",
        }
    }
}

/// A user's settings with the server defaults filled in.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub settings: AiSettings,
    pub endpoint: Option<Endpoint>,
    pub triage_model: Option<String>,
    pub summary_model: Option<String>,
    pub digest_model: Option<String>,
}

impl Resolved {
    pub fn model(&self, job: Job) -> Option<&str> {
        match job {
            Job::Triage => self.triage_model.as_deref(),
            Job::Summary => self.summary_model.as_deref(),
            Job::Digest => self.digest_model.as_deref(),
        }
    }
}

/// Result of a connection test.
#[derive(Debug, Clone, serde::Serialize)]
pub struct TestReport {
    pub ok: bool,
    pub model: Option<String>,
    pub milliseconds: Option<u128>,
    /// The sample verdict, when the model's reply was usable.
    pub verdict: Option<String>,
    pub reply: Option<String>,
    pub problem: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PassReport {
    pub classified: usize,
    pub hidden: usize,
    pub summarised: usize,
}

pub struct Ai {
    store: Store,
    client: LlmClient,
    fetcher: Fetcher,
    defaults: AiDefaults,
    wake: Notify,
    started: String,
    /// Digests being generated now.
    running: Mutex<HashSet<i64>>,
}

impl Ai {
    pub fn new(store: Store, defaults: AiDefaults) -> Arc<Self> {
        Arc::new(Self {
            store,
            client: LlmClient::new(),
            fetcher: Fetcher::new().expect("HTTP client"),
            defaults,
            wake: Notify::new(),
            started: time::now_string(),
            running: Mutex::default(),
        })
    }

    pub fn wake(&self) {
        self.wake.notify_one();
    }

    pub fn defaults(&self) -> &AiDefaults {
        &self.defaults
    }

    pub fn is_running(&self, digest_id: i64) -> bool {
        self.running
            .lock()
            .map(|r| r.contains(&digest_id))
            .unwrap_or(false)
    }

    pub async fn resolve(&self, user_id: i64) -> Result<Resolved, AiError> {
        let settings = self.store.ai_settings(user_id).await?;
        let pick = |v: &Option<String>| v.clone().filter(|s| !s.trim().is_empty());
        let base_url = pick(&settings.base_url).or_else(|| self.defaults.base_url.clone());
        let api_key = pick(&settings.api_key).or_else(|| self.defaults.api_key.clone());
        let any_model = pick(&settings.triage_model)
            .or_else(|| pick(&settings.summary_model))
            .or_else(|| pick(&settings.digest_model))
            .or_else(|| self.defaults.model.clone());
        Ok(Resolved {
            endpoint: base_url.map(|base_url| Endpoint { base_url, api_key }),
            triage_model: pick(&settings.triage_model).or_else(|| any_model.clone()),
            summary_model: pick(&settings.summary_model).or_else(|| any_model.clone()),
            digest_model: pick(&settings.digest_model).or_else(|| any_model.clone()),
            settings,
        })
    }

    /// One model call for `user_id`, within the daily limit, with usage recorded.
    async fn call(
        &self,
        user_id: i64,
        r: &Resolved,
        job: Job,
        system: &str,
        user: &str,
        max_tokens: u32,
    ) -> Result<Completion, AiError> {
        let endpoint = r.endpoint.as_ref().ok_or(AiError::NotConfigured)?;
        let model = r.model(job).ok_or(AiError::NoModel(job.name()))?;
        let limit = r.settings.daily_call_limit;
        if limit > 0 && self.store.ai_calls_today(user_id).await? >= limit {
            return Err(AiError::DailyLimit(limit));
        }
        let result = self
            .client
            .chat(endpoint, model, system, user, max_tokens)
            .await;
        match &result {
            Ok(c) => {
                self.store
                    .record_ai_usage(user_id, c.prompt_tokens, c.completion_tokens)
                    .await?;
            }
            Err(_) => self.store.record_ai_usage(user_id, 0, 0).await?,
        }
        result
    }

    /// Runs a sample triage to check the endpoint, the model and whether its
    /// replies can be read.
    pub async fn test(&self, user_id: i64) -> Result<TestReport, AiError> {
        let r = self.resolve(user_id).await?;
        let mut report = TestReport {
            ok: false,
            model: r.triage_model.clone(),
            milliseconds: None,
            verdict: None,
            reply: None,
            problem: None,
        };
        let sample = [triage::Item {
            feed: "Tech Deals Daily".into(),
            title: "Sponsored: Save 40% on noise-cancelling headphones today only".into(),
            url: "https://example.com/deal".into(),
            content: "<p>Our partners at AudioMax are offering 40% off. Use code SAVE40 at checkout. We earn a commission on purchases.</p>".into(),
        }];
        let prompt = triage::prompt(&sample, &[]);
        match self
            .call(user_id, &r, Job::Triage, triage::SYSTEM, &prompt, 200)
            .await
        {
            Ok(c) => {
                report.milliseconds = Some(c.elapsed.as_millis());
                let mut reply = c.text.clone();
                reply.truncate(500);
                report.reply = Some(reply);
                match triage::parse(&c.text, 1).remove(0) {
                    Some(v) => {
                        report.ok = true;
                        report.verdict = Some(v.verdict);
                    }
                    None => {
                        report.problem = Some(if c.truncated {
                            "The reply was cut off before it finished; the model may be thinking first. Use a model or alias with thinking turned off.".into()
                        } else {
                            "The model answered, but not in the JSON format Sluice asked for. A larger or instruction-tuned model may do better.".into()
                        });
                    }
                }
            }
            Err(e) => report.problem = Some(e.to_string()),
        }
        Ok(report)
    }

    /// Summarises one entry now and stores the summary.
    pub async fn summarize(&self, user_id: i64, entry_id: i64) -> Result<Entry, AiError> {
        let r = self.resolve(user_id).await?;
        let entry = self.store.entry(user_id, entry_id).await?;
        let channel = self.store.channel(user_id, entry.channel_id).await?;
        self.summarize_entry(user_id, &r, channel.display_title(), &entry)
            .await?;
        Ok(self.store.entry(user_id, entry_id).await?)
    }

    async fn summarize_entry(
        &self,
        user_id: i64,
        r: &Resolved,
        feed: &str,
        entry: &Entry,
    ) -> Result<String, AiError> {
        let prompt = summary::prompt(feed, &entry.title, &entry.content);
        let c = self
            .call(user_id, r, Job::Summary, summary::SYSTEM, &prompt, 400)
            .await?;
        let text = summary::clean(&c.text);
        if text.is_empty() {
            return Err(AiError::Unparseable("empty summary".into()));
        }
        self.store.set_summary(entry.id, &text).await?;
        Ok(text)
    }

    /// Classifies new entries for one user, and summarises long ones when
    /// automatic summaries are on.
    pub async fn triage_pass(&self, user_id: i64) -> Result<PassReport, AiError> {
        let r = self.resolve(user_id).await?;
        let mut report = PassReport::default();
        if r.endpoint.is_none() {
            return Ok(report);
        }
        let floor = time::format(time::now() - chrono::Duration::hours(LOOKBACK_HOURS));
        let since = r
            .settings
            .triage_since
            .clone()
            .unwrap_or_else(|| self.started.clone())
            .max(floor);
        let candidates = self
            .store
            .triage_candidates(user_id, &since, &r.settings.triage_mode, PER_PASS)
            .await?;
        if candidates.is_empty() {
            return Ok(report);
        }

        let mut to_model: Vec<(TriageCandidate, String)> = Vec::new();
        let mut decided: Vec<(TriageCandidate, triage::Verdict)> = Vec::new();
        for c in candidates {
            if c.mode == "off" {
                self.after_triage(user_id, &r, &c, None, &mut report)
                    .await?;
                continue;
            }
            if let Some(v) = triage::heuristic(&c.title, &c.content) {
                decided.push((c, v));
                continue;
            }
            let hash = triage::content_hash(&c.title, &c.content);
            if let Some((verdict, confidence, reason)) = self.store.cached_verdict(&hash).await? {
                decided.push((
                    c,
                    triage::Verdict {
                        verdict,
                        confidence,
                        reason,
                    },
                ));
                continue;
            }
            to_model.push((c, hash));
        }
        for (c, v) in decided {
            self.apply(user_id, &r, &c, &v, &mut report).await?;
        }

        for batch in to_model.chunks(BATCH) {
            let verdicts = match self.classify(user_id, &r, batch).await {
                Ok(v) => v,
                Err(e) if e.is_transient() || matches!(e, AiError::DailyLimit(_)) => {
                    // Endpoint down or over the limit: try again next pass.
                    for (c, _) in batch {
                        self.store.ai_attempt_failed(c.id, MAX_ATTEMPTS).await?;
                    }
                    return Err(e);
                }
                Err(e) => {
                    tracing::debug!(error = %e, "triage batch failed");
                    vec![None; batch.len()]
                }
            };
            for ((c, hash), verdict) in batch.iter().zip(verdicts) {
                match verdict {
                    Some(v) => {
                        self.store
                            .cache_verdict(hash, &v.verdict, v.confidence, &v.reason)
                            .await?;
                        self.apply(user_id, &r, c, &v, &mut report).await?;
                    }
                    None => self.store.ai_attempt_failed(c.id, MAX_ATTEMPTS).await?,
                }
            }
        }
        Ok(report)
    }

    /// Asks the model about a batch; entries its reply leaves out are asked
    /// about one at a time.
    async fn classify(
        &self,
        user_id: i64,
        r: &Resolved,
        batch: &[(TriageCandidate, String)],
    ) -> Result<Vec<Option<triage::Verdict>>, AiError> {
        let mut examples = Vec::new();
        let mut seen = HashSet::new();
        for (c, _) in batch {
            if seen.insert(c.channel_id) {
                for f in self.store.feedback_examples(c.channel_id, 3).await? {
                    examples.push((c.channel_title.clone(), f));
                }
            }
        }
        examples.truncate(8);
        let items: Vec<triage::Item> = batch
            .iter()
            .map(|(c, _)| triage::Item {
                feed: c.channel_title.clone(),
                title: sluice_sources::social::title_for_clients(&c.title, &c.content, &c.url),
                url: c.url.clone(),
                content: c.content.clone(),
            })
            .collect();
        let max_tokens = u32::try_from(80 * items.len() + 120).unwrap_or(600);
        let prompt = triage::prompt(&items, &examples);
        let c = self
            .call(user_id, r, Job::Triage, triage::SYSTEM, &prompt, max_tokens)
            .await?;
        let mut verdicts = triage::parse(&c.text, items.len());
        if items.len() > 1 {
            for (i, slot) in verdicts.iter_mut().enumerate() {
                if slot.is_none() {
                    let prompt = triage::prompt(std::slice::from_ref(&items[i]), &examples);
                    let single = self
                        .call(user_id, r, Job::Triage, triage::SYSTEM, &prompt, 200)
                        .await?;
                    *slot = triage::parse(&single.text, 1).remove(0);
                }
            }
        }
        Ok(verdicts)
    }

    async fn apply(
        &self,
        user_id: i64,
        r: &Resolved,
        c: &TriageCandidate,
        v: &triage::Verdict,
        report: &mut PassReport,
    ) -> Result<(), AiError> {
        let hide =
            (c.mode == "hide" && v.verdict != "keep" && v.confidence >= r.settings.hide_confidence)
                .then(|| triage::filtered_reason(v));
        let hidden = self
            .store
            .set_ai_verdict(c.id, &v.verdict, v.confidence, &v.reason, hide.as_deref())
            .await?;
        report.classified += 1;
        if hidden {
            report.hidden += 1;
            return Ok(());
        }
        self.after_triage(user_id, r, c, Some(v), report).await
    }

    /// Automatic summary for a kept entry, and the final state when the
    /// entry wasn't sent to the model.
    async fn after_triage(
        &self,
        user_id: i64,
        r: &Resolved,
        c: &TriageCandidate,
        verdict: Option<&triage::Verdict>,
        report: &mut PassReport,
    ) -> Result<(), AiError> {
        if verdict.is_none() {
            self.store.set_ai_state(c.id, "skipped").await?;
        }
        let threshold = r.settings.auto_summary_words;
        let kept = verdict.is_none_or(|v| v.verdict == "keep");
        if threshold > 0
            && kept
            && c.summary.is_none()
            && summary::word_count(&c.content) >= usize::try_from(threshold).unwrap_or(usize::MAX)
        {
            let entry = self.store.entry(user_id, c.id).await?;
            match self
                .summarize_entry(user_id, r, &c.channel_title, &entry)
                .await
            {
                Ok(_) => report.summarised += 1,
                Err(e) if e.is_transient() || matches!(e, AiError::DailyLimit(_)) => return Err(e),
                Err(e) => tracing::debug!(entry_id = c.id, error = %e, "summary failed"),
            }
        }
        Ok(())
    }

    /// Generates a digest now and stores it as an entry.
    pub async fn run_digest(&self, d: &Digest) -> Result<Entry, AiError> {
        let r = self.resolve(d.user_id).await?;
        let since = time::format(time::now() - chrono::Duration::hours(d.window_hours));
        let date = (time::now() + chrono::Duration::minutes(d.utc_offset_minutes))
            .format("%b %-d")
            .to_string();
        let title = format!("{}: {date}", d.name);
        let (content, url) = if d.scope == "hackernews" {
            (
                self.hn_digest(&r, d).await?,
                "https://news.ycombinator.com/".to_owned(),
            )
        } else {
            let found = self.store.digest_entries(d, &since).await?;
            if found.is_empty() {
                (
                    "<p>Nothing new in this digest's channels during this period.</p>".to_owned(),
                    String::new(),
                )
            } else {
                let items: Vec<digest::DigestItem> = found
                    .into_iter()
                    .map(|(e, feed)| digest::DigestItem {
                        title: sluice_sources::social::title_for_clients(
                            &e.title, &e.content, &e.url,
                        ),
                        feed,
                        url: e.url,
                        content: e.content,
                        summary: e.summary,
                    })
                    .collect();
                let prompt = digest::feed_prompt(&d.name, &items);
                let c = self
                    .call(
                        d.user_id,
                        &r,
                        Job::Digest,
                        digest::FEED_SYSTEM,
                        &prompt,
                        1500,
                    )
                    .await?;
                (digest::render_feed(&c.text, &items), String::new())
            }
        };
        let content = ammonia::clean(&content);
        let entry = self
            .store
            .add_digest_entry(
                d.user_id,
                &NewDigestEntry {
                    title,
                    content,
                    url,
                },
            )
            .await?;
        Ok(entry)
    }

    async fn hn_digest(&self, r: &Resolved, d: &Digest) -> Result<String, AiError> {
        let limit = usize::try_from(d.max_items)
            .unwrap_or(10)
            .min(HN_MAX_STORIES);
        let stories = hn::top_stories(&self.fetcher, d.window_hours, d.min_points, limit)
            .await
            .map_err(|e| AiError::Network(format!("Hacker News: {e}")))?;
        if stories.is_empty() {
            return Ok(
                "<p>No Hacker News stories reached the score threshold in this period.</p>".into(),
            );
        }
        let mut done = Vec::new();
        for story in stories {
            let article = match &story.url {
                Some(url) => hn::article(&self.fetcher, url).await,
                None => None,
            };
            let discussion = hn::discussion(&self.fetcher, &story.id)
                .await
                .unwrap_or_default();
            let prompt = digest::story_prompt(&story, article.as_deref(), &discussion);
            let (summary, talk) = match self
                .call(
                    d.user_id,
                    r,
                    Job::Digest,
                    digest::STORY_SYSTEM,
                    &prompt,
                    400,
                )
                .await
            {
                Ok(c) => digest::parse_story(&c.text),
                Err(e) if e.is_transient() || matches!(e, AiError::DailyLimit(_)) => return Err(e),
                Err(e) => {
                    tracing::debug!(story = %story.id, error = %e, "story summary failed");
                    (String::new(), String::new())
                }
            };
            done.push((story, summary, talk));
        }
        let overview = match self
            .call(
                d.user_id,
                r,
                Job::Digest,
                digest::OVERVIEW_SYSTEM,
                &digest::overview_prompt(&done),
                400,
            )
            .await
        {
            Ok(c) => summary::clean(&c.text),
            Err(e) if e.is_transient() || matches!(e, AiError::DailyLimit(_)) => return Err(e),
            Err(_) => String::new(),
        };
        Ok(digest::render_hn(&overview, &done))
    }

    /// Starts a digest in the background. False when it's already running.
    pub fn start_digest(self: &Arc<Self>, d: Digest) -> bool {
        {
            let Ok(mut running) = self.running.lock() else {
                return false;
            };
            if !running.insert(d.id) {
                return false;
            }
        }
        let ai = Arc::clone(self);
        tokio::spawn(async move {
            let result = ai.run_digest(&d).await;
            let (entry_id, error) = match &result {
                Ok(e) => {
                    tracing::info!(digest_id = d.id, entry_id = e.id, "digest generated");
                    (Some(e.id), None)
                }
                Err(e) => {
                    tracing::warn!(digest_id = d.id, error = %e, "digest failed");
                    (None, Some(e.to_string()))
                }
            };
            if let Err(e) = ai
                .store
                .finish_digest_run(&d, entry_id, error.as_deref())
                .await
            {
                tracing::error!(digest_id = d.id, error = %e, "could not record digest run");
            }
            if let Ok(mut running) = ai.running.lock() {
                running.remove(&d.id);
            }
        });
        true
    }

    /// Runs until `shutdown` turns true: triage passes for every user and
    /// digests that are due.
    pub async fn run(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        tracing::info!(
            server_endpoint = self.defaults.base_url.is_some(),
            "AI worker started"
        );
        // Back off per user when their endpoint fails.
        let mut paused_until: HashMap<i64, tokio::time::Instant> = HashMap::new();
        loop {
            if *shutdown.borrow() {
                break;
            }
            match self.store.due_digests().await {
                Ok(due) => {
                    for d in due {
                        self.start_digest(d);
                    }
                }
                Err(e) => tracing::error!(error = %e, "could not list due digests"),
            }
            let users = self.store.user_ids().await.unwrap_or_default();
            for user_id in users {
                if paused_until
                    .get(&user_id)
                    .is_some_and(|t| *t > tokio::time::Instant::now())
                {
                    continue;
                }
                match self.triage_pass(user_id).await {
                    Ok(r) if r.classified + r.summarised > 0 => tracing::info!(
                        user_id,
                        classified = r.classified,
                        hidden = r.hidden,
                        summarised = r.summarised,
                        "triage pass"
                    ),
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(user_id, error = %e, "triage paused");
                        paused_until.insert(
                            user_id,
                            tokio::time::Instant::now() + Duration::from_secs(300),
                        );
                    }
                }
            }
            tokio::select! {
                () = tokio::time::sleep(TICK) => {}
                () = self.wake.notified() => {}
                _ = shutdown.changed() => break,
            }
        }
        tracing::info!("AI worker stopped");
    }
}
