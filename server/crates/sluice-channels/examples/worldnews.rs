//! Fetches the World News channel's default outlets live and prints the
//! stories clustering forms, most important first.
//!
//! ```text
//! cargo run -p sluice-channels --example worldnews [-- --save articles.json | --load articles.json]
//! ```

use sluice_channels::worldnews::{self, WorldnewsConfig, cluster};
use sluice_channels::{ChannelConfig, ChannelSpec, FetchState};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let now = chrono::Utc::now().timestamp();
    let config = WorldnewsConfig::default();
    let articles: Vec<cluster::Article> = if let Some(i) = args.iter().position(|a| a == "--load") {
        serde_json::from_str(&std::fs::read_to_string(&args[i + 1]).unwrap()).unwrap()
    } else {
        let spec = ChannelSpec::new(ChannelConfig::Worldnews(config.clone()));
        let http = sluice_channels::default_client();
        let out = sluice_channels::fetch(&spec, &http, &FetchState::default())
            .await
            .expect("fetch");
        if let Some(note) = &out.note {
            eprintln!("note: {note}");
        }
        out.posts
            .iter()
            .filter_map(|p| worldnews::article_of(p, now))
            .collect()
    };
    if let Some(i) = args.iter().position(|a| a == "--save") {
        std::fs::write(
            &args[i + 1],
            serde_json::to_string_pretty(&articles).unwrap(),
        )
        .unwrap();
    }
    let now = args
        .iter()
        .position(|a| a == "--now")
        .map_or(now, |i| args[i + 1].parse().unwrap());
    eprintln!("{} articles", articles.len());
    let mut c = cluster::Clusterer::new(Vec::new(), &articles);
    c.run(articles);
    let merged = c.merge_similar();
    eprintln!("{} merges", merged.len());
    let mut stories: Vec<(f64, usize)> = c
        .clusters
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.members.is_empty())
        .map(|(i, s)| {
            (
                cluster::importance(&cluster::stats(&s.members, "us"), now),
                i,
            )
        })
        .collect();
    stories.sort_by(|a, b| b.0.total_cmp(&a.0));
    let multi = c
        .clusters
        .iter()
        .filter(|s| cluster::stats(&s.members, "us").outlets >= 2)
        .count();
    eprintln!("{} stories, {} with 2+ outlets", c.clusters.len(), multi);
    for (imp, i) in stories.iter().take(40) {
        let s = &c.clusters[*i];
        let st = cluster::stats(&s.members, "us");
        if st.outlets < 2 {
            continue;
        }
        let lead = c.lead(*i);
        println!(
            "\n[{imp:.1}] {} outlets, velocity {}, prominence {} — {}",
            st.outlets,
            st.velocity,
            cluster::prominence(&st, config.min_outlets_for_top, now),
            s.members[lead].title
        );
        for m in &s.members {
            println!("    {:10} {}", m.outlet, m.title);
        }
    }
}
