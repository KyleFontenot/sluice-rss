# Sluice

**Sluice** is a self-hosted feed server: it collects RSS, Atom and JSON feeds
like Miniflux does, then curates them with rules, full-text extraction,
optional AI triage and digests (bring your own OpenAI-compatible LLM),
per-feed delivery budgets and automatic cleanup. It also speaks the Miniflux
and Google Reader APIs, so existing reader apps work with it.

**Tailrace** is the iOS app built for it. It lives in its own repository
(`tailrace`) under a separate license.

Status: phases 1 and 2 done. Sluice subscribes to feeds (or finds them from
a web page address), keeps them fresh in the background, imports and exports
OPML, and serves its native API plus Miniflux- and Google Reader-compatible
APIs, so existing reader apps already work with it. Curation (rules,
full-text, AI triage, budgets) comes next. See [docs/PLAN.md](docs/PLAN.md)
and [docs/API.md](docs/API.md).

| Path | What |
|---|---|
| `server/` | Rust workspace; the binary is `sluice` |
| `deploy/` | Podman Quadlet units, example config, deployment notes |
| `docs/` | Plan and design notes |

## Develop

```sh
make check   # fmt, clippy, tests
make run     # server on http://127.0.0.1:8090, data in server/.data
make image   # container image localhost/sluice-rss:latest
```

Deployment: [deploy/README.md](deploy/README.md).

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT](LICENSE-MIT), at your option. Contributions are accepted under the same
terms.
