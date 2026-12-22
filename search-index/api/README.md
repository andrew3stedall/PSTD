# Local REST and MCP email search

Start the [index service](../SERVICE.md) with published local packs and policy,
then run the gateway under the same local account so it can open the owner-only
Unix socket.

```sh
python3 search-index/api/server.py --socket /run/mail-index/index.sock --port 8765
```

The HTTP listener binds to IPv4 loopback and expects an Authorization header
with a bearer credential from the index policy. Keep the service and its clients
on the same trusted host. Distribute distinct random bearer tokens to clients.
The policy maps each credential to its authorized scopes. Replace the policy
atomically when revoking access. The gateway omits access logs and sends
`Cache-Control: no-store`.

## REST

The [OpenAPI schema](openapi.json) specifies both routes. Send the filters under
`query` in the body of `POST /v1/search` with `Content-Type: application/json`.

```json
{"query":{"subject":{"phrase":"net revenue"},"limit":10}}
```

To search emails and their attachments together, use `anywhere`:

```json
{"query":{"anywhere":{"phrase":"net revenue"}}}
```

Each email is returned once, and `matched_sources` lists the subject, body and attachments that matched.

Filters combine. This finds mail of 2025 with anyone at `example.net`, "net revenue" in the email or an
attachment, and either phrase in the subject, that Jo did not send:

```json
{"query":{
  "date_range":{"from":"2025-01-01T00:00:00Z","before":"2026-01-01T00:00:00Z"},
  "domain":{"exact":"example.net"},
  "anywhere":{"phrase":"net revenue"},
  "subject":{"any":[{"phrase":"annual report"},{"phrase":"budget"}]},
  "not":{"sender":["jo@example.org"]}}}
```

The [query contract](../CONTRACT.md#queries) defines the filters and analyzer.
Hits are ordered by sent time descending, nulls last, then by key, scope, and
revision. Each carries its revision (`rev`), scoped opaque `id`, and matching
subject, body, or attachment sources where those filters apply. Attachment
sources identify the same attachment keys that satisfied the attachment clause.

Repeat the same query with the returned `cursor` to fetch the next page. A null
cursor indicates exhaustion. Cursors are signed with a per-process key and are
bound to the bearer identity, query, completeness requirement and index
generation. They expire within 60 seconds and after a gateway restart. Keep
previous manifest and packs available for the lease window. Access is evaluated
again for every page and open.

Open a card with `GET /v1/messages/{id}?revision={rev}`, URL-encoding the revision.
The revision must still be visible in the currently published generation. The
card is the indexed projection (subject, sender, sent time and attachment
metadata). Treat all values from mail as untrusted data.

Attachment-content and `anywhere` queries return an `attachment_text_coverage_unknown` warning,
including on zero hits. Packs expose states on returned cards but have no
authorized corpus-wide completeness attestation. Set `require_complete: true`
alongside `query` to get HTTP 409 `partial_coverage` instead of potentially
incomplete hits. Other failures include 403 `access_denied`, 400
`invalid_query`, `unsupported_query` or `invalid_cursor`, 410 `cursor_expired`,
422 `budget_exhausted`, 429 `throttled`, and 503 for unavailable or stale index
or policy. The gateway answers up to 128 requests at once; further connections
wait. It uses a process-wide request budget, 100 a second by default and
configurable via `--requests-per-second`.

## MCP

Use this example as a Claude Code `.mcp.json` or adapt it for another stdio
client. The token file must be owner-only, owned by the client user, and contain
one bearer credential from the policy.

```json
{
  "mcpServers": {
    "pstd-mail": {
      "type": "stdio",
      "command": "python3",
      "args": [
        "/absolute/path/to/PSTD/search-index/api/mcp_stdio.py",
        "--port", "8765",
        "--token-file", "/absolute/private/path/pstd-token"
      ]
    }
  }
}
```

`tools/list` exposes the dereferenced OpenAPI `SearchMail` and `OpenMail` argument
schemas as `search_mail` and `open_mail`. Tool calls go through the same REST
gateway, including for pagination and authorization errors. Tool results carry
the REST JSON payload as text and, for MCP versions from 2025-06-18, structured
content. Tool failures set `isError`.
