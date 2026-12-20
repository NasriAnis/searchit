# Server and web UI

Code: [`src/server/serve.rs`](../src/server/serve.rs), [`src/server/wrappers.rs`](../src/server/wrappers.rs), [`templates/`](../templates)

```
searchit serve     # http://127.0.0.1:8000
```

## How it runs

- Built on [`tiny_http`](https://crates.io/crates/tiny_http), with a single thread handling one request at a time. For a local single-user tool, a search takes a few milliseconds, so that's plenty.
- Listens on `127.0.0.1` only (`config::SERVING_IP_PORT`), so other machines can't reach it.
- `templates/index.html` and `index.js` are compiled into the binary with `include_str!`, so `serve` works from any directory. **After editing a template, rebuild.**

## Index in memory, with hot reload

`State` holds the loaded `Index` and the modification time of `index.bin`. On each search, `State::current()`:

1. checks the file's modification time (one cheap system call),
2. reloads the index if it changed, for example after `searchit scan`,
3. keeps serving the previous index if the reload fails,
4. returns an error (HTTP 503) only if no index was ever loaded.

That way the server never reads the whole database per query, and you never need to restart it after a scan.

## Routes

| Method | Path | Response |
|---|---|---|
| GET | `/` | the UI page |
| GET | `/index.js` | the UI script |
| GET | `/api/search?q=<query>&n=<count>` | JSON results (`n` defaults to 10, max 200; the UI asks for 20) |
| GET | `/files/<file_id>` | the document itself, shown inline |
| anything else | | 404 |

### `GET /api/search`

```json
{
  "query": "oscillations libres",
  "matched_pages": 48,
  "took_ms": 1.57,
  "results": [
    {
      "file_id": 12,
      "name": "Chap 2.pdf",
      "path": "/home/…/Chap 2.pdf",
      "page": 6,
      "kind": "pdf",
      "score": 32.11,
      "snippet": [
        { "text": "Chap.2: ", "hit": false },
        { "text": "OSCILLATIONS", "hit": true },
        { "text": " ", "hit": false },
        { "text": "LIBRES", "hit": true }
      ]
    }
  ]
}
```

If there's no index, the status is 503 and the body is:

```json
{ "error": "no index found at …, run `searchit scan <dir>` first" }
```

### `GET /files/<file_id>`

Serves the file at `index.files[file_id].path` with the right `Content-Type` (`application/pdf`, `text/html`, `text/plain`) and `Content-Disposition: inline`. The UI links PDF results to `/files/<id>#page=<n>`, and the browser's PDF viewer opens that page.

## Security model

- **Only indexed files can be served.** Files are addressed by their numeric id in the index, never by a path in the URL. The previous version took a path from the URL and only blocked `..`, so any absolute path (such as `~/.ssh/id_rsa`) could be read.
- **Document text can't inject HTML.** Snippets come as `{text, hit}` fragments, and `index.js` builds them with `textContent` / text nodes, never `innerHTML`.
- `X-Content-Type-Options: nosniff` on served files.

**Known gap:** indexed **HTML** files are served from the same address as the API. A malicious HTML file in an indexed folder, opened from the UI, could run JavaScript that calls `/api/search`. Adding a `Content-Security-Policy: sandbox` header to `/files/` responses would close this.

## Web UI behavior (`templates/index.js`)

- Searches as you type (250ms debounce), or on Enter / clicking the button.
- The query is mirrored into the URL (`?q=…`), so reloads and bookmarks keep it.
- Out-of-order responses are ignored (a `requestId` counter), so a slow early request can't overwrite newer results.
- Light and dark themes follow the system setting.
