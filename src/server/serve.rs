use std::io;
use std::path::PathBuf;
use std::time::{Instant, SystemTime};
use tiny_http::{Method, Request, Server};

use crate::config::{self, SERVING_IP_PORT, TOP_RESULTS};
use crate::index::Index;
use crate::search::{self, Fragment, Scope};
use crate::server::wrappers::{self, json_response, query_params};

#[derive(serde::Serialize)]
struct SearchResult<'a> {
    file_id: u32,
    name: String,
    path: String,
    kind: &'a str,
    /// Chapter/section title ("" for pages and unstructured documents).
    title: &'a str,
    /// Best matching page (1-based); the snippet comes from it.
    page: u32,
    /// Page range covered by the result (equal to `page` in page scope).
    page_start: u32,
    page_end: u32,
    matched_pages: u32,
    score: f64,
    snippet: Vec<Fragment>,
}

#[derive(serde::Serialize)]
struct SearchResponse<'a> {
    query: &'a str,
    scope: &'static str,
    /// Number of matching pages / sections / chapters.
    matched: usize,
    took_ms: f64,
    results: Vec<SearchResult<'a>>,
}

#[derive(serde::Serialize)]
struct ErrorResponse {
    error: String,
}

/// Holds the index in memory and reloads it when `scan` rewrites the file,
/// instead of reading the whole database from disk on every query.
struct State {
    path: PathBuf,
    index: Option<Index>,
    loaded_mtime: Option<SystemTime>,
}

impl State {
    fn current(&mut self) -> Result<&Index, String> {
        let mtime = std::fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .ok();
        if self.index.is_none() || mtime != self.loaded_mtime {
            let t = Instant::now();
            match Index::load(&self.path) {
                Ok(idx) => {
                    println!(
                        "INFO: loaded index ({} files, {} pages) in {:.0}ms",
                        idx.files.len(),
                        idx.pages.len(),
                        t.elapsed().as_secs_f64() * 1000.0
                    );
                    self.index = Some(idx);
                    self.loaded_mtime = mtime;
                }
                // keep serving the old index if the new one can't be read
                Err(e) if self.index.is_none() => return Err(e.to_string()),
                Err(e) => eprintln!("WARN: could not reload index: {e}"),
            }
        }
        Ok(self.index.as_ref().expect("index loaded above"))
    }
}

pub fn run() -> Result<(), io::Error> {
    let server = Server::http(SERVING_IP_PORT).map_err(io::Error::other)?;
    let mut state = State {
        path: config::index_path(),
        index: None,
        loaded_mtime: None,
    };
    if let Err(e) = state.current() {
        eprintln!("WARN: {e}");
    }
    println!("Listening on http://{SERVING_IP_PORT}");

    for request in server.incoming_requests() {
        let url = request.url().to_string();
        let (route, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
        let route = route.to_string();
        let query = query.to_string();

        match (request.method(), route.as_str()) {
            (Method::Get, "/") => {
                wrappers::serve_static(request, wrappers::INDEX_HTML, "text/html; charset=utf-8")
            }
            (Method::Get, "/index.js") => wrappers::serve_static(
                request,
                wrappers::INDEX_JS,
                "text/javascript; charset=utf-8",
            ),
            (Method::Get, "/api/search") => handle_search(request, &query, &mut state),
            (Method::Get, r) if r.starts_with("/files/") => {
                let id = r["/files/".len()..].parse::<usize>().ok();
                match (state.current(), id) {
                    (Ok(index), Some(id)) if id < index.files.len() => {
                        if let Err(e) = wrappers::serve_file(request, &index.files[id].path) {
                            eprintln!("ERROR: {e}");
                        }
                    }
                    _ => wrappers::status(request, 404),
                }
            }
            _ => wrappers::status(request, 404),
        }
    }
    Ok(())
}

fn handle_search(request: Request, query: &str, state: &mut State) {
    let params = query_params(query);
    let q = params.get("q").map(String::as_str).unwrap_or("");
    let limit = params
        .get("n")
        .and_then(|n| n.parse().ok())
        .unwrap_or(TOP_RESULTS)
        .min(200);
    let scope = params
        .get("scope")
        .and_then(|s| Scope::parse(s))
        .unwrap_or_default();

    let index = match state.current() {
        Ok(i) => i,
        Err(error) => {
            json_response(request, 503, &ErrorResponse { error });
            return;
        }
    };

    let t = Instant::now();
    let out = search::search(index, q, limit, scope);
    let took_ms = t.elapsed().as_secs_f64() * 1000.0;
    println!(
        "SEARCH: {q:?} by {} -> {} matches in {took_ms:.1}ms",
        scope.as_str(),
        out.matched
    );

    let results = out
        .hits
        .into_iter()
        .map(|hit| {
            let loc = search::locate(index, scope, &hit);
            SearchResult {
                file_id: loc.file_id,
                name: loc.file_name(),
                path: loc.file.path.display().to_string(),
                kind: loc.file.kind.as_str(),
                title: loc.title,
                page: loc.best_page,
                page_start: loc.first_page,
                page_end: loc.last_page,
                matched_pages: hit.matched_pages,
                score: hit.score,
                snippet: hit.snippet,
            }
        })
        .collect();

    json_response(
        request,
        200,
        &SearchResponse {
            query: q,
            scope: scope.as_str(),
            matched: out.matched,
            took_ms,
            results,
        },
    );
}
