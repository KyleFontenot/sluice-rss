# Newsletters by email (Cloudflare Email Worker)

Paid Substack posts (and Buttondown, Ghost, Beehiiv... issues) arrive in
full only by email; their RSS feeds stop at the paywall. This worker lets
Sluice receive them: Cloudflare Email Routing hands every message sent to
your newsletter address to the worker, which POSTs the raw message to
Sluice's `POST /api/v1/inbound/email`. Each sender becomes a newsletter
channel in Sluice; "confirm your subscription" and sign-in mails go to a
notice list in Tailrace's Settings instead of your Feeds.

```
newsletter ──mail──▶ news@example.com ──Email Routing──▶ this worker ──HTTPS──▶ Sluice
```

You need: a domain whose DNS is on Cloudflare, Sluice reachable at a
public HTTPS address (e.g. through a Cloudflare Tunnel, see
[../README.md](../README.md)), and `SLUICE_BASE_URL` set to that address.

## 1. Get the inbound secret

In Tailrace: **Settings > Newsletters > Set up**. Copy the secret (it
starts with `sli_` and is shown once; "Set up" again makes a new one and the
old one stops working). Without the app:

```sh
curl -X POST -H "Authorization: Bearer $SLUICE_TOKEN" https://sluice.example.com/api/v1/newsletters/secret
```

## 2. Turn on Email Routing for the domain

Cloudflare dashboard > **Compute > Email Service > Email Routing**
(older dashboards: the domain > **Email > Email Routing**) > **Onboard
Domain** / **Get started**, pick the domain, and let Cloudflare add its
records: MX `route1/2/3.mx.cloudflare.net`, an SPF TXT
(`v=spf1 include:_spf.mx.cloudflare.net ~all`) and a DKIM TXT.

The domain can't receive mail elsewhere at the same time: onboarding stops
if it already has other MX records. Use a subdomain (e.g.
`news.example.com`) if your main domain's mail lives elsewhere.

## 3. Create the worker

Either way, the worker is called `sluice-newsletters` below.

**With wrangler** (Node.js installed):

```sh
cd deploy/cloudflare-email-worker
npx wrangler login
npx wrangler deploy
npx wrangler secret put SLUICE_URL              # https://sluice.example.com (no trailing slash)
npx wrangler secret put SLUICE_INBOUND_SECRET   # the sli_... secret
```

**In the dashboard:** **Compute > Workers & Pages > Create > Start with
Hello World**, name it `sluice-newsletters`, **Deploy**, then **Edit code**:
replace everything with [worker.js](worker.js) and **Deploy** again. Then the
worker's **Settings > Variables and Secrets > Add**: type **Secret**,
`SLUICE_URL` = your Sluice address; again for `SLUICE_INBOUND_SECRET`.

Optional: a variable `FALLBACK_ADDRESS` with one of your verified Email
Routing destination addresses. Messages Sluice can't take are forwarded
there instead of bounced or retried.

## 4. Route the address to the worker

Email Routing > **Routing rules** > **Create address** (custom address):
`news@example.com`, action **Send to a Worker**, destination
`sluice-newsletters`, **Save**.

A tag per newsletter (`news+platformer@example.com`) helps you see which
address a sender has: turn on **Settings > Subaddressing** in Email
Routing, and every `news+anything@` reaches the `news@` rule. (Sluice maps
mail to you by the secret, and to channels by sender; the address is only
shown in Settings.) A **catch-all** rule sending everything to the worker
works too, but then any spam to your domain lands in Sluice.

## 5. Point newsletters at the address

- **Substack:** substack.com > your avatar > **Settings > Account > Email**
  changes the address for all your subscriptions (paid ones included).
  If you'd rather keep your main address on Substack, subscribe a second
  Substack account with the newsletter address, or forward from your mail
  provider (a filter on `from:substack.com` forwarding to `news@example.com`).
- **Others:** subscribe with the newsletter address, or change your email in
  the newsletter's "Manage subscription" page.

The first email from a sender creates its channel, in the Feed called
"Newsletters" if you have one, else your first Feed. Confirmation and
sign-in mails show up under Settings > Newsletters > Recent notices: open
one and click its link to confirm.

## What the worker does with errors

| Sluice answers | The sender gets |
|---|---|
| 2xx | nothing: delivered |
| 401 (wrong secret), 413 (over 10 MB), 400/415/422 | a bounce ("Newsletter inbox refused the message (401)") |
| 429, 5xx, unreachable | a temporary failure; the sending server retries later |

With `FALLBACK_ADDRESS` set, every failure forwards the message there
instead. The worker's logs (dashboard > the worker > **Logs**) show what
Sluice answered.

## Testing without Cloudflare

```sh
curl -X POST https://sluice.example.com/api/v1/inbound/email \
  -H "Authorization: Bearer sli_..." -H "Content-Type: message/rfc822" \
  -H "X-Sluice-Recipient: news@example.com" --data-binary @some-newsletter.eml
```

`npx wrangler dev` also runs the worker locally; POST a raw message to
`http://localhost:8787/cdn-cgi/local/email?from=a@example.com&to=news@example.com`.

## Limits

Email Routing takes messages up to 25 MiB; Sluice takes up to 10 MB and 300
messages per user per hour. Ten wrong secrets from one address within 15
minutes block that address for 15 minutes.
