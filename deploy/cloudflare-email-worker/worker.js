// Sluice newsletter inbox: a Cloudflare Email Worker.
//
// Cloudflare Email Routing hands every message sent to your newsletter
// address (e.g. news@example.com) to this worker, which POSTs the raw
// message to Sluice. Sluice files it under the sender's newsletter channel.
//
// Settings (Worker secrets / variables):
//   SLUICE_URL             Sluice's public address, e.g. https://sluice.example.com
//   SLUICE_INBOUND_SECRET  the inbound secret from Tailrace (Settings > Newsletters)
//   FALLBACK_ADDRESS       optional: a verified Email Routing destination
//                          address that gets the message when Sluice can't
//
// When Sluice refuses a message (wrong secret, too large, not an email) it
// is bounced with a short reason, so nothing is lost silently. When Sluice
// can't be reached or is busy, the worker fails with a temporary error and
// the sending server tries again later. With FALLBACK_ADDRESS set, both
// cases forward the message there instead.

// Sluice accepts messages up to 10 MB (Email Routing allows 25 MiB).
const MAX_BYTES = 10 * 1024 * 1024;

export default {
  async email(message, env, ctx) {
    const base = (env.SLUICE_URL || "").trim().replace(/\/+$/, "");
    const secret = (env.SLUICE_INBOUND_SECRET || "").trim();
    if (!base || !secret) {
      return refuse(message, env, "Newsletter inbox is not set up", true);
    }
    if (message.rawSize > MAX_BYTES) {
      return refuse(message, env, "Message too large for the newsletter inbox", false);
    }

    // message.raw is a one-shot stream; buffering it gives Sluice a
    // Content-Length (25 MiB at most, fine in memory).
    const raw = await new Response(message.raw).arrayBuffer();

    let response;
    try {
      response = await fetch(`${base}/api/v1/inbound/email`, {
        method: "POST",
        headers: {
          "Content-Type": "message/rfc822",
          Authorization: `Bearer ${secret}`,
          "X-Sluice-Recipient": message.to,
        },
        body: raw,
      });
    } catch (err) {
      console.error("Sluice unreachable", err);
      return refuse(message, env, "Newsletter inbox unreachable", true);
    }

    if (response.ok) {
      return;
    }
    const detail = (await response.text().catch(() => "")).slice(0, 200);
    console.error(`Sluice answered ${response.status}: ${detail}`);
    // Busy or down: worth trying again. Anything else won't get better.
    const temporary = response.status === 429 || response.status >= 500;
    return refuse(
      message,
      env,
      `Newsletter inbox refused the message (${response.status})`,
      temporary,
    );
  },
};

// Forwards to FALLBACK_ADDRESS when set; otherwise bounces the message
// (permanent) or fails so the sender retries (temporary).
async function refuse(message, env, reason, temporary) {
  const fallback = (env.FALLBACK_ADDRESS || "").trim();
  if (fallback) {
    try {
      await message.forward(fallback);
      return;
    } catch (err) {
      console.error("Forward to FALLBACK_ADDRESS failed", err);
    }
  }
  if (temporary) {
    // An exception makes Email Routing answer with a temporary error.
    throw new Error(reason);
  }
  message.setReject(reason);
}
