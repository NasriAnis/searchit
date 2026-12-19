use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::Path;

use tiny_http::{Header, Request, Response, StatusCode};

// Embedded in the binary, so `serve` works from any directory.
pub const INDEX_HTML: &str = include_str!("../../templates/index.html");
pub const INDEX_JS: &str = include_str!("../../templates/index.js");

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name, value).expect("static header is valid")
}

pub fn serve_static(request: Request, body: &str, content_type: &str) {
    let _ = request
        .respond(Response::from_string(body).with_header(header("Content-Type", content_type)));
}

pub fn status(request: Request, code: u16) {
    let _ = request.respond(Response::empty(StatusCode::from(code)));
}

pub fn json_response<T: serde::Serialize>(request: Request, code: u16, body: &T) {
    let json = serde_json::to_string(body).unwrap_or_else(|_| "{}".to_string());
    let _ = request.respond(
        Response::from_string(json)
            .with_status_code(code)
            .with_header(header("Content-Type", "application/json; charset=utf-8")),
    );
}

/// Serves a file that is part of the index. Files are addressed by their id
/// in the index, so only indexed documents can ever be read through the
/// server (no path traversal to ~/.ssh or similar).
pub fn serve_file(request: Request, path: &Path) -> Result<(), io::Error> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) => {
            status(request, 404);
            return Err(io::Error::new(e.kind(), format!("{}: {e}", path.display())));
        }
    };
    let filename = path
        .file_name()
        .map(|n| n.to_string_lossy().replace('"', ""))
        .unwrap_or_else(|| "file".to_string());
    let content_type = match crate::index::Kind::from_path(path) {
        Some(crate::index::Kind::Pdf) => "application/pdf",
        Some(crate::index::Kind::Html) => "text/html; charset=utf-8",
        Some(crate::index::Kind::Txt) => "text/plain; charset=utf-8",
        None => "application/octet-stream",
    };
    let disposition = format!(
        "inline; filename*=UTF-8''{}",
        urlencoding::encode(&filename)
    );
    let response = Response::from_file(file)
        .with_header(header("Content-Type", content_type))
        .with_header(header("Content-Disposition", &disposition))
        .with_header(header("X-Content-Type-Options", "nosniff"));
    let _ = request.respond(response);
    Ok(())
}

/// Parses `a=1&q=hello+world` into a map, percent-decoding values.
pub fn query_params(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            let decode = |s: &str| {
                let s = s.replace('+', " ");
                urlencoding::decode(&s).map(|c| c.into_owned()).unwrap_or(s)
            };
            (!k.is_empty()).then(|| (decode(k), decode(v)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_query_string() {
        let p = query_params("q=binary+search%20tree&n=5&flag");
        assert_eq!(p["q"], "binary search tree");
        assert_eq!(p["n"], "5");
        assert_eq!(p["flag"], "");
    }
}
