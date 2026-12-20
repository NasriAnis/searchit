# Todo
- [ ] Remember files that failed to parse so they are not retried on every scan
- [ ] OCR for scanned PDFs (pages with no text layer are currently empty)
- [ ] Optionally limit how many results can come from the same file
- [ ] Sections smaller than a page (several exercises on one page are merged into one unit)

# Done
- [x] Search by page, section or chapter (PDF bookmarks via qpdf, or headings detected in the text)
- [x] Improving the search algorithm to give more accurate results (BM25, coverage, proximity, phrases, prefix matching, accent folding)
- [x] Snippets with highlighted matches in the CLI and the web UI
- [x] Incremental re-scan (only new/modified files are parsed)
- [x] Single inverted index file instead of one JSON file per page
- [x] Improving tokenisation of text, ex: "token", "token;" are two separate tokens at the moment
- [x] Implementing some sort of threading for the scan function [speed]
- [x] Factor out the workers function form scan, so it can be used by all functions
