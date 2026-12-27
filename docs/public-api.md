# Public API

The server's public API gives what the server keeps to people outside it who
hold an **API key**. The server's owners make the keys on the dashboard and
give them out; nothing in the API is open without one but its description.

So far a key can take one action:

- **Replays** (`replays`): list the replays of **ranked** games the server kept
  in the last 7 days, and download them; from 1.3.49 also, when asked
  (`friendly=true`), the games of friends' sets that all their players let
  anyone watch ([profiles.md](profiles.md), "Viewable sets"). Any other game
  between friends is never listed or given, whatever the key, even on a server
  that keeps them (`REPLAYS=all`, [install.md](install.md#replays)).

The API is described in OpenAPI 3.1: [src/public_api/openapi.yaml](../src/public_api/openapi.yaml),
which every server also serves, without a key, at `/api/public/v1/openapi.yaml`
with its own version. Tools such as Swagger UI or Redoc read it as it is.

## Keys

Owners (`OWNER_GOOGLE_EMAILS`, [install.md](install.md#environment-variables))
make keys on the dashboard's **API keys** page (`/admin/keys`): a name for
whom the key is for, a note, the actions it may take and, if it should end,
when it expires. The key shows **once**, right after it is made: copy it then.
The server keeps only its SHA-256 and its first 12 characters, which the page
shows to tell keys apart. A key is `rwfc_` and 40 letters and digits.

**Revoke…** ends a key for good: its next request is refused. A lost or shared
key is revoked and its holder gets a new one.

The page lists, for every key, each address its requests came from: the
country, the first and last request, the requests and the downloads. Requests
a key made over its limit are not counted. The server's log has a line for
every list and download (target `api`), and for every key it refused.

## Requests

- **HTTPS only.** The server believes a request came over HTTPS when its own
  network's proxy says so (the Cloudflare tunnel of the dashboard,
  [install.md](install.md#admin-dashboard): `X-Forwarded-Proto: https` or
  Cloudflare's `CF-Visitor`). A request over plain HTTP, such as one to
  `http://<unraid-ip>/api/...`, is refused with `https_required` before its
  key is read. The public address is the dashboard's, e.g.
  `https://wfc.example.com/api/public/v1/replays`.
- The key goes in every request: `Authorization: Bearer rwfc_…`.
- A key makes **60 requests a minute** at most; more get 429 with
  `Retry-After`.

| Request | Answer |
|---|---|
| `GET /api/public/v1/replays?from=&to=&friendly=&cursor=&limit=` | The ranked games' replays kept in [`from`, `to`), oldest first, with `friendly=true` the viewable friends' sets' too, with each game's `kind` (`ranked`, `friendly`), players, captains, goals, stadium, length, size, SHA-256 and `url`; from 1.3.31 not a co-op set's ([profiles.md](profiles.md), "Co-op against the CPU") |
| `GET /api/public/v1/replays/<match_id>/<game>` | The replay file (`.msc`), as the list's `url` names it |
| `GET /api/public/v1/openapi.yaml` | The description, no key needed |

The list's span lies within the last 7 days: an earlier `from` counts from 7
days ago, a later `to` from now, and the answer says the span it listed.
Without them, the last 24 hours. A page holds `limit` replays (100, at most
500); `next_cursor` asks for the next, until it is `null`.

A download's `ETag` is the file's SHA-256: with `If-None-Match` the server
answers 304 when the copy is the same. A replay plays again in Recharged with
the disc of its `release` (`R4QE`, `R4QP`, `R4QJ`, `R4QK`).

A download takes one of the server's stream seats while it runs, like a
spectator of a live game ([reports.md](reports.md#streams)): when they are all
taken the server answers 429 `server_busy`, and while its owners stopped the
streams 503 `streams_stopped`, both with `Retry-After`. It sends the file at
the speed its owners allow for replays.

```sh
KEY=rwfc_...
curl -H "Authorization: Bearer $KEY" \
  "https://wfc.example.com/api/public/v1/replays?from=2026-12-01T00:00:00Z"
curl -H "Authorization: Bearer $KEY" -OJ \
  https://wfc.example.com/api/public/v1/replays/5092/1
```

## Errors

Every error is a problem detail (RFC 9457, `application/problem+json`) whose
`code` tells it apart:

| Status | `code` | |
|---|---|---|
| 400 | `invalid_parameter` | `from`, `to`, `friendly`, `cursor` or `limit` is wrong; `detail` says which |
| 401 | `missing_key` | no `Authorization: Bearer` |
| 401 | `invalid_key` | a key the server never made |
| 401 | `key_revoked`, `key_expired` | an owner revoked the key, or it expired |
| 403 | `https_required` | the request came over plain HTTP |
| 403 | `action_not_allowed` | the key may not take this action |
| 404 | `not_found` | no public replay with this match and game kept in the last 7 days |
| 404 | `no_replays` | the server keeps no replays (`REPLAYS` unset) |
| 429 | `rate_limited` | 60 requests in the last minute; `Retry-After` says how long to wait |
| 429 | `server_busy` | the server sends as many streams and downloads as its owners allow; `Retry-After` says how long to wait |
| 503 | `streams_stopped` | an owner stopped the server's streams and downloads for a while; `Retry-After` |
| 500 | `server_error` | the server failed |

## Testing on your own server

A request from the server's own network counts as the proxy, so a test from the
same machine or LAN says HTTPS itself:

```sh
curl -H 'X-Forwarded-Proto: https' -H "Authorization: Bearer $KEY" \
  http://localhost/api/public/v1/replays
```
