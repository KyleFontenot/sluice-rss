//! Webhooks: turns a POST to a channel's secret address into a post.
//!
//! Accepts JSON, form data and plain text, and knows the shapes common
//! senders use:
//!
//! - ntfy (`{topic, title, message, priority, tags, click}`, or a text body
//!   with `Title`/`Priority`/`Tags`/`Click` headers) and Gotify
//!   (`{title, message, priority, extras}`)
//! - Home Assistant's RESTful notify (`{message, title, data}`)
//! - GitHub webhooks (by `X-GitHub-Event`: push, release, workflow_run,
//!   issues, pull_request, ping, star...)
//! - Uptime Kuma (`{heartbeat, monitor, msg}`)
//! - Grafana and Alertmanager (`{status, alerts: [...]}`)
//!
//! Anything else: the usual title/body/url field names, else the JSON
//! pretty-printed. Every value is escaped; markdown in a message is
//! rendered and sanitised.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::html::{self, esc, is_web_url, link, truncate};
use crate::{EventError, EventItem};

/// Largest body accepted (the API refuses bigger ones before this).
pub const MAX_BODY: usize = 64 * 1024;

/// What a webhook says, before it's a post.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Message {
    pub title: Option<String>,
    /// Plain text (or markdown when `markdown`).
    pub body: Option<String>,
    pub markdown: bool,
    pub url: Option<String>,
    /// 1 (min) to 5 (urgent), ntfy's scale.
    pub priority: Option<u8>,
    pub tags: Vec<String>,
    /// Who sent it: `ntfy`, `gotify`, `home_assistant`, `github`,
    /// `uptime_kuma`, `alertmanager`, `grafana`, `json`, `form`, `text`.
    pub format: &'static str,
    /// Extra rows shown as a table (already plain text).
    pub facts: Vec<(String, String)>,
    /// A firing alert, a monitor down: shown as a warning.
    pub alarm: bool,
    /// Pretty-printed JSON when nothing else fit.
    pub raw: Option<String>,
}

fn s(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.trim().to_owned()).filter(|s| !s.is_empty()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn first(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| s(v.pointer(&format!("/{}", k.replace('.', "/")))))
}

fn priority_of(v: Option<&Value>) -> Option<u8> {
    let p = match v? {
        Value::Number(n) => n.as_i64()?,
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "min" => 1,
            "low" => 2,
            "default" => 3,
            "high" => 4,
            "max" | "urgent" => 5,
            other => other.parse().ok()?,
        },
        _ => return None,
    };
    Some(p.clamp(1, 10) as u8)
}

fn tags_of(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a.iter().filter_map(|t| s(Some(t))).take(10).collect(),
        Some(Value::String(t)) => t
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .take(10)
            .collect(),
        _ => Vec::new(),
    }
}

/// GitHub webhook deliveries, by event.
fn github(event: &str, v: &Value) -> Message {
    let repo = first(v, &["repository.full_name"]).unwrap_or_else(|| "GitHub".into());
    let action = first(v, &["action"]);
    let who = first(v, &["sender.login"]);
    let mut m = Message {
        format: "github",
        ..Message::default()
    };
    match event {
        "push" => {
            let branch = first(v, &["ref"])
                .map(|r| r.trim_start_matches("refs/heads/").to_owned())
                .unwrap_or_default();
            let commits = v
                .get("commits")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            m.title = Some(format!(
                "{repo}: {} pushed to {branch}",
                if commits.len() == 1 {
                    "1 commit".into()
                } else {
                    format!("{} commits", commits.len())
                }
            ));
            m.body = Some(
                commits
                    .iter()
                    .take(20)
                    .filter_map(|c| {
                        let msg = s(c.get("message"))?;
                        let line = msg.lines().next().unwrap_or("").to_owned();
                        let id = s(c.get("id"))
                            .map(|i| i.chars().take(7).collect::<String>())
                            .unwrap_or_default();
                        Some(format!("{id} {line}"))
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            m.url = first(v, &["compare", "head_commit.url"]);
        }
        "release" => {
            let tag = first(v, &["release.tag_name"]).unwrap_or_default();
            let name = first(v, &["release.name"]).filter(|n| n != &tag);
            m.title = Some(format!(
                "{repo} {tag} {}{}",
                action.as_deref().unwrap_or("released"),
                name.map(|n| format!(": {n}")).unwrap_or_default()
            ));
            m.body = first(v, &["release.body"]);
            m.markdown = true;
            m.url = first(v, &["release.html_url"]);
        }
        "workflow_run" => {
            let name = first(v, &["workflow_run.name"]).unwrap_or_else(|| "Workflow".into());
            let conclusion = first(v, &["workflow_run.conclusion"])
                .or_else(|| first(v, &["workflow_run.status"]))
                .unwrap_or_default();
            let branch = first(v, &["workflow_run.head_branch"]).unwrap_or_default();
            m.title = Some(format!("{repo}: {name} {conclusion} on {branch}"));
            m.alarm = matches!(
                conclusion.as_str(),
                "failure" | "timed_out" | "startup_failure"
            );
            m.url = first(v, &["workflow_run.html_url"]);
            m.body = first(v, &["workflow_run.display_title"]);
        }
        "workflow_job" | "check_run" | "check_suite" => {
            let key = event;
            let name = first(v, &[&format!("{key}.name")]).unwrap_or_else(|| key.replace('_', " "));
            let conclusion = first(v, &[&format!("{key}.conclusion")])
                .or_else(|| first(v, &[&format!("{key}.status")]))
                .unwrap_or_default();
            m.title = Some(format!("{repo}: {name} {conclusion}"));
            m.alarm = conclusion == "failure";
            m.url = first(v, &[&format!("{key}.html_url")]);
        }
        "issues" | "pull_request" | "discussion" => {
            let key = if event == "issues" { "issue" } else { event };
            let number = first(v, &[&format!("{key}.number")]).unwrap_or_default();
            let title = first(v, &[&format!("{key}.title")]).unwrap_or_default();
            let what = if event == "issues" {
                "issue"
            } else if event == "pull_request" {
                "PR"
            } else {
                "discussion"
            };
            m.title = Some(format!(
                "{repo}: {what} #{number} {}: {title}",
                action.as_deref().unwrap_or("updated")
            ));
            m.body = first(v, &[&format!("{key}.body")]);
            m.markdown = true;
            m.url = first(v, &[&format!("{key}.html_url")]);
        }
        "issue_comment" => {
            let number = first(v, &["issue.number"]).unwrap_or_default();
            m.title = Some(format!(
                "{repo}: comment on #{number} by {}",
                who.clone().unwrap_or_default()
            ));
            m.body = first(v, &["comment.body"]);
            m.markdown = true;
            m.url = first(v, &["comment.html_url"]);
        }
        "star" | "watch" => {
            m.title = Some(format!(
                "{repo} starred by {}",
                who.clone().unwrap_or_else(|| "someone".into())
            ));
            m.url = first(v, &["repository.html_url"]);
        }
        "ping" => {
            m.title = Some(format!("GitHub webhook connected ({repo})"));
            m.body = first(v, &["zen"]);
            m.url = first(v, &["repository.html_url"]);
        }
        other => {
            m.title = Some(format!(
                "{repo}: {}{}",
                other.replace('_', " "),
                action.map(|a| format!(" {a}")).unwrap_or_default()
            ));
            m.url = first(v, &["repository.html_url"]);
        }
    }
    if let Some(w) = who {
        m.facts.push(("By".into(), w));
    }
    m
}

/// Alertmanager and Grafana alert notifications.
fn alerts(v: &Value) -> Message {
    let status = first(v, &["status"]).unwrap_or_else(|| "firing".into());
    let list = v
        .get("alerts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let grafana =
        v.get("orgId").is_some() || v.get("title").is_some() && v.get("message").is_some();
    let name = first(v, &["commonLabels.alertname", "groupLabels.alertname"])
        .or_else(|| list.first().and_then(|a| first(a, &["labels.alertname"])));
    let title = first(v, &["title"]).unwrap_or_else(|| {
        format!(
            "[{}] {}{}",
            status.to_uppercase(),
            name.clone().unwrap_or_else(|| "Alert".into()),
            if list.len() > 1 {
                format!(" ({} alerts)", list.len())
            } else {
                String::new()
            }
        )
    });
    let mut body = Vec::new();
    for a in list.iter().take(20) {
        let summary = first(
            a,
            &[
                "annotations.summary",
                "annotations.description",
                "labels.alertname",
            ],
        )
        .unwrap_or_default();
        let st = first(a, &["status"]).unwrap_or_default();
        let instance = first(a, &["labels.instance"])
            .map(|i| format!(" ({i})"))
            .unwrap_or_default();
        body.push(format!("{}: {summary}{instance}", st.to_uppercase()));
    }
    let body = if body.is_empty() {
        first(v, &["message"])
    } else {
        Some(body.join("\n"))
    };
    Message {
        title: Some(title),
        body,
        url: first(v, &["externalURL"]).or_else(|| {
            list.first()
                .and_then(|a| first(a, &["generatorURL", "panelURL", "dashboardURL"]))
        }),
        format: if grafana { "grafana" } else { "alertmanager" },
        alarm: status == "firing",
        tags: vec![status],
        ..Message::default()
    }
}

/// Reads a JSON payload.
pub fn from_json(v: &Value, headers: &HashMap<String, String>) -> Message {
    if let Some(event) = headers.get("x-github-event") {
        return github(event, v);
    }
    if v.get("heartbeat").is_some() || (v.get("monitor").is_some() && v.get("msg").is_some()) {
        // Uptime Kuma: heartbeat.status 0 = down, 1 = up.
        let down = v.pointer("/heartbeat/status").and_then(Value::as_i64) == Some(0);
        let name = first(v, &["monitor.name"]).unwrap_or_else(|| "Monitor".into());
        return Message {
            title: Some(format!("{name} is {}", if down { "down" } else { "up" })),
            body: first(v, &["heartbeat.msg", "msg"]),
            url: first(v, &["monitor.url"]).filter(|u| is_web_url(u)),
            format: "uptime_kuma",
            alarm: down,
            tags: vec![if down { "down" } else { "up" }.into()],
            ..Message::default()
        };
    }
    if v.get("alerts").is_some_and(Value::is_array) && v.get("status").is_some() {
        return alerts(v);
    }
    let gotify_click = first(v, &["extras.client::notification.click.url"]);
    if v.get("topic").is_some()
        || v.get("click").is_some()
        || v.get("extras").is_some()
        || (v.get("message").is_some() && v.get("priority").is_some())
    {
        let markdown = v.get("markdown").and_then(Value::as_bool).unwrap_or(false)
            || first(v, &["extras.client::display.contentType"]).as_deref()
                == Some("text/markdown");
        return Message {
            title: first(v, &["title"]).or_else(|| first(v, &["topic"])),
            body: first(v, &["message", "body"]),
            markdown,
            url: first(v, &["click"])
                .or(gotify_click)
                .or_else(|| first(v, &["actions.0.url"])),
            priority: priority_of(v.get("priority")),
            tags: tags_of(v.get("tags")),
            format: if v.get("extras").is_some() {
                "gotify"
            } else {
                "ntfy"
            },
            ..Message::default()
        };
    }
    // Home Assistant's RESTful notify: message (+ title, data).
    if v.get("message").is_some()
        && v.as_object().is_some_and(|o| {
            o.keys()
                .all(|k| matches!(k.as_str(), "message" | "title" | "data" | "target"))
        })
    {
        return Message {
            title: first(v, &["title"]),
            body: first(v, &["message"]),
            url: first(v, &["data.url", "data.clickAction", "data.link"]).filter(|u| is_web_url(u)),
            priority: priority_of(v.pointer("/data/priority")),
            tags: tags_of(v.pointer("/data/tags")),
            format: "home_assistant",
            ..Message::default()
        };
    }
    let title = first(
        v,
        &["title", "subject", "name", "summary", "event", "heading"],
    );
    let body = first(
        v,
        &[
            "message",
            "body",
            "text",
            "description",
            "content",
            "msg",
            "details",
        ],
    );
    let url = first(v, &["url", "link", "href", "html_url", "click"]).filter(|u| is_web_url(u));
    if title.is_some() || body.is_some() {
        return Message {
            title,
            body,
            url,
            markdown: v.get("markdown").and_then(Value::as_bool).unwrap_or(false),
            priority: priority_of(v.get("priority")),
            tags: tags_of(v.get("tags")),
            format: "json",
            ..Message::default()
        };
    }
    Message {
        title: None,
        url,
        format: "json",
        raw: Some(truncate(
            &serde_json::to_string_pretty(v).unwrap_or_default(),
            20_000,
        )),
        ..Message::default()
    }
}

/// Header values ntfy reads (`Title`, `X-Title`, `t`...).
fn header<'a>(headers: &'a HashMap<String, String>, names: &[&str]) -> Option<&'a str> {
    names
        .iter()
        .find_map(|n| headers.get(*n))
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
}

/// Reads any payload. `headers` have lowercased names.
pub fn parse(headers: &HashMap<String, String>, body: &[u8]) -> Result<Message, EventError> {
    if body.len() > MAX_BODY {
        return Err(EventError::invalid("the body is too large"));
    }
    let content_type = headers
        .get("content-type")
        .map(|c| c.to_ascii_lowercase())
        .unwrap_or_default();
    let text =
        std::str::from_utf8(body).map_err(|_| EventError::invalid("the body is not UTF-8 text"))?;
    let trimmed = text.trim();
    let mut m = if content_type.contains("json")
        || (content_type.is_empty() || content_type.starts_with("text/plain"))
            && (trimmed.starts_with('{') || trimmed.starts_with('['))
    {
        match serde_json::from_str::<Value>(trimmed) {
            Ok(v) => from_json(&v, headers),
            Err(_) if content_type.contains("json") => {
                return Err(EventError::invalid("the body is not valid JSON"));
            }
            Err(_) => Message {
                body: Some(trimmed.to_owned()),
                format: "text",
                ..Message::default()
            },
        }
    } else if content_type.starts_with("application/x-www-form-urlencoded") {
        let fields: HashMap<String, String> = url::form_urlencoded::parse(trimmed.as_bytes())
            .into_owned()
            .collect();
        let v = Value::Object(
            fields
                .into_iter()
                .map(|(k, v)| (k, Value::String(v)))
                .collect(),
        );
        let mut m = from_json(&v, headers);
        m.format = "form";
        m
    } else {
        Message {
            body: Some(trimmed.to_owned()).filter(|b| !b.is_empty()),
            format: "text",
            ..Message::default()
        }
    };
    // ntfy-style headers fill in what the body didn't say.
    if m.title.is_none() {
        m.title = header(headers, &["title", "x-title", "t"]).map(str::to_owned);
    }
    if m.url.is_none() {
        m.url = header(headers, &["click", "x-click"])
            .filter(|u| is_web_url(u))
            .map(str::to_owned);
    }
    if m.priority.is_none() {
        m.priority = header(headers, &["priority", "x-priority", "prio"])
            .and_then(|p| priority_of(Some(&Value::String(p.to_owned()))));
    }
    if m.tags.is_empty()
        && let Some(t) = header(headers, &["tags", "x-tags", "tag", "ta"])
    {
        m.tags = tags_of(Some(&Value::String(t.to_owned())));
    }
    if header(headers, &["markdown", "x-markdown", "md"])
        .is_some_and(|v| matches!(v, "1" | "yes" | "true"))
    {
        m.markdown = true;
    }
    if m.title.is_none() && m.body.is_none() && m.raw.is_none() {
        return Err(EventError::invalid("the body is empty"));
    }
    Ok(m)
}

/// The post for a message. `guid` makes it unique (the API passes a
/// counter and the time).
pub fn item(m: &Message, guid: String, now: DateTime<Utc>) -> EventItem {
    let body_first_line = m
        .body
        .as_deref()
        .and_then(|b| b.lines().find(|l| !l.trim().is_empty()))
        .map(str::trim);
    let title = m
        .title
        .clone()
        .or_else(|| body_first_line.map(|l| truncate(l, 120)))
        .unwrap_or_else(|| "Webhook".into());
    let title = truncate(title.trim(), 200);
    let mut html = String::new();
    if let Some(b) = &m.body {
        // A body that is just the title isn't repeated.
        if Some(b.trim()) != Some(title.as_str()) {
            html.push_str(&if m.markdown {
                html::markdown(&truncate(b, 30_000))
            } else {
                html::paragraphs(&truncate(b, 30_000))
            });
        }
    }
    if let Some(raw) = &m.raw {
        html.push_str(&format!("<pre><code>{}</code></pre>", esc(raw)));
    }
    if !m.facts.is_empty() {
        let rows: Vec<(&str, String)> = m.facts.iter().map(|(k, v)| (k.as_str(), esc(v))).collect();
        html.push_str(&html::facts(&rows));
    }
    if let Some(u) = &m.url {
        html.push_str(&format!("<p>{}</p>", link(u, "Open")));
    }
    EventItem {
        guid,
        item_type: "webhook".into(),
        title,
        html,
        url: m.url.clone().unwrap_or_default(),
        data: json!({
            "format": m.format,
            "priority": m.priority,
            "tags": m.tags,
            "alarm": m.alarm,
            "url": m.url,
            "received_at": now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        }),
        published: now,
        notable: m.alarm || m.priority.is_some_and(|p| p >= 4),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn plain_text_with_ntfy_headers() {
        let m = parse(
            &h(&[
                ("content-type", "text/plain"),
                ("title", "Backup done"),
                ("priority", "high"),
                ("tags", "white_check_mark,backup"),
            ]),
            b"Took 4 minutes",
        )
        .unwrap();
        assert_eq!(m.title.as_deref(), Some("Backup done"));
        assert_eq!(m.priority, Some(4));
        assert_eq!(m.tags, ["white_check_mark", "backup"]);
        let i = item(&m, "hook:1".into(), Utc::now());
        assert!(i.notable);
        assert!(i.html.contains("Took 4 minutes"));
    }

    #[test]
    fn escapes_everything() {
        let m = parse(&h(&[("content-type", "application/json")]), br#"{"title":"<img src=x onerror=alert(1)>","message":"<script>x</script>","url":"javascript:alert(1)"}"#).unwrap();
        let i = item(&m, "g".into(), Utc::now());
        assert!(!i.html.contains("<script"));
        assert!(!i.html.contains("javascript:"));
        assert!(i.url.is_empty());
    }

    #[test]
    fn form_and_raw_json() {
        let m = parse(
            &h(&[("content-type", "application/x-www-form-urlencoded")]),
            b"title=Door&message=Front+door+opened",
        )
        .unwrap();
        assert_eq!(
            (m.title.as_deref(), m.body.as_deref(), m.format),
            (Some("Door"), Some("Front door opened"), "form")
        );
        let m = parse(
            &h(&[("content-type", "application/json")]),
            br#"{"temperature": 21.5, "room": "office"}"#,
        )
        .unwrap();
        assert!(m.raw.as_deref().unwrap().contains("temperature"));
        assert!(parse(&h(&[("content-type", "application/json")]), b"{nope").is_err());
        assert!(parse(&h(&[]), b"   ").is_err());
    }
}
