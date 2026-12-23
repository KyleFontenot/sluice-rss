# Deploying Sluice

Sluice is one container with one volume. Images for `linux/amd64` and
`linux/arm64` are published at `ghcr.io/kylefontenot/sluice-rss` (`latest`,
and a tag per release).

| File | Purpose |
|---|---|
| `quadlet/sluice.container` | Podman Quadlet unit: Sluice as a rootless systemd user service |
| `quadlet/sluice-data.volume` | The `sluice-data` volume holding the SQLite database |
| `quadlet/sluice-tunnel.container` | Optional: Cloudflare Tunnel in front of Sluice |
| `compose.yaml` | The same for Docker Compose or Podman Compose |
| `sluice.env.example` | Settings, all optional apart from the first account |

## With Podman Quadlet (systemd user service)

Needs Podman 4.4 or newer. From a clone of this repository:

```sh
mkdir -p ~/.config/containers/systemd ~/.config/sluice
cp deploy/quadlet/sluice.container deploy/quadlet/sluice-data.volume ~/.config/containers/systemd/
install -m 600 deploy/sluice.env.example ~/.config/sluice/sluice.env
$EDITOR ~/.config/sluice/sluice.env     # at least SLUICE_ADMIN_USERNAME and SLUICE_ADMIN_PASSWORD
systemctl --user daemon-reload
systemctl --user start sluice
curl http://127.0.0.1:8090/healthz
```

The first start pulls the image, creates the account from the env file and
starts fetching. Then remove the two `SLUICE_ADMIN_*` lines from the env file.
To keep Sluice running without a login session:
`loginctl enable-linger $USER`.

Sluice listens on `127.0.0.1:8090` only. To use another port, change
`PublishPort=` in `~/.config/containers/systemd/sluice.container`, then
`systemctl --user daemon-reload && systemctl --user restart sluice`.

Updates: `podman auto-update` pulls a newer `latest` and restarts Sluice;
`systemctl --user enable --now podman-auto-update.timer` does that daily.

Logs: `journalctl --user -u sluice -f`.

## With Docker Compose

```sh
cd deploy
cp sluice.env.example sluice.env && chmod 600 sluice.env
$EDITOR sluice.env
docker compose up -d
curl http://127.0.0.1:8090/healthz
```

## Reaching it from other devices

Sluice serves plain HTTP. Put HTTPS in front of it before using it over
the internet: a reverse proxy (Caddy, nginx, Traefik), Tailscale, or a
Cloudflare Tunnel. Set `SLUICE_BASE_URL` to the public address, and
`SLUICE_TRUST_PROXY=true` so login rate limiting sees real client addresses.

Cloudflare Tunnel without installing anything else:

1. In Cloudflare Zero Trust, create a tunnel (Networks > Tunnels), Docker connector.
2. Add a public hostname pointing at `http://host.containers.internal:8090`.
3. `cp deploy/quadlet/sluice-tunnel.container ~/.config/containers/systemd/`, put
   the token in `~/.config/sluice/tunnel.env` as `TUNNEL_TOKEN=...` (chmod
   600), then `systemctl --user daemon-reload && systemctl --user start sluice-tunnel`.

If `cloudflared` already runs on the host, point the hostname at
`http://127.0.0.1:8090` instead and skip the tunnel container.

## Newsletters by email

Sluice can receive newsletters by email, so paid Substack posts (and any
other newsletter) arrive in full: Cloudflare Email Routing hands mail sent
to an address on your domain to a small Email Worker, which POSTs it to
Sluice. Needs `SLUICE_BASE_URL` and a public HTTPS address (the tunnel
above). Setup, step by step: [cloudflare-email-worker/README.md](cloudflare-email-worker/README.md);
Tailrace shows the same steps with your address filled in (Settings >
Newsletters).

## Accounts

```sh
podman exec -it sluice /sluice user create alice          # add --admin for an admin
podman exec -it sluice /sluice user password alice        # also signs out every device
podman exec -it sluice /sluice token create alice "Reeder"
```

`token list` and `token revoke` manage app tokens. Connecting reader apps is
covered in [docs/API.md](../docs/API.md).

## AI features

Optional. Set `SLUICE_AI_BASE_URL` (any OpenAI-compatible endpoint) and
`SLUICE_AI_MODEL` in the env file, or set them per user from the app. The
Quadlet unit maps the host's loopback to `host.containers.internal`, so a
model server listening only on the host's `127.0.0.1:8012` is
`http://host.containers.internal:8012/v1`. This also lets the container reach
every other localhost-only service on the host; remove the `Network=` line
if you don't want that and don't need a local model. Only the AI endpoint
uses that access: feeds, pages, icons and other user-chosen addresses that
point inside the server's network are refused (and a regular user's own AI
endpoint too; the server default and admins' are trusted). See
`SLUICE_FETCH_ALLOWLIST` in `sluice.env.example` for exceptions.

## Backups

Everything is in the `sluice-data` volume. A consistent copy while running:

```sh
podman unshare sqlite3 "$(podman volume inspect sluice-data --format '{{.Mountpoint}}')/sluice.db" ".backup '/path/to/sluice-backup.db'"
```

## Building the image yourself

`make image` builds `localhost/sluice-rss:latest`. Point `Image=` at it and
use `AutoUpdate=local`, then `make update` rebuilds and restarts.
