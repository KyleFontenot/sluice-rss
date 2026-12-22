//! OPML import and export.

use opml::{Head, OPML, Outline};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpmlFeed {
    pub feed_url: String,
    pub title: Option<String>,
    pub site_url: Option<String>,
    /// The folder the outline sits in (a Sluice Feed).
    pub folder: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid OPML: {0}")]
pub struct OpmlError(String);

/// Flattens an OPML document into feeds. A feed's folder is the nearest
/// enclosing outline without a feed URL (nesting deeper than one level is
/// flattened onto that nearest folder). The same feed may appear in several
/// folders.
pub fn parse(text: &str) -> Result<Vec<OpmlFeed>, OpmlError> {
    let doc = OPML::from_str(text).map_err(|e| OpmlError(e.to_string()))?;
    let mut out = Vec::new();
    for outline in &doc.body.outlines {
        walk(outline, None, &mut out);
    }
    Ok(out)
}

fn walk(outline: &Outline, folder: Option<&str>, out: &mut Vec<OpmlFeed>) {
    let label = outline
        .title
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or(&outline.text)
        .trim();
    match outline
        .xml_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        Some(url) => out.push(OpmlFeed {
            feed_url: url.to_owned(),
            title: (!label.is_empty()).then(|| label.to_owned()),
            site_url: outline.html_url.clone().filter(|u| !u.trim().is_empty()),
            folder: folder.map(str::to_owned),
        }),
        None => {
            let folder = if label.is_empty() {
                folder
            } else {
                Some(label)
            };
            for child in &outline.outlines {
                walk(child, folder, out);
            }
        }
    }
}

/// Builds an OPML document. Feeds without a folder go at the top level; a
/// feed listed with several folders appears in each.
pub fn export(feeds: &[OpmlFeed]) -> String {
    let mut doc = OPML {
        head: Some(Head {
            title: Some("Sluice subscriptions".into()),
            date_created: Some(chrono::Utc::now().to_rfc2822()),
            ..Head::default()
        }),
        ..OPML::default()
    };
    let outline_for = |f: &OpmlFeed| Outline {
        text: f.title.clone().unwrap_or_else(|| f.feed_url.clone()),
        title: f.title.clone(),
        r#type: Some("rss".into()),
        xml_url: Some(f.feed_url.clone()),
        html_url: f.site_url.clone(),
        ..Outline::default()
    };

    let mut folders: Vec<(String, Vec<Outline>)> = Vec::new();
    for f in feeds {
        match &f.folder {
            None => doc.body.outlines.push(outline_for(f)),
            Some(cat) => match folders.iter_mut().find(|(name, _)| name == cat) {
                Some((_, list)) => list.push(outline_for(f)),
                None => folders.push((cat.clone(), vec![outline_for(f)])),
            },
        }
    }
    for (name, outlines) in folders {
        doc.body.outlines.push(Outline {
            text: name.clone(),
            title: Some(name),
            outlines,
            ..Outline::default()
        });
    }
    doc.to_string().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let feeds = vec![
            OpmlFeed {
                feed_url: "https://a.example/feed".into(),
                title: Some("A".into()),
                site_url: None,
                folder: None,
            },
            OpmlFeed {
                feed_url: "https://b.example/rss".into(),
                title: Some("B & B".into()),
                site_url: Some("https://b.example".into()),
                folder: Some("Tech".into()),
            },
        ];
        let text = export(&feeds);
        assert!(text.contains("Sluice subscriptions"));
        assert_eq!(parse(&text).unwrap(), feeds);
    }

    #[test]
    fn nested_and_text_only_outlines() {
        let text = r#"<?xml version="1.0"?><opml version="1.0"><head/><body>
            <outline text="News"><outline text="Deep"><outline text="X" xmlUrl="https://x.example/f"/></outline></outline>
            <outline text="Y" type="rss" xmlUrl=" https://y.example/f "/>
        </body></opml>"#;
        let feeds = parse(text).unwrap();
        assert_eq!(feeds[0].folder.as_deref(), Some("Deep"));
        assert_eq!(
            (feeds[1].feed_url.as_str(), feeds[1].folder.as_deref()),
            ("https://y.example/f", None)
        );
        assert!(parse("not xml").is_err());
    }
}
