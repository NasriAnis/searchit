const input = document.getElementById('search');
const statusEl = document.getElementById('status');
const list = document.getElementById('results');
const scopeInputs = document.querySelectorAll('input[name=scope]');

const SCOPE_NOUN = { page: 'pages', section: 'sections', chapter: 'chapters' };

let lastKey = null;
let requestId = 0;

function currentScope() {
  return document.querySelector('input[name=scope]:checked').value;
}

async function doSearch() {
  const query = input.value.trim();
  const scope = currentScope();
  const key = `${scope}\n${query}`;
  if (key === lastKey) return;
  lastKey = key;

  // keep query and scope in the URL so results can be bookmarked / reloaded
  const url = new URL(location);
  if (query) url.searchParams.set('q', query); else url.searchParams.delete('q');
  if (scope !== 'page') url.searchParams.set('scope', scope); else url.searchParams.delete('scope');
  history.replaceState(null, '', url);

  list.replaceChildren();
  if (!query) { statusEl.textContent = ''; return; }

  const id = ++requestId;
  let data;
  try {
    const res = await fetch(`/api/search?n=20&scope=${scope}&q=${encodeURIComponent(query)}`);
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
    : `Top ${shown} of ${data.matched} matching ${SCOPE_NOUN[data.scope]} · ${data.took_ms.toFixed(1)} ms`;

  for (const r of data.results) list.appendChild(renderResult(r, data.scope));
}

function fileLink(r, page, text, className) {
  const a = document.createElement('a');
  if (className) a.className = className;
  a.href = `/files/${r.file_id}` + (r.kind === 'pdf' ? `#page=${page}` : '');
  a.target = '_blank';
  a.rel = 'noopener';
  a.textContent = text;
  return a;
}

function badge(text) {
  const span = document.createElement('span');
  span.className = 'page';
  span.textContent = text;
  return span;
}

function div(className, ...children) {
  const d = document.createElement('div');
  d.className = className;
  for (const c of children) d.append(c);
  return d;
}

function renderResult(r, scope) {
  const li = document.createElement('li');
  const isPdf = r.kind === 'pdf';

  if (scope === 'page') {
    li.appendChild(fileLink(r, r.page, r.name, 'title'));
    if (isPdf) li.appendChild(badge(`page ${r.page}`));
    li.appendChild(div('path', r.path));
  } else {
    // a section/chapter: the title opens it at its first page
    const title = r.title || 'Whole document';
    li.appendChild(fileLink(r, r.page_start, title, 'title'));
    if (isPdf) {
      const range = r.page_start === r.page_end ? `page ${r.page_start}` : `pages ${r.page_start}–${r.page_end}`;
      li.appendChild(badge(range));
    }
    const meta = div('meta', `${r.name} · ${r.matched_pages} matching page${r.matched_pages === 1 ? '' : 's'}`);
    if (isPdf) meta.append(' · ', fileLink(r, r.page, `best match on page ${r.page}`));
    li.appendChild(meta);
  }

  // snippet fragments come as {text, hit}; build them with text nodes so
  // document content can never inject HTML
  const snip = div('snippet');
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
  debounce = setTimeout(doSearch, 250);
});
document.getElementById('form').addEventListener('submit', (e) => {
  e.preventDefault();
  clearTimeout(debounce);
  doSearch();
});
for (const el of scopeInputs) {
  el.addEventListener('change', () => { doSearch(); input.focus(); });
}

const params = new URLSearchParams(location.search);
const initialScope = params.get('scope');
for (const el of scopeInputs) if (el.value === initialScope) el.checked = true;
const initial = params.get('q');
if (initial) { input.value = initial; doSearch(); }
