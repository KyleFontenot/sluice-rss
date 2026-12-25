Broker fixtures. None of these came from a live call.

- `*.doc.json`: the example payloads of the providers' documentation,
  verbatim (AnyAPI shows only the `output` object, so the envelope fields
  `provider`, `costUsd`, `items` and `replayed` were added around it as its
  quickstart and OpenAPI schema describe).
- `*.schema.json`: written from the documented schemas (OpenAPI field lists
  at https://getanyapi.com/docs/openapi.json and
  https://docs.brightdata.com/scrapers/gd_lvz8ah06191smkebj4.json), filled
  with made-up values for optional fields the examples leave out (media,
  avatars, sound...), so parsing of every field is exercised.

Read on 2026-12-25.
