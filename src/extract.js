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
  // What the keeper's own page shape leaves out (head, nav, footer, scripts, styles), and what has
  // no text of its own.
  const SKIP = new Set(['script', 'style', 'noscript', 'template', 'svg', 'canvas', 'iframe', 'object', 'embed', 'head',
    'nav', 'footer', 'meta', 'link', 'title', 'audio', 'video', 'picture', 'source', 'track', 'map', 'area',
    'select', 'datalist', 'textarea', 'img', 'input', 'progress', 'meter']);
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
    // An element that no part of the page shows has no style: a child of a closed shadow host that
    // none of its slots takes.
    return style.display === 'none' || style.display === '' || style.contentVisibility === 'hidden'
      || style.visibility === 'hidden' || style.visibility === 'collapse';
  };
  // What an element shows: an open shadow tree in place of its own children, and in a slot of that
  // tree the children it was given. One of those may be a slot again, and hidden.
  const kids = (node) => {
    if (shadowOf(node)) return childrenOf(shadowOf(node));
    const given = node instanceof HTMLSlotElement ? node.assignedNodes() : [];
    return given.length ? given : childrenOf(node);
  };

  // An <aside> is a sidebar or a piece of the text (a note, a footnote), and its place decides, by
  // the rule of the keeper's own page shape. In the main part of the page it is read, beside it it
  // is left out. The main part is <main> (or role=main), else an <article> that is not itself in
  // an <aside>. On a page that marks none, an <aside> is read unless more than three quarters of
  // its letters and digits stand in links, or the rest of the page is a script's empty shell.
  const isMain = (el) => nameOf(el) === 'main' || (attribute(el, 'role') || '').trim().toLowerCase() === 'main';
  const isArticle = (el) => nameOf(el) === 'article';
  const isAside = (el) => nameOf(el) === 'aside';
  const parentOf = ask(Node, 'parentNode');
  const slotOf = ask(Element, 'assignedSlot');
  const above = (node) => (kindOf(node) === 1 && slotOf(node)) || parentOf(node) || (node instanceof ShadowRoot ? node.host : null);
  const lies = (node, inside) => {
    for (let up = above(node); up; up = above(up)) {
      if (kindOf(up) === 1 && inside(up)) return true;
    }
    return false;
  };
  const findPart = (node, at) => {
    let part = null;
    if (at >= MAX_DEPTH) return part;
    for (const el of kids(node)) {
      if (kindOf(el) !== 1) continue;
      if (isMain(el)) return isMain;
      if (!part && isArticle(el) && !lies(el, isAside)) part = isArticle;
      const within = findPart(el, at + 1);
      if (within === isMain) return isMain;
      part = part || within;
    }
    return part;
  };
  const mostlyLinks = (aside) => {
    let all = 0;
    let linked = 0;
    const count = (node, inLink, at) => {
      if (kindOf(node) === 3) {
        const n = (node.nodeValue.match(/[\p{L}\p{Nd}]/gu) || []).length;
        all += n;
        if (inLink) linked += n;
        return;
      }
      if (kindOf(node) !== 1 || at >= MAX_DEPTH || SKIP.has(nameOf(node)) || hidden(node)) return;
      const link = inLink || (nameOf(node) === 'a' && attribute(node, 'href') !== null);
      for (const child of kids(node)) count(child, link, at + 1);
    };
    count(aside, false, level);
    return linked * 4 > all * 3;
  };
  let part; // what marks the main part, looked for when the first <aside> is met
  let unplaced = false; // an <aside> was read on a page that marks none
  let noneUnplaced = false; // read none there
  const beside = (aside) => {
    if (part === undefined) part = findPart(document.documentElement, 0);
    if (part) return !lies(aside, part);
    if (noneUnplaced || mostlyLinks(aside)) return true;
    unplaced = true;
    return false;
  };
  const leftOut = (el) => SKIP.has(nameOf(el)) || hidden(el) || (isAside(el) && beside(el));

  // Preformatted text keeps its spaces and line breaks. What is hidden in it, a gutter of line
  // numbers for one, is left out as anywhere else.
  const preText = (node) => {
    let out = '';
    const walk = (n, at) => {
      if (kindOf(n) === 3) { out += n.nodeValue; return; }
      if (kindOf(n) !== 1) return;
      if (leftOut(n)) return;
      if (nameOf(n) === 'br') { out += '\n'; return; }
      if (at >= MAX_DEPTH) { deep = true; return; }
      for (const child of kids(n)) walk(child, at + 1);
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
    const heading = /^h[1-6]$/.test(tag) ? Number(tag[1]) : 0;
    const item = tag === 'li';
    const block = heading || item || BLOCK.has(tag);
    if (block) flush();
    if (heading) prefix = '#'.repeat(heading) + ' ';
    if (item) prefix = '  '.repeat(Math.max(0, depth - 1)) + '- ';
    if (tag === 'ul' || tag === 'ol') depth += 1;
    for (const child of kids(node)) visit(child);
    if (tag === 'ul' || tag === 'ol') depth -= 1;
    if (block) flush();
  };

  const visit = (node) => {
    if (cut) return;
    if (kindOf(node) === 3) { line += node.nodeValue; return; }
    if (kindOf(node) !== 1) return;
    if (leftOut(node)) return;
    if (level >= MAX_DEPTH) { deep = true; return; }
    level += 1;
    try { element(node, nameOf(node)); } finally { level -= 1; }
  };

  const read = () => {
    lines.length = 0;
    line = '';
    prefix = '';
    size = 0;
    depth = 0;
    cut = false;
    deep = false;
    if (document.body) visit(document.body);
    flush();
    return { text: whole(lines.join('\n')), truncated: cut || deep };
  };
  // An empty shell is what the keeper takes for one here: a script that runs and no text at all, or
  // little text and few links. While the rest of the page is one, an <aside> is no sign that the
  // page is there: it stands beside what the script will build.
  const RUNS = /^(|module|(text|application)\/(x-)?(java|ecma)script|text\/(javascript1\.[0-5]|jscript|livescript))$/i;
  let body = read();
  if (unplaced && [...document.scripts].some((script) => RUNS.test(script.type.trim()))) {
    noneUnplaced = true;
    const rest = read();
    const bytes = new TextEncoder().encode(rest.text).length;
    if (!rest.truncated && (bytes === 0 || (bytes < 400 && document.links.length <= 2))) body = rest;
  }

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
    title: whole(clip(squeeze(document.title), 300)),
    text: body.text,
    truncated: body.truncated,
    links,
    html_bytes: new TextEncoder().encode(html).length,
  };
  if (WANT_HTML) {
    out.html = whole(clip(html, MAX));
    out.html_truncated = html.length > MAX;
  }
  return JSON.stringify(out);
})()
