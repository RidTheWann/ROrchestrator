// Text of the agent as elements. Nothing is ever taken as HTML.
const AgentText = (() => {
  "use strict";
  const { $, el, icon } = RO;
  const skip = { "data-i18n-skip": true };

  function link(href, ...children) {
    let url;
    try { url = new URL(href); } catch { return null; }
    return ["http:", "https:", "mailto:"].includes(url.protocol) ? el("a", { href: url.href, target: "_blank", rel: "noopener noreferrer", ...skip }, ...children) : null;
  }

  /** Code, bold, italic, links. What does not close stays as written. */
  function inline(text) {
    const out = [];
    const pattern = /(`+)([\s\S]*?[^`])\1(?!`)|\*\*(?=\S)([\s\S]*?\S)\*\*|~~(?=\S)([\s\S]*?\S)~~|(?<![\w*])\*(?=[^\s*])([^*\n]*?[^\s*])\*(?!\w)|(?<!\w)_(?=[^\s_])([^_\n]*?[^\s_])_(?!\w)|\[([^\]\n]+)\]\(([^\s)]+)(?:\s+"[^"]*")?\)|https?:\/\/[^\s<>()]+[^\s<>().,;:!?'"]/g;
    let at = 0;
    for (const m of text.matchAll(pattern)) {
      out.push(text.slice(at, m.index));
      at = m.index + m[0].length;
      if (m[2] !== undefined) out.push(el("code", {}, m[2].replace(/^ (.*) $/, "$1")));
      else if (m[3] !== undefined) out.push(el("strong", skip, ...inline(m[3])));
      else if (m[4] !== undefined) out.push(el("s", skip, ...inline(m[4])));
      else if (m[5] !== undefined || m[6] !== undefined) out.push(el("em", skip, ...inline(m[5] ?? m[6])));
      else if (m[7] !== undefined) out.push(link(m[8], ...inline(m[7])) ?? el("span", skip, ...inline(m[7]), " (", el("code", {}, m[8]), ")"));
      else out.push(link(m[0], m[0]) ?? m[0]);
    }
    out.push(text.slice(at));
    return out.filter((p) => p !== "");
  }

  const WORDS = new Set("abstract and as assert async await base bool boolean break case catch char class const continue crate def default defer del do double elif else elseif end enum except export extends extern false final finally float fn for foreach from func function global go goto if impl implements import in include instanceof int interface internal is lambda let local loop match mod module mut namespace new nil none None not null object or override package pass private protected pub public raise readonly ref repeat return self Self sealed static str string struct super switch template then this throw throws trait true True False try type typeof undefined union unless unsafe until use using val var virtual void when where while with yield select from insert update delete create table join on group by order limit values set into echo fi done esac param begin process".split(" "));
  const HASH = /^(py|python|sh|bash|zsh|shell|ya?ml|toml|rb|ruby|ps1|powershell|pwsh|dockerfile|make|makefile|ini|conf|r|perl|elixir|env)$/i;
  const DASH = /^(sql|lua|luau|haskell|ada)$/i;
  const PLAIN = /^(|text|txt|plain|plaintext|output|console|log|md|markdown|diff|patch)$/i;

  /** A little colour: comments, strings, numbers, keywords. */
  function colour(code, lang) {
    if (/^(diff|patch)$/i.test(lang)) {
      return code.split(/(?<=\n)/).map((l) => el("span", { class: l[0] === "+" ? "hl-add" : l[0] === "-" ? "hl-del" : l[0] === "@" ? "hl-c" : "", ...skip }, l));
    }
    if (PLAIN.test(lang) || code.length > 60000) return [code];
    const comment = HASH.test(lang) ? "#[^\\n]*" : DASH.test(lang) ? "--[^\\n]*" : /^(html?|xml|svg|vue|svelte)$/i.test(lang) ? "<!--[\\s\\S]*?-->" : "\\/\\/[^\\n]*|\\/\\*[\\s\\S]*?\\*\\/";
    const pattern = new RegExp(`(${comment})|("(?:[^"\\\\\\n]|\\\\.)*"|'(?:[^'\\\\\\n]|\\\\.)*'|\`(?:[^\`\\\\]|\\\\.)*\`)|(\\b\\d[\\w.]*\\b)|([A-Za-z_][\\w-]*)`, "g");
    const out = [];
    let at = 0;
    for (const m of code.matchAll(pattern)) {
      const kind = m[1] ? "hl-c" : m[2] ? "hl-s" : m[3] ? "hl-n" : WORDS.has(m[4]) ? "hl-k" : code[m.index + m[0].length] === "(" ? "hl-f" : "";
      if (!kind) continue;
      out.push(code.slice(at, m.index), el("span", { class: kind, ...skip }, m[0]));
      at = m.index + m[0].length;
    }
    out.push(code.slice(at));
    return out;
  }

  function block(code, lang = "") {
    return el("div", { class: "ag-code" },
      el("header", {}, el("span", skip, lang || "text"), el("button", { type: "button", "data-copy": code, title: "Copy", "aria-label": "Copy" }, icon("content_copy"))),
      el("pre", { tabindex: "0" }, el("code", {}, ...colour(code, lang))));
  }

  const ITEM = /^(\s*)([-*+]|\d{1,9}[.)])\s+(.*)$/;

  function blocks(lines) {
    const out = [];
    let i = 0;
    while (i < lines.length) {
      const line = lines[i];
      const fence = line.match(/^\s*(`{3,}|~{3,})\s*([^`\s]*)/);
      if (fence) {
        const body = [];
        for (i++; i < lines.length && !(lines[i].trim().startsWith(fence[1]) && /^[`~]+$/.test(lines[i].trim())); i++) body.push(lines[i]);
        i++;
        const indent = line.match(/^\s*/)[0].length;
        out.push(block(body.map((l) => l.slice(Math.min(indent, l.match(/^\s*/)[0].length))).join("\n"), fence[2]));
        continue;
      }
      if (!line.trim()) { i++; continue; }
      const heading = line.match(/^(#{1,6})\s+(.*?)\s*#*$/);
      if (heading) { out.push(el(heading[1].length < 3 ? "h3" : "h4", skip, ...inline(heading[2]))); i++; continue; }
      if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) { out.push(el("hr")); i++; continue; }
      if (/^\s*>/.test(line)) {
        const body = [];
        for (; i < lines.length && /^\s*>/.test(lines[i]); i++) body.push(lines[i].replace(/^\s*> ?/, ""));
        out.push(el("blockquote", skip, ...blocks(body)));
        continue;
      }
      if (line.includes("|") && /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/.test(lines[i + 1] ?? "") && lines[i + 1].includes("-")) {
        const cells = (l) => l.trim().replace(/^\||\|$/g, "").split(/(?<!\\)\|/).map((c) => c.trim().replace(/\\\|/g, "|"));
        const head = cells(line), rows = [];
        for (i += 2; i < lines.length && lines[i].includes("|") && lines[i].trim(); i++) rows.push(cells(lines[i]));
        out.push(el("div", { class: "ag-table" }, el("table", {},
          el("thead", {}, el("tr", {}, head.map((c) => el("th", skip, ...inline(c))))),
          el("tbody", {}, rows.map((r) => el("tr", {}, head.map((_, n) => el("td", skip, ...inline(r[n] ?? "")))))))));
        continue;
      }
      const first = line.match(ITEM);
      if (first) {
        const depth = first[1].length, ordered = /\d/.test(first[2]), items = [];
        while (i < lines.length) {
          const m = lines[i].match(ITEM);
          if (m && m[1].length <= depth + 1 && /\d/.test(m[2]) === ordered) {
            items.push([m[3]]);
            i++;
          } else if (items.length && lines[i].trim() && (/^\s{2,}/.test(lines[i]) && lines[i].match(/^\s*/)[0].length > depth)) {
            items.at(-1).push(lines[i].slice(Math.min(depth + 2, lines[i].match(/^\s*/)[0].length)));
            i++;
          } else if (!lines[i].trim() && (lines[i + 1]?.match(ITEM)?.[1].length >= depth || /^\s{2,}\S/.test(lines[i + 1] ?? ""))) {
            items.at(-1)?.push("");
            i++;
          } else break;
        }
        out.push(el(ordered ? "ol" : "ul", ordered && parseInt(first[2], 10) !== 1 ? { start: parseInt(first[2], 10) } : {}, items.map((body) => {
          const task = body[0].match(/^\[([ xX])\]\s+(.*)$/);
          if (task) body[0] = task[2];
          const [head, ...rest] = body;
          return el("li", { class: task ? "task" : null, ...skip }, task ? el("i", { class: task[1] === " " ? "box" : "box on" }) : null, ...inline(head), ...blocks(rest));
        })));
        continue;
      }
      const body = [];
      for (; i < lines.length && lines[i].trim() && !/^\s*(`{3,}|~{3,}|#{1,6}\s|>)/.test(lines[i]) && !(body.length && ITEM.test(lines[i])); i++) body.push(lines[i].trim());
      const text = [];
      body.forEach((l, n) => { if (n) text.push(el("br")); text.push(...inline(l)); });
      out.push(el("p", skip, ...text));
    }
    return out;
  }

  // Also right after the mark of a list.
  const FENCE = /^\s*(?:(?:[-*+]|\d{1,9}[.)])\s+)*(`{3,}|~{3,})/;
  /** Where the last block begins that more text can still change. Only a line at the edge, after an empty one and outside of code, is sure to begin a new block. */
  function edge(text, from) {
    let fence = "", empty = false, sure = from;
    for (let at = from, end; (end = text.indexOf("\n", at)) >= 0; at = end + 1) {
      const line = text.slice(at, end);
      if (fence) { if (line.trim().startsWith(fence) && /^[`~]+$/.test(line.trim())) fence = ""; continue; }
      if (empty && /^(?![\s>]|[-*+]\s|\d{1,9}[.)]\s)\S/.test(line)) sure = at;
      fence = line.match(FENCE)?.[1] || "";
      empty = !line.trim();
    }
    return sure;
  }

  /** Puts `text` into `node`. When it only got longer, what is finished stays as it is: a selection, the scrolling of code, and the work. */
  function fill(node, text) {
    text = text.replace(/\r\n?/g, "\n");
    let { was = "", at = 0, kept = 0 } = node.roText || {};
    if (!text.startsWith(was)) at = kept = 0;
    const pre = $("pre", node.lastElementChild || node), top = pre?.scrollTop, end = pre && pre.scrollHeight - pre.scrollTop - pre.clientHeight < 30, code = pre?.scrollHeight > pre?.clientHeight;
    while (node.childNodes.length > kept) node.lastChild.remove();
    const next = edge(text, at);
    if (next > at) node.append(...blocks(text.slice(at, next).split("\n")));
    kept = node.childNodes.length;
    node.append(...blocks(text.slice(next).split("\n")));
    node.roText = { was: text, at: next, kept };
    const now = code && $("pre", node.lastElementChild || node);
    if (now) now.scrollTop = end ? now.scrollHeight : top;
  }

  const render = (text) => blocks(text.replace(/\r\n?/g, "\n").split("\n"));
  return { render, fill, block, inline };
})();
