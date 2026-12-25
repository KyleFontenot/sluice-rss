#!/usr/bin/env python3
"""Verify the Discover catalog.

Usage:
    check_discover.py discover.json            validate structure, check every source
                                               online, report failures (exit 1 if any)
    check_discover.py discover.json --update   also rewrite posts_per_week in place
    check_discover.py discover.json --offline  structure checks only, no network
    check_discover.py discover.json --only=ID,ID   check just these sources online

Every source gets exactly one GET (Bluesky custom feeds given by handle get one
extra handle lookup). At most 3 requests run at once and never more than one per
host; 429/5xx are retried at most twice with backoff. Stdlib only.
"""

import concurrent.futures
import datetime as dt
import email.utils
import json
import re
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET

USER_AGENT = "Sluice/0.2 (+https://github.com/KyleFontenot/sluice-rss)"
TIMEOUT = 20
MAX_WORKERS = 3
PER_HOST = 1
RETRIES = 2
RETRY_DELAY = 3.0
STALE_DAYS = 60  # newest item must be at most this old
MIN_PPW = 0.1  # and the source must average at least this many posts a week
BSKY = "https://public.api.bsky.app/xrpc"

KINDS = {
    "rss": re.compile(r"^https?://[^\s]+$"),
    "podcast": re.compile(r"^https?://[^\s]+$"),
    "youtube": re.compile(r"^https://www\.youtube\.com/channel/UC[A-Za-z0-9_-]{22}$"),
    "lemmy": re.compile(r"^![A-Za-z0-9_]+@[a-z0-9.-]+\.[a-z]{2,}$"),
    "mastodon": re.compile(r"^@[A-Za-z0-9_]+@[a-z0-9.-]+\.[a-z]{2,}$"),
    "bluesky": re.compile(
        r"^https://bsky\.app/profile/[A-Za-z0-9.:_-]+(/feed/[A-Za-z0-9_-]+)?$"
    ),
    "hackernews": re.compile(r"^hn( (show|ask))? \d+$"),
    "wikipedia": re.compile(r"^wikipedia$"),
    "apod": re.compile(r"^apod$"),
}
SLUG = re.compile(r"^[a-z0-9]+(-[a-z0-9]+)*$")
TAG = re.compile(r"^[a-z0-9][a-z0-9-]*$")

_host_locks = {}
_host_guard = threading.Lock()


def host_slot(url):
    host = urllib.parse.urlsplit(url).hostname or ""
    with _host_guard:
        return _host_locks.setdefault(host, threading.BoundedSemaphore(PER_HOST))


class CheckError(Exception):
    pass


def fetch(url, accept=None):
    """GET url holding that host's slot; retry only on 429/5xx (after 3 s, then 6 s)."""
    req = urllib.request.Request(
        url,
        headers={
            "User-Agent": USER_AGENT,
            "Accept": accept
            or "application/rss+xml, application/atom+xml, application/feed+json, "
            "application/xml;q=0.9, text/xml;q=0.9, */*;q=0.8",
        },
    )
    last = None
    with host_slot(url):
        for attempt in range(RETRIES + 1):
            if attempt:
                time.sleep(RETRY_DELAY * 2 ** (attempt - 1))
            try:
                with urllib.request.urlopen(req, timeout=TIMEOUT) as resp:
                    return resp.geturl(), resp.read()
            except urllib.error.HTTPError as e:
                last = CheckError(f"HTTP {e.code}")
                if e.code != 429 and e.code < 500:
                    break
            except Exception as e:  # network errors, timeouts, TLS: no retry
                last = CheckError(f"network: {getattr(e, 'reason', e)}")
                break
    raise last


def fetch_json(url):
    _, body = fetch(url, accept="application/json")
    try:
        return json.loads(body)
    except ValueError as e:
        raise CheckError(f"bad JSON: {e}")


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
        # Python < 3.11 can't parse 6+ fractional digits with a suffix; trim them.
        t = re.sub(r"(\.\d{6})\d+", r"\1", t)
        try:
            d = dt.datetime.fromisoformat(t)
        except ValueError:
            return None
    if d.tzinfo is None:
        d = d.replace(tzinfo=dt.timezone.utc)
    return d


def parse_feed(body):
    """Return dict(title, author, items, dates, audio) or raise CheckError."""
    stripped = body.lstrip()
    if stripped.startswith(b"\xef\xbb\xbf"):
        stripped = stripped[3:].lstrip()
    if stripped[:1] in (b"{", b"["):
        try:
            data = json.loads(stripped)
        except ValueError as e:
            raise CheckError(f"bad JSON: {e}")
        if not isinstance(data, dict) or "jsonfeed.org" not in str(data.get("version", "")):
            raise CheckError("JSON but not JSON Feed")
        items = data.get("items") or []
        dates = [parse_date(i.get("date_published") or i.get("date_modified")) for i in items]
        audio = sum(
            1
            for i in items
            for a in i.get("attachments") or []
            if str(a.get("mime_type", "")).startswith("audio")
        )
        return {
            "title": data.get("title", ""),
            "author": "",
            "items": len(items),
            "dates": [d for d in dates if d],
            "audio": audio,
        }
    try:
        root = ET.fromstring(stripped)
    except ET.ParseError as e:
        raise CheckError(f"not XML: {e}")
    name = local(root.tag)
    if name in ("rss", "RDF"):
        items = [el for el in root.iter() if local(el.tag) == "item"]
        date_tags = ("pubDate", "date", "published", "updated")
        chan = next((el for el in root.iter() if local(el.tag) == "channel"), root)
        title = next((c.text for c in chan if local(c.tag) == "title"), "") or ""
        author = ""
    elif name == "feed":
        items = [el for el in root if local(el.tag) == "entry"]
        date_tags = ("published", "updated")
        title = next((c.text for c in root if local(c.tag) == "title"), "") or ""
        author = ""
        for c in root:
            if local(c.tag) == "author":
                author = next((g.text for g in c if local(g.tag) == "name"), "") or ""
                break
    else:
        raise CheckError(f"unknown root <{name}>")
    dates, audio = [], 0
    for it in items:
        found = {}
        for c in it:
            found.setdefault(local(c.tag), c.text)
            if local(c.tag) in ("enclosure", "link"):
                typ = c.get("type") or ""
                href = c.get("url") or c.get("href") or ""
                if typ.startswith("audio") or re.search(r"\.(mp3|m4a|aac|ogg|opus)(\?|$)", href):
                    if local(c.tag) == "enclosure" or c.get("rel") == "enclosure":
                        audio += 1
        for t in date_tags:
            d = parse_date(found.get(t))
            if d:
                dates.append(d)
                break
    return {"title": title.strip(), "author": author.strip(), "items": len(items),
            "dates": dates, "audio": audio}


def posts_per_week(dates, now=None):
    now = now or dt.datetime.now(dt.timezone.utc)
    dates = [d for d in dates if d <= now + dt.timedelta(days=1)]
    if not dates:
        return 0.0
    window = now - dt.timedelta(days=28)
    recent = [d for d in dates if d >= window]
    if len(recent) >= 2 and min(dates) >= window:
        # The feed only reaches back part of the 28 days (truncated at N items):
        # rate over the span it does cover, or we'd under-count busy sources.
        span_weeks = max((now - min(dates)).total_seconds() / (7 * 86400), 1 / 7)
        return round(len(dates) / span_weeks, 1)
    if len(recent) >= 2:
        return round(len(recent) / 4, 1)
    span_weeks = max((max(dates) - min(dates)).total_seconds() / (7 * 86400), 1.0)
    return round(len(dates) / span_weeks, 1)


def feed_result(url, need_audio=False):
    final, body = fetch(url)
    f = parse_feed(body)
    if f["items"] == 0:
        raise CheckError("no items")
    if need_audio and f["audio"] == 0:
        raise CheckError("no audio enclosures (not a podcast feed)")
    return final, f["dates"], f"{f['author'] or f['title']}"


# --- per-kind checks: each returns (final_url, [dates], name_seen, fixed_ppw|None)


def check_rss(src):
    final, dates, name = feed_result(src["input"])
    return final, dates, name, None


def check_podcast(src):
    final, dates, name = feed_result(src["input"], need_audio=True)
    return final, dates, name, None


def check_youtube(src):
    cid = src["input"].rsplit("/", 1)[-1]
    final, dates, name = feed_result(
        f"https://www.youtube.com/feeds/videos.xml?channel_id={cid}"
    )
    return final, dates, name, None


def check_lemmy(src):
    community, instance = src["input"][1:].split("@", 1)
    url = (f"https://{instance}/api/v3/post/list?"
           + urllib.parse.urlencode({"community_name": community, "sort": "New", "limit": 50}))
    data = fetch_json(url)
    posts = data.get("posts") or []
    if not posts:
        raise CheckError("community has no posts")
    dates = [parse_date(p.get("post", {}).get("published")) for p in posts]
    return url, [d for d in dates if d], "", None


def check_mastodon(src):
    user, instance = src["input"][1:].split("@", 1)
    final, dates, name = feed_result(f"https://{instance}/@{user}.rss")
    return final, dates, name, None


def check_bluesky(src):
    path = src["input"].split("/profile/", 1)[1]
    if "/feed/" in path:
        actor, rkey = path.split("/feed/", 1)
        if not actor.startswith("did:"):
            actor = fetch_json(f"{BSKY}/com.atproto.identity.resolveHandle?handle={actor}")["did"]
        uri = f"at://{actor}/app.bsky.feed.generator/{rkey}"
        url = f"{BSKY}/app.bsky.feed.getFeed?" + urllib.parse.urlencode({"feed": uri, "limit": 30})
    else:
        url = (f"{BSKY}/app.bsky.feed.getAuthorFeed?"
               + urllib.parse.urlencode({"actor": path, "limit": 30, "filter": "posts_no_replies"}))
    data = fetch_json(url)
    posts = data.get("feed") or []
    if not posts:
        raise CheckError("no posts")
    dates = [parse_date(p.get("post", {}).get("indexedAt")) for p in posts]
    return url, [d for d in dates if d], "", None


def check_hackernews(src):
    parts = src["input"].split()
    points = int(parts[-1])
    tags = "show_hn" if "show" in parts else "ask_hn" if "ask" in parts else "story"
    since = int(time.time()) - 28 * 86400
    url = ("https://hn.algolia.com/api/v1/search_by_date?"
           + urllib.parse.urlencode({"tags": tags, "hitsPerPage": 1,
                                     "numericFilters": f"points>={points},created_at_i>{since}"}))
    data = fetch_json(url)
    hits = data.get("hits") or []
    if not hits:
        raise CheckError("no matching stories in 28 days")
    n = data.get("nbHits", 0)
    return url, [parse_date(hits[0].get("created_at"))], "", round(n / 4, 1)


def check_wikipedia(src):
    y = dt.datetime.now(dt.timezone.utc) - dt.timedelta(days=1)
    url = f"https://api.wikimedia.org/feed/v1/wikipedia/en/featured/{y:%Y/%m/%d}"
    data = fetch_json(url)
    if not (data.get("tfa") or data.get("image") or data.get("onthisday")):
        raise CheckError("featured feed is empty")
    return url, [y], "", 7.0


def check_apod(src):
    # apod.nasa.gov/apod.rss now redirects to an HTML page; NASA Science serves the feed.
    url = "https://science.nasa.gov/feed/apod-basic/"
    final, body = fetch(url)
    f = parse_feed(body)
    if f["items"] == 0:
        raise CheckError("no items")
    return final, f["dates"], "", 7.0


CHECKS = {
    "rss": check_rss, "podcast": check_podcast, "youtube": check_youtube,
    "lemmy": check_lemmy, "mastodon": check_mastodon, "bluesky": check_bluesky,
    "hackernews": check_hackernews, "wikipedia": check_wikipedia, "apod": check_apod,
}


def check(src):
    try:
        final, dates, name, fixed = CHECKS[src["kind"]](src)
        if not dates:
            raise CheckError("no dated items")
        now = dt.datetime.now(dt.timezone.utc)
        latest = max(d for d in dates if d <= now + dt.timedelta(days=1))
        if latest < now - dt.timedelta(days=STALE_DAYS):
            raise CheckError(f"stale: latest item {latest.date()}")
        ppw = fixed if fixed is not None else posts_per_week(dates)
        if ppw < MIN_PPW:
            raise CheckError(f"inactive: {ppw} posts/week")
        return {"ok": True, "final": final, "name": name, "ppw": ppw,
                "latest": latest.date().isoformat()}
    except CheckError as e:
        return {"ok": False, "error": str(e)}
    except (KeyError, ValueError, TypeError) as e:
        return {"ok": False, "error": f"unexpected response: {e!r}"}


def validate(cat):
    """Offline structure checks. Returns a list of problems."""
    errs = []
    for key in ("version", "updated", "about", "interests", "sources"):
        if key not in cat:
            errs.append(f"missing top-level key {key!r}")
    interests = cat.get("interests", [])
    ids = [i.get("id") for i in interests]
    for i in interests:
        if not SLUG.match(i.get("id", "")) or not i.get("title") or not i.get("group"):
            errs.append(f"bad interest {i!r}")
    if len(set(ids)) != len(ids):
        errs.append("duplicate interest ids")
    known = set(ids)
    counts = {i: 0 for i in ids}
    seen_ids, seen_inputs = set(), set()
    for s in cat.get("sources", []):
        sid = s.get("id", "")
        where = f"source {sid!r}"
        if not SLUG.match(sid):
            errs.append(f"{where}: id is not a kebab-case slug")
        if sid in seen_ids:
            errs.append(f"{where}: duplicate id")
        seen_ids.add(sid)
        inp = s.get("input", "")
        if inp.lower() in seen_inputs:
            errs.append(f"{where}: duplicate input {inp!r}")
        seen_inputs.add(inp.lower())
        kind = s.get("kind")
        if kind not in KINDS:
            errs.append(f"{where}: unknown kind {kind!r}")
        elif not KINDS[kind].match(inp):
            errs.append(f"{where}: input {inp!r} does not match kind {kind}")
        for field in ("title", "description"):
            if not isinstance(s.get(field), str) or not s.get(field).strip():
                errs.append(f"{where}: missing {field}")
        if "site_url" in s and not re.match(r"^https?://\S+$", s["site_url"] or ""):
            errs.append(f"{where}: bad site_url")
        si = s.get("interests") or []
        if not 1 <= len(si) <= 3:
            errs.append(f"{where}: needs 1-3 interests")
        if len(set(si)) != len(si):
            errs.append(f"{where}: repeated interest")
        for i in si:
            if i not in known:
                errs.append(f"{where}: unknown interest {i!r}")
            else:
                counts[i] += 1
        tags = s.get("tags") or []
        if not 1 <= len(tags) <= 5 or not all(isinstance(t, str) and TAG.match(t) for t in tags):
            errs.append(f"{where}: needs 1-5 lowercase tags")
        if not isinstance(s.get("posts_per_week"), (int, float)):
            errs.append(f"{where}: posts_per_week must be a number")
    for i, n in counts.items():
        if n < 3:
            errs.append(f"interest {i!r} has only {n} sources (needs 3)")
    for k, n in (("hackernews", 2), ("wikipedia", 1), ("apod", 1)):
        if sum(1 for s in cat.get("sources", []) if s.get("kind") == k) > n:
            errs.append(f"more than {n} {k} sources")
    return errs


def main(argv):
    args = [a for a in argv[1:] if not a.startswith("--")]
    update = "--update" in argv
    offline = "--offline" in argv
    only = None
    for a in argv[1:]:
        if a.startswith("--only="):
            only = set(a.split("=", 1)[1].split(","))
    if len(args) != 1:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    path = args[0]
    with open(path, encoding="utf-8") as f:
        cat = json.load(f)

    problems = validate(cat)
    for p in problems:
        print(f"INVALID {p}")
    if offline:
        print(f"structure: {len(problems)} problem(s)")
        return 1 if problems else 0

    sources = [s for s in cat["sources"] if only is None or s["id"] in only]
    with concurrent.futures.ThreadPoolExecutor(MAX_WORKERS) as pool:
        results = list(pool.map(check, sources))

    failures = 0
    for s, r in zip(sources, results):
        tag = f"{s['id']} [{s['kind']}] {s['input']}"
        if not r["ok"]:
            failures += 1
            print(f"FAIL  {tag}: {r['error']}")
            continue
        if s["kind"] in ("youtube", "podcast", "mastodon") and r["name"]:
            print(f"NAME  {s['id']}: feed says {r['name']!r}")
        if s["kind"] in ("rss", "podcast") and r["final"] != s["input"]:
            print(f"MOVED {tag} -> {r['final']}")
        if update:
            s["posts_per_week"] = r["ppw"]

    if update:
        with open(path, "w", encoding="utf-8") as f:
            json.dump(cat, f, indent=2, ensure_ascii=False)
            f.write("\n")

    print(f"{len(sources) - failures}/{len(sources)} sources OK, "
          f"{len(problems)} structure problem(s)"
          + (" (posts_per_week updated)" if update else ""))
    return 1 if failures or problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
