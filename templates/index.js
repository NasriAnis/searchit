const input = document.getElementById('search');
const statusEl = document.getElementById('status');
const list = document.getElementById('results');

let lastQuery = null;
let requestId = 0;

async function doSearch(query) {
  query = query.trim();
  if (query === lastQuery) return;
  lastQuery = query;

  // keep the query in the URL so results can be bookmarked / reloaded
  const url = new URL(location);
  if (query) url.searchParams.set('q', query); else url.searchParams.delete('q');
  history.replaceState(null, '', url);

  list.replaceChildren();
  if (!query) { statusEl.textContent = ''; return; }

  const id = ++requestId;
  let data;
  try {
    const res = await fetch(`/api/search?n=20&q=${encodeURIComponent(query)}`);
    data = await res.json();
    if (!res.ok) throw new Error(data.error || res.statusText);
  } catch (e) {
    if (id !== requestId) return;
    statusEl.innerHTML = '';
    const span = document.createElement('span');
    span.className = 'error';
    span.textContent = `Error: ${e.message}`;
    statusEl.appendChild(span);
    return;
  }
  if (id !== requestId) return; // a newer search already started

  const shown = data.results.length;
  statusEl.textContent = shown === 0
    ? `No results for “${query}”.`
    : `Top ${shown} of ${data.matched_pages} matching pages · ${data.took_ms.toFixed(1)} ms`;

  for (const r of data.results) list.appendChild(renderResult(r));
}

function renderResult(r) {
  const li = document.createElement('li');

  const a = document.createElement('a');
  a.className = 'title';
  a.href = `/files/${r.file_id}` + (r.kind === 'pdf' ? `#page=${r.page}` : '');
  a.target = '_blank';
  a.rel = 'noopener';
  a.textContent = r.name;
  li.appendChild(a);

  if (r.kind === 'pdf') {
    const page = document.createElement('span');
    page.className = 'page';
    page.textContent = `page ${r.page}`;
    li.appendChild(page);
  }

  const path = document.createElement('div');
  path.className = 'path';
  path.textContent = r.path;
  li.appendChild(path);

  // snippet fragments come as {text, hit}; build them with text nodes so
  // document content can never inject HTML
  const snip = document.createElement('div');
  snip.className = 'snippet';
  for (const f of r.snippet) {
    if (f.hit) {
      const m = document.createElement('mark');
      m.textContent = f.text;
      snip.appendChild(m);
    } else {
      snip.appendChild(document.createTextNode(f.text));
    }
  }
  li.appendChild(snip);
  return li;
}

let debounce;
input.addEventListener('input', () => {
  clearTimeout(debounce);
  debounce = setTimeout(() => doSearch(input.value), 250);
});
document.getElementById('form').addEventListener('submit', (e) => {
  e.preventDefault();
  clearTimeout(debounce);
  doSearch(input.value);
});

const initial = new URLSearchParams(location.search).get('q');
if (initial) { input.value = initial; doSearch(initial); }
