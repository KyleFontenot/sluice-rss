# Sluice

**Sluice** is a self-hosted feed server: it collects RSS, Atom and JSON feeds
like Miniflux does, then curates them with rules, full-text extraction,
optional AI triage and digests (bring your own OpenAI-compatible LLM),
per-feed delivery budgets and automatic cleanup. It also speaks the Miniflux
and Google Reader APIs, so existing reader apps work with it.

**Tailrace** is the reader app built for it. It lives in its own repository
(`tailrace`) under a separate license.

It keeps a reading list (save for later, including any web page by
address), merges the same story from different feeds, applies your rules
(mute to a Filtered bin, star, boost, fetch full text), extracts full
articles from teaser feeds, cleans up old entries by policy, and ships a
verified catalog of feeds by topic. With an LLM endpoint configured it also
hides ads and filler, summarises articles, and writes digests of your feeds
or of Hacker News. See [docs/API.md](docs/API.md) and [docs/PLAN.md](docs/PLAN.md).

## Install

With Podman as a systemd user service (Quadlet):

```sh
git clone https://github.com/KyleFontenot/sluice-rss && cd sluice-rss
mkdir -p ~/.config/containers/systemd ~/.config/sluice
cp deploy/quadlet/sluice.container deploy/quadlet/sluice-data.volume ~/.config/containers/systemd/
install -m 600 deploy/sluice.env.example ~/.config/sluice/sluice.env
$EDITOR ~/.config/sluice/sluice.env     # set the first account's name and password
systemctl --user daemon-reload && systemctl --user start sluice
curl http://127.0.0.1:8090/healthz
```

Or with Docker Compose: `cd deploy && cp sluice.env.example sluice.env`,
edit it, then `docker compose up -d`. Ports, HTTPS, tunnels, accounts,
updates and backups: [deploy/README.md](deploy/README.md).

Then point a reader at `http://127.0.0.1:8090`: Tailrace, or any Miniflux
or Google Reader client ([docs/API.md](docs/API.md#connecting-existing-apps)).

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
