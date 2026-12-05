# `@bitefoundry/sharepoint` Local HTTP JSON API

Run locally on `127.0.0.1:8790` (default):

```bash
# A random Bearer key is generated and printed once to stderr
sharepoint serve --port 8790
# Or choose the key yourself
sharepoint serve --port 8790 --api-key my-secret
```

## Access rules

- **Key.** Every `/v1` route needs `Authorization: Bearer <key>`. Without `--api-key`, the server generates a random key at startup and prints it once to stderr. `--allow-keyless` serves without a key, on a loopback address only.
- **Bind address.** The default is `127.0.0.1`. A non-loopback `--bind` needs `--api-key`.
- **Host header.** Requests must name the server as `localhost`, `127.0.0.1`, `::1` or the bound address. Add a reverse-proxy name with `--allowed-host <name>` (repeatable). Other hosts get `403`, on every route including `/health`.
- **CORS / CSRF.** Cross-origin requests (`Origin`) and `Sec-Fetch-Site: cross-site` requests are refused with `403` by default. Allow specific browser origins with `--cors-origin <scheme://host[:port]>` (repeatable, exact match, no wildcards).
- **Local paths.** `local_path` on upload and `dir` on download read and write this machine's files. They work on a server with a key. On a keyless server they return `403` unless it was started with `--allow-local-paths`; send `content_base64` / `content_text`, or omit `dir` to use the configured download directory.

## Cache and cost

`/v1/sites`, `/v1/drives`, `/v1/items` and `/v1/items/{id}/children` answer from the local cache when it holds matching entries and ask Microsoft Graph when it holds none, such as for a site the cache has not seen yet. `refresh=true` asks Graph instead of the cache, even when `offline=true` is also set. `offline=true` answers from the cache alone, without a Graph request. `/v1/recent` and `/v1/shared` accept `offline=true` too. `/v1/drives` without `site` makes one Graph request per site (up to 200 sites).

## Endpoints

- `GET /health` — health status, version, signed-in user ID
- `GET /openapi.yaml` — OpenAPI 3.1 schema
- `POST /mcp` — the MCP tools over HTTP ([MCP over HTTP](#mcp-over-http))
- `GET /v1/whoami` — user profile & OAuth scope diagnostics
- `GET /v1/sites?search=&limit=&offline=&refresh=` — followed & discovered SharePoint sites (`{ sites, warnings? }`; `warnings` says when followed sites could not be listed)
- `GET /v1/drives?site=&offline=&refresh=` — OneDrive + SharePoint document libraries (`{ drives, sites_scanned, sites_failed, has_more }`; `sites_scanned` and `has_more` are `null` on an answer from the cache)
- `GET /v1/items?drive=&site=&parent_id=&path=&limit=&offline=&refresh=` — list folder contents
- `GET /v1/items/{id}?drive=&site=` — item metadata
- `GET /v1/items/{id}/children?drive=&site=&limit=&offline=&refresh=` — list child items
- `GET /v1/items/{id}/content?max_bytes=` — UTF-8 / BOM UTF-16 text preview (`415` for binary or unsupported encodings; use `POST /v1/download` for raw bytes)
- `GET /v1/items/{id}/versions` — version history
- `POST /v1/items/folder` — create folder (`{ drive?, site?, parent_id?, name }`)
- `POST /v1/items/upload` — upload (`{ drive?, site?, parent_id?, local_path?, file_name?, content_base64?, content_text? }`; `local_path` follows the local-path rule above)
- `PATCH /v1/items/{id}` — rename/move (`{ drive?, site?, name?, parent_id? }`)
- `DELETE /v1/items/{id}?drive=&site=` — delete item
- `POST /v1/items/{id}/share` — create sharing link (`{ type, scope, expires? }`)
- `GET /v1/recent?limit=&offline=`, `GET /v1/shared?limit=&offline=` — OneDrive recent & shared items
- `GET /v1/search?q=&drive=&site=&remote=&limit=` — FTS5 + Graph search
- `POST /v1/download`, `POST /v1/items/{id}/download` — download file (`{ ok, path, file_name, mime_type, size_bytes, is_image }`; `dir` follows the local-path rule above)

## MCP over HTTP

`POST /mcp` serves the tools of `sharepoint mcp` as stateless Streamable HTTP (JSON responses, no SSE session), behind the same key, Host and Origin checks as `/v1`.

- Write tools are hidden and refused unless the server was started with `--mcp-allow-write`.
- `--mcp-max-output-chars` sets the response budget (default 32,000 characters).
- HTTP clients cannot name paths on the server, whatever `--allow-local-paths` allows on `/v1`. `download_file` refuses `dir` and `out_dir`, saves to the configured download directory and reports `path` as the file name there. `upload_file` refuses `local_path`: send `content_text` or `content_base64`.
