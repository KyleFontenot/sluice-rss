# Sluice

**Sluice** is a self-hosted feed server: it collects RSS, Atom and JSON feeds
like Miniflux does, then curates them with rules, full-text extraction,
optional AI triage and digests (bring your own OpenAI-compatible LLM),
per-feed delivery budgets and automatic cleanup. It also speaks the Miniflux
and Google Reader APIs, so existing reader apps work with it.

**Tailrace** is the iOS app built for it. It lives in its own repository
(`tailrace`) under a separate license.

Status: phase 0 (scaffold). The server starts, migrates its database and
answers `/healthz`; nothing else yet. See [docs/PLAN.md](docs/PLAN.md).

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
