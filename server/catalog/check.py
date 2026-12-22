#!/usr/bin/env python3
"""Verify the bundled feed catalog.

Usage:
    check.py feeds.json            report failures (exit 1 if any) and redirects
    check.py feeds.json --update   also rewrite posts_per_week in place

Stdlib only, so it runs anywhere CI has Python 3.
"""

import concurrent.futures
import datetime as dt
import email.utils
import json
import sys
import threading
import time
import urllib.parse
import urllib.error
import urllib.request
import xml.etree.ElementTree as ET

USER_AGENT = "Sluice/0.1 (+https://github.com/KyleFontenot/sluice-rss)"
TIMEOUT = 20
MAX_WORKERS = 6
RETRY_DELAY = 2.0
PER_HOST = 2  # max concurrent requests to any one host

_host_locks = {}
_host_locks_guard = threading.Lock()


def host_slot(url):
    host = urllib.parse.urlsplit(url).hostname or ""
    with _host_locks_guard:
        return _host_locks.setdefault(host, threading.BoundedSemaphore(PER_HOST))


class FeedError(Exception):
    pass


def fetch(url):
    """Return (final_url, body). Retries with backoff (2, 4, 8 s) on 5xx/429/network error."""
    req = urllib.request.Request(
        url,
        headers={
            "User-Agent": USER_AGENT,
            "Accept": "application/rss+xml, application/atom+xml, application/feed+json, "
            "application/xml;q=0.9, text/xml;q=0.9, */*;q=0.8",
        },
    )
    last = None
    for attempt in range(4):
        if attempt:
            time.sleep(RETRY_DELAY * 2 ** (attempt - 1))
        try:
            with urllib.request.urlopen(req, timeout=TIMEOUT) as resp:
                return resp.geturl(), resp.read()
        except urllib.error.HTTPError as e:
            last = FeedError(f"HTTP {e.code}")
            if e.code != 429 and e.code < 500:
                break
        except Exception as e:  # network errors, timeouts, TLS
            last = FeedError(f"network: {getattr(e, 'reason', e)}")
    raise last


def local(tag):
    return tag.rsplit("}", 1)[-1] if isinstance(tag, str) else ""


def parse_date(text):
    if not text:
        return None
    text = text.strip()
    try:
        d = email.utils.parsedate_to_datetime(text)
    except (TypeError, ValueError, IndexError):
        d = None
    if d is None:
        t = text.replace("Z", "+00:00")
        if len(t) == 10:
            t += "T00:00:00+00:00"
        try:
            d = dt.datetime.fromisoformat(t)
        except ValueError:
            return None
    if d.tzinfo is None:
        d = d.replace(tzinfo=dt.timezone.utc)
    return d


def item_dates(body):
    """Return (kind, item_count, [datetimes]) or raise FeedError."""
    stripped = body.lstrip()
    if stripped.startswith(b"\xef\xbb\xbf"):
        stripped = stripped[3:].lstrip()
    if stripped[:1] in (b"{", b"["):
        try:
            data = json.loads(stripped)
        except ValueError as e:
            raise FeedError(f"bad JSON: {e}")
        if not isinstance(data, dict) or "jsonfeed.org" not in str(data.get("version", "")):
            raise FeedError("JSON but not JSON Feed")
        items = data.get("items") or []
        dates = [parse_date(i.get("date_published") or i.get("date_modified")) for i in items]
        return "json", len(items), [d for d in dates if d]
    try:
        root = ET.fromstring(stripped)
    except ET.ParseError as e:
        raise FeedError(f"not XML: {e}")
    name = local(root.tag)
    if name == "rss" or name == "RDF":
        items = [el for el in root.iter() if local(el.tag) == "item"]
        date_tags = ("pubDate", "date", "published", "updated")
        kind = "rss"
    elif name == "feed":
        items = [el for el in root if local(el.tag) == "entry"]
        date_tags = ("published", "updated")
        kind = "atom"
    else:
        raise FeedError(f"unknown root <{name}>")
    dates = []
    for it in items:
        found = {local(c.tag): c.text for c in it}
        for t in date_tags:
            d = parse_date(found.get(t))
            if d:
                dates.append(d)
                break
    return kind, len(items), dates


def posts_per_week(dates, now=None):
    now = now or dt.datetime.now(dt.timezone.utc)
    dates = [d for d in dates if d <= now + dt.timedelta(days=1)]
    if not dates:
        return 0.0
    recent = [d for d in dates if d >= now - dt.timedelta(days=28)]
    if len(recent) >= 2:
        return round(len(recent) / 4, 1)
    span_weeks = max((max(dates) - min(dates)).total_seconds() / (7 * 86400), 1.0)
    return round(len(dates) / span_weeks, 1)


def check(feed):
    url = feed["feed_url"]
    try:
        with host_slot(url):
            final, body = fetch(url)
        kind, count, dates = item_dates(body)
        if count == 0:
            raise FeedError("no items")
        return {
            "url": url,
            "ok": True,
            "final": final,
            "kind": kind,
            "items": count,
            "ppw": posts_per_week(dates),
            "latest": max(dates).date().isoformat() if dates else None,
        }
    except FeedError as e:
        return {"url": url, "ok": False, "error": str(e)}


def main(argv):
    args = [a for a in argv[1:] if not a.startswith("--")]
    update = "--update" in argv
    if len(args) != 1:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    path = args[0]
    with open(path, encoding="utf-8") as f:
        catalog = json.load(f)
    feeds = catalog["feeds"]

    # Per-host semaphores in check() keep any single host from getting a burst.
    with concurrent.futures.ThreadPoolExecutor(MAX_WORKERS) as pool:
        results = list(pool.map(check, feeds))

    failures = 0
    for feed, r in zip(feeds, results):
        if not r["ok"]:
            # YouTube's feed endpoint answers 5xx at random; that's not a dead feed.
            flaky = "youtube.com" in r["url"] and r["error"] in ("HTTP 429",) + tuple(f"HTTP {c}" for c in range(500, 600))
            if flaky:
                print(f"FLAKY {feed['title']}: {r['error']}  <{r['url']}>")
                continue
            # Bot walls answer data-centre addresses (like CI runners) with 401/403
            # or an empty body while serving home connections normally.
            blocked = r["error"] in ("HTTP 401", "HTTP 403") or "line 1, column 0" in r["error"]
            if blocked:
                print(f"BLOCKED {feed['title']}: {r['error']}  <{r['url']}>")
                continue
            failures += 1
            print(f"FAIL  {feed['title']}: {r['error']}  <{r['url']}>")
            continue
        if r["final"] != r["url"]:
            print(f"MOVED {feed['title']}: {r['url']} -> {r['final']}")
        if update:
            feed["posts_per_week"] = r["ppw"]

    if update:
        with open(path, "w", encoding="utf-8") as f:
            json.dump(catalog, f, indent=2, ensure_ascii=False)
            f.write("\n")

    print(f"{len(feeds) - failures}/{len(feeds)} feeds OK" + (" (posts_per_week updated)" if update else ""))
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
