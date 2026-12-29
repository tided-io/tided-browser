(() => {
  // Reads the page as a reader sees it: visible text in document order, with marks for the
  // structure a model uses (headings, list items, table rows, preformatted blocks), the links,
  // and the size of the rendered HTML. Runs in a world of its own and returns one JSON string.
  const MAX = __MAX__;
  const WANT_HTML = __HTML__;
  // A form puts its controls in front of its own properties: with a control named "hidden" in it,
  // form.hidden is that control. What a node is and holds is therefore asked of the prototypes,
  // which no name on a page reaches.
  const ask = (type, property) => {
    const { get } = Object.getOwnPropertyDescriptor(type.prototype, property);
    return (node) => get.call(node);
  };
  const kindOf = ask(Node, 'nodeType');
  const childrenOf = ask(Node, 'childNodes');
  const nameOf = ask(Element, 'localName');
  const shadowOf = ask(Element, 'shadowRoot');
  const attribute = (el, name) => Element.prototype.getAttribute.call(el, name);
  // What the keeper's own page shape leaves out (head, nav, footer, aside, scripts, styles), and
  // what has no text of its own.
  const SKIP = new Set(['script', 'style', 'noscript', 'template', 'svg', 'canvas', 'iframe', 'object', 'embed', 'head',
    'nav', 'footer', 'aside', 'meta', 'link', 'title', 'audio', 'video', 'picture', 'source', 'track', 'map', 'area',
    'select', 'datalist', 'textarea', 'img', 'input']);
  const BLOCK = new Set(['address', 'article', 'aside', 'blockquote', 'body', 'caption', 'dd', 'details', 'dialog', 'div', 'dl', 'dt',
    'fieldset', 'figcaption', 'figure', 'footer', 'form', 'header', 'hgroup', 'main', 'nav', 'ol', 'p', 'section', 'summary', 'table',
    'tbody', 'td', 'tfoot', 'th', 'thead', 'tr', 'ul']);
  // A table row whose cells hold these is page layout, read cell by cell as the blocks they
  // hold. Any other row is data and is read as one line.
  const LAYOUT = 'table,h1,h2,h3,h4,h5,h6,pre,ul,ol,dl,blockquote,article,section,main,form,hr';
  // The walk is recursive and a script can build a tree deeper than the stack. What lies deeper
  // than this is left out, and the answer says the text was cut.
  const MAX_DEPTH = 1000;
  const lines = [];
  let line = '';
  let prefix = '';
  let size = 0;
  let cut = false;
  let deep = false;
  let depth = 0;
  let level = 0;
  let inCell = 0;

  // A half of a surrogate pair without its other half is not text, and JSON carries text.
  const whole = (s) => (s.toWellFormed ? s.toWellFormed()
    : s.replace(/[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/g, '\ufffd'));
  // The first n units of s, without splitting a pair.
  const clip = (s, n) => {
    if (s.length <= n) return s;
    const last = s.charCodeAt(n - 1);
    return s.slice(0, (last >= 0xd800 && last <= 0xdbff) ? n - 1 : n);
  };
  const squeeze = (s) => s.replace(/[ \t\r\n\u00a0]+/g, ' ').trim();
  const push = (text) => {
    if (cut) return;
    if (inCell) { line += ' ' + text + ' '; return; }
    const room = MAX - size;
    if (text.length + 1 > room) {
      // The limit falls inside this line. What fits is kept: a page that is one long block is
      // cut, not emptied.
      if (room > 1) lines.push(clip(text, room - 1));
      cut = true;
      return;
    }
    lines.push(text);
    size += text.length + 1;
  };
  const flush = () => {
    if (inCell) { line += ' '; prefix = ''; return; }
    const text = squeeze(line);
    line = '';
    if (text) { push(prefix + text); }
    prefix = '';
  };
  const hidden = (el) => {
    if (el instanceof HTMLElement && attribute(el, 'hidden') !== null) return true;
    if (attribute(el, 'aria-hidden') === 'true') return true;
    const style = getComputedStyle(el);
    return style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse';
  };
  const kids = (node) => childrenOf(shadowOf(node) || node);

  // Preformatted text keeps its spaces and line breaks. What is hidden in it, a gutter of line
  // numbers for one, is left out as anywhere else.
  const preText = (node) => {
    let out = '';
    const walk = (n, at) => {
      if (kindOf(n) === 3) { out += n.nodeValue; return; }
      if (kindOf(n) !== 1) return;
      if (SKIP.has(nameOf(n)) || hidden(n)) return;
      if (nameOf(n) === 'br') { out += '\n'; return; }
      if (at >= MAX_DEPTH) { deep = true; return; }
      for (const child of childrenOf(n)) walk(child, at + 1);
    };
    for (const child of childrenOf(node)) walk(child, level);
    return out;
  };

  const element = (node, tag) => {
    if (tag === 'br') { flush(); return; }
    if (tag === 'hr') { flush(); push('---'); return; }
    if (tag === 'pre') {
      flush();
      push('```');
      for (const row of preText(node).trimEnd().split('\n')) push(row.trimEnd());
      push('```');
      return;
    }
    if (tag === 'tr' && !inCell) {
      flush();
      const cells = [];
      for (const cell of node.children) {
        if ((cell.localName === 'td' || cell.localName === 'th') && !hidden(cell)) cells.push(cell);
      }
      if (cells.length < 2 || cells.some((c) => c.querySelector(LAYOUT) || c.querySelectorAll('p,div').length > 3)) {
        for (const cell of cells) {
          for (const child of kids(cell)) visit(child);
          flush();
        }
        return;
      }
      // Each cell is read by the same walk as the rest of the page, so what is hidden or left
      // out elsewhere is left out here, and gathered on the row's one line.
      const texts = [];
      for (const cell of cells) {
        line = '';
        inCell += 1;
        for (const child of kids(cell)) visit(child);
        inCell -= 1;
        texts.push(squeeze(line));
      }
      line = '';
      prefix = '';
      if (texts.some((t) => t)) push(texts.join(' | '));
      return;
    }
    if (tag === 'slot') {
      const assigned = node.assignedNodes({ flatten: true });
      for (const child of (assigned.length ? assigned : node.childNodes)) visit(child);
      return;
    }
    const heading = /^h[1-6]$/.test(tag) ? Number(tag[1]) : 0;
    const item = tag === 'li';
    const block = heading || item || BLOCK.has(tag);
    if (block) flush();
    if (heading) prefix = '#'.repeat(heading) + ' ';
    if (item) prefix = '  '.repeat(Math.max(0, depth - 1)) + '- ';
    if (tag === 'ul' || tag === 'ol') depth += 1;
    // An open shadow tree is what the element shows; its slots bring the element's own children in.
    for (const child of kids(node)) visit(child);
    if (tag === 'ul' || tag === 'ol') depth -= 1;
    if (block) flush();
  };

  const visit = (node) => {
    if (cut) return;
    if (kindOf(node) === 3) { line += node.nodeValue; return; }
    if (kindOf(node) !== 1) return;
    const tag = nameOf(node);
    if (SKIP.has(tag) || hidden(node)) return;
    if (level >= MAX_DEPTH) { deep = true; return; }
    level += 1;
    try { element(node, tag); } finally { level -= 1; }
  };

  if (document.body) visit(document.body);
  flush();

  const links = [];
  const seen = new Set();
  for (const a of document.links) {
    if (links.length >= 500) break;
    const href = a.href;
    if (!/^https?:/i.test(href) || href.length > 2048 || seen.has(href)) continue;
    seen.add(href);
    links.push([whole(clip(squeeze(a.innerText || a.textContent || ''), 200)), whole(href)]);
  }

  const root = document.documentElement;
  let html = root ? root.outerHTML : '';
  if (document.doctype) html = '<!DOCTYPE ' + document.doctype.name + '>\n' + html;
  const out = {
    title: whole(document.title),
    text: whole(lines.join('\n')),
    truncated: cut || deep,
    links,
    html_bytes: new TextEncoder().encode(html).length,
  };
  if (WANT_HTML) {
    out.html = whole(clip(html, MAX));
    out.html_truncated = html.length > MAX;
  }
  return JSON.stringify(out);
})()
