# Deploying Sluice with Podman Quadlet

Sluice runs as a rootless Podman container managed by a systemd **user**
service. A second container runs the Cloudflare Tunnel that publishes it at
`https://sluice.kylefontenot.com`.

| File | Becomes | Purpose |
|---|---|---|
| `quadlet/sluice.container` | `sluice.service` | The server, published on `127.0.0.1:8090` only |
| `quadlet/sluice-data.volume` | `sluice-data-volume.service` | Named volume `sluice-data` holding the SQLite database |
| `quadlet/sluice-tunnel.container` | `sluice-tunnel.service` | `cloudflared`, forwarding the public hostname to Sluice |
| `sluice.env.example` | `~/.config/sluice/sluice.env` | Server settings |
| `tunnel.env.example` | `~/.config/sluice/tunnel.env` | Tunnel token (mode 600) |

## First install

From the repo root:

```sh
make image      # build localhost/sluice-rss:latest
make install    # copy units to ~/.config/containers/systemd and example config to ~/.config/sluice
make start      # start Sluice; the tunnel starts once tunnel.env has a token
curl http://127.0.0.1:8090/healthz
```

Create your account, either by setting `SLUICE_ADMIN_USERNAME` and
`SLUICE_ADMIN_PASSWORD` in `sluice.env` before the first start (then remove
them), or afterwards with:

```sh
podman exec -i sluice /sluice user create kyle --admin   # then type the password
```

Other account commands: `sluice user password <name>` (also signs out every
device), `sluice token create <name> "<app>"`, `sluice token list <name>`,
`sluice token revoke <name> <id>`. Connecting reader apps is covered in
[docs/API.md](../docs/API.md).

Lingering must be on for the services to run without a login session
(`loginctl enable-linger $USER`; already enabled on this machine).

## Cloudflare Tunnel

1. In Cloudflare Zero Trust, create a tunnel (Networks > Tunnels), choosing the Docker connector.
2. Add a public hostname: `sluice.kylefontenot.com` to service `http://host.containers.internal:8090`.
3. Copy the token into `~/.config/sluice/tunnel.env` as `TUNNEL_TOKEN=...`, then `make start`.

## Networking

Both containers use pasta with `--map-host-loopback,169.254.1.2`. That makes
`host.containers.internal` inside the container reach the host's
`127.0.0.1`, which is how:

- the tunnel reaches Sluice's localhost-only port (`host.containers.internal:8090`), and
- Sluice will reach llama-swap, which listens only on `127.0.0.1:8012`
  (`http://host.containers.internal:8012/v1`).

Both were tested on this machine on 2026-12-21. Note this also gives the
containers access to every other localhost-only service on the host.

Host port 8080 is already used by the OpenWebUI pod, hence 8090.

## Updating

```sh
make update     # rebuild the image, then `podman auto-update` restarts Sluice on it
```

Once releases are published to GHCR, switch `sluice.container` to
`Image=ghcr.io/kylefontenot/sluice-rss:latest` with `AutoUpdate=registry`, and enable
`podman-auto-update.timer` for unattended updates.

## Backups

The database is in the `sluice-data` volume. A consistent copy while running:

```sh
podman unshare sqlite3 "$(podman volume inspect sluice-data --format '{{.Mountpoint}}')/sluice.db" ".backup '/path/to/sluice-backup.db'"
```
