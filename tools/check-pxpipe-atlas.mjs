// Run with a trusted local extraction of pxpipe-proxy@0.18.4. Only font data
// is embedded in the Rust app. No npm package is required to build or run it.
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { createHash } from "node:crypto";
import { deflateSync, gunzipSync, gzipSync, inflateSync } from "node:zlib";
import assert from "node:assert/strict";

const [dir, option] = process.argv.slice(2);
if (!dir || (option && option !== "--write")) throw Error("Usage: node tools/check-pxpipe-atlas.mjs <package> [--write]");
const load = file => readFileSync(resolve(dir,file));
const {name,version} = JSON.parse(load("package.json"));
assert.equal(name, "pxpipe-proxy");
assert.equal(version,"0.18.4");
const assets = new URL("../crates/rorchestrator-server/assets/pxpipe/", import.meta.url);
const ascii = readFileSync(new URL("spleen-5x8.bin",assets));
const font = await import(pathToFileURL(resolve(dir,"dist/core/atlas-gray.js")));
assert.equal(font.ATLAS_GRAY_NUM_GLYPHS,35501);
const pixels = Buffer.from(font.ATLAS_GRAY_PIXELS);
for (let i=0; i<95*40; i++) assert.equal(pixels[i],ascii[i>>3] & (128 >> (i%8)) ? 255 : 0);
const index = Buffer.alloc(65536 * 3);
const start = font.ATLAS_GRAY_OFFSETS[95];
for (let i=95; i<font.ATLAS_GRAY_NUM_GLYPHS; i++) {
  const offset = font.ATLAS_GRAY_OFFSETS[i] - start;
  assert.ok(offset >= 0 && offset < 0x7fffff);
  index.writeUIntLE(1 + offset + (font.ATLAS_GRAY_WIDE_FLAGS[i] << 23),font.ATLAS_GRAY_CODEPOINTS[i]*3,3);
}
const data = Buffer.concat([index,pixels.subarray(start)]);
const path = new URL("unifont-8.bin",assets);
const license = new URL("LICENSE-Unifont",assets);
if (option === "--write") {
  writeFileSync(path,deflateSync(data,{level:9}));
  writeFileSync(license,load("assets/UNIFONT_LICENSE.txt"));
}
assert.deepEqual(inflateSync(readFileSync(path)),data);
const normalize = b => b.toString().replaceAll("\r\n","\n");
assert.equal(normalize(readFileSync(license)),normalize(load("assets/UNIFONT_LICENSE.txt")));
console.log("35,501 grayscale glyphs and Unifont license verified.");

// Requests and what the package makes of them, for the Rust tests. The package runs on made-up
// messages only. Pages are kept as their size and a hash of their pixels.
const { transformAnthropicMessages } = await import(pathToFileURL(resolve(dir,"dist/core/library.js")));

function pageOf(data) {
  const png = Buffer.from(data, "base64"); let at = 8, head, colors; const parts = [];
  while (at < png.length) {
    const length = png.readUInt32BE(at), type = png.toString("latin1", at + 4, at + 8), body = png.subarray(at + 8, at + 8 + length); at += 12 + length;
    if (type === "IHDR") head = { w: body.readUInt32BE(0), h: body.readUInt32BE(4), bits: body[8], kind: body[9] };
    else if (type === "PLTE") colors = body; else if (type === "IDAT") parts.push(body);
  }
  const raw = inflateSync(Buffer.concat(parts)), rgb = Buffer.alloc(head.w * head.h * 3), channels = head.kind === 2 ? 3 : 1, stride = Math.ceil(head.w * head.bits * channels / 8) + 1;
  for (let y = 0, out = 0; y < head.h; y++) for (let x = 0; x < head.w; x++, out += 3) {
    const row = y * stride + 1;
    if (head.kind === 3) { const bit = x * head.bits, index = (raw[row + (bit >> 3)] >> (8 - head.bits - (bit & 7))) & ((1 << head.bits) - 1); colors.copy(rgb, out, index * 3, index * 3 + 3); }
    else if (head.kind === 2) raw.copy(rgb, out, row + x * 3, row + x * 3 + 3); else rgb.fill(raw[row + x], out, out + 3);
  }
  return `${head.w}x${head.h} ${createHash("sha256").update(rgb).digest("hex").slice(0, 16)}`;
}
const normalize2 = (v) => {
  if (Array.isArray(v)) return v.map(normalize2);
  if (!v || typeof v !== "object") return v;
  const out = Object.fromEntries(Object.entries(v).map(([k, x]) => [k, normalize2(x)]));
  if (v.type === "image" && v.source?.media_type === "image/png" && v.source.data.length > 140) out.source.data = pageOf(v.source.data);
  return out;
};

// Text of different kinds, the same on every run.
let seed = 7; const rnd = (n) => (seed = (seed * 48271) % 2147483647) % n, pick = (a) => a[rnd(a.length)];
const words = "the server reads settings from config.json and /etc/nginx/nginx.conf then calls getUserById with id 9f8e7d6c5b before v1.24.3 --verbose HTTP_PROXY=http://10.0.0.1:8080 returns 1,234,567 rows ORDER-1234 user@example.com USD1,250.00 MAX_RETRIES is 3 über 日本語 naïve → ✓ 😀 if (x) { return y; } https://example.com/a/b?c=1. DE89370400440532013000 3f2504e0-4f89-11d3-9a0c-0305e82c3301".split(" ");
const prose = (n) => { let s = ""; while (s.length < n) s += pick(words) + (rnd(14) ? " " : pick(["\n", "\n\n", "\n    ", ".\n\n\n\n\n", "  \n\t", "\n\t\tif x:\n"])); return s.slice(0, n).replace(/[\ud800-\udbff]$/, "."); };
const log = (n) => { let s = ""; for (let i = 0; s.length < n; i++) s += `2026-12-24T10:${String(i % 60).padStart(2, "0")}:00Z INFO request ${rnd(1e6)} took ${rnd(500)}ms\n`; return s; };
const json = (n) => { const list = []; while (JSON.stringify(list).length < n) list.push({ id: rnd(1e9), name: pick(words), tags: [pick(words)] }); return JSON.stringify(list, null, rnd(2) * 2); };
const cc = { type: "ephemeral" }, T = (text, more) => ({ type: "text", text, ...more });
const tool = (name, n) => ({ name, description: prose(n), input_schema: { type: "object", title: "x", description: "y", properties: { title: { type: "string", description: prose(200), format: "a".repeat(40) }, mode: { anyOf: [{ enum: ["a", "b"], description: "d" }, { type: "null" }] }, list: { type: "array", items: { type: "object", properties: { a: { type: "number", default: 1 } } } } }, required: ["title"], additionalProperties: false } });
const chat = (n, size, more = {}) => { const out = []; for (let i = 0; out.length < n; i++) {
  out.push({ role: "user", content: i % 3 ? [T(prose(rnd(size)))] : prose(1 + rnd(size)) });
  if (i % 2) { out.push({ role: "assistant", content: [T(prose(rnd(size))), { type: "tool_use", id: "t" + i, name: "Read", input: { path: pick(words), n: i } }] }, { role: "user", content: [{ type: "tool_result", tool_use_id: "t" + i, content: pick([prose, log, json])(rnd(size * 2)), ...(rnd(6) ? {} : { is_error: true }) }, ...(more.mark && i % 5 === 0 ? [T("go on", { cache_control: cc })] : [])] }); }
  out.push({ role: "assistant", content: prose(1 + rnd(size)) }); } out.length = n; if (out.at(-1).role !== "user") out.push({ role: "user", content: "What now?" }); return out; };
const identity = "You are Claude Code, Anthropic's official CLI for Claude.";
const system = (n) => [T("x-anthropic-billing-header: cc_version=2.1; cch=abc;"), T(identity, { cache_control: cc }), T(prose(n) + "\n<env>\nWorking directory: /home/demo\nPlatform: linux\n</env>\n<example>a</example>\n# Environment\n- OS: linux\n- Model: x\n# Style\n" + prose(500), { cache_control: { type: "ephemeral", scope: "global" } }), T("Today is Thursday.")];
const image = (n = 300) => ({ type: "image", source: { type: "base64", media_type: "image/jpeg", data: "A".repeat(n) } });
const one = (content) => [{ role: "user", content }], result = (content, more) => ({ type: "tool_result", tool_use_id: "a", content, ...more });
const F = "claude-fable-5", O = "claude-opus-5-5";
const cases = [
  ["latin result", F, { messages: one([result("Documentation ".repeat(2500))]) }],
  ["wide result", F, { messages: one([result("日本語".repeat(4000))]) }],
  ["spaced result", O, { messages: one([result("abc".repeat(3000))]) }],
  ["prose results", F, { messages: one([result(prose(26000)), result(prose(9000), { is_error: true }), result(prose(5000))]) }],
  ["result parts", O, { messages: one([result([T("short"), T(prose(12000), { cache_control: { ...cc, scope: "x" } }), image()]), T("Summarize")]) }],
  ["paged log", F, { messages: one([result(log(400000))]) }],
  ["paged json", O, { messages: one([result(json(420000))]) }],
  ["paged one line", F, { messages: one([result("0123456789".repeat(45000))]) }],
  ["many images", F, { messages: one([...Array(90).fill(image()), result(log(300000)), result(prose(20000))]) }],
  ["no room", F, { messages: one([...Array(95).fill(image()), result(prose(20000))]) }],
  ["empty lines", F, { messages: one([result("a\n\n\n\n\n\nb   \n".repeat(3000))]) }],
  ["markers in text", F, { messages: one([result("a↵b\n".repeat(5000) + "\u0001\u0002")]) }],
  ["system and tools", F, { model: F, system: system(30000), tools: [tool("Edit", 3000), tool("Bash", 6000), { type: "web_search_20260101", name: "web_search" }, { ...tool("Late", 100), defer_loading: true }], messages: one("Hello") }],
  ["system text", O, { system: identity + "\n\n" + prose(40000), messages: one([T("Hello", { cache_control: cc })]) }],
  ["system too short", F, { system: prose(3000), tools: [tool("A", 200)], messages: one("Hello") }],
  ["not worth it", F, { system: "字".repeat(26000), messages: one("Hello") }],
  ["no user", F, { system: system(30000), messages: [{ role: "assistant", content: prose(100) }] }],
  ["result first", F, { system: prose(30000), messages: [{ role: "user", content: [result("ok"), T("Hi")] }] }],
  ["history", F, { system: prose(100), messages: chat(41, 3000) }],
  ["history spaced", O, { messages: chat(77, 1500, { mark: true }) }],
  ["history and system", F, { system: system(28000), tools: [tool("Read", 2000)], messages: chat(66, 2500, { mark: true }) }],
  ["history and system spaced", O, { system: system(28000), messages: [{ role: "user", content: [T("<system-reminder>\nContents of /home/demo/CLAUDE.md (project):\n@pxpipe pin Answer briefly\n</system-reminder>"), T("Start the work on " + prose(5000))] }, ...chat(60, 2200).slice(1)] }],
  ["long history", F, { messages: chat(160, 9000) }],
  ["very long history", O, { system: system(26000), messages: chat(230, 24000) }],
  ["small history", F, { messages: chat(9, 9000) }],
  ["history with images", F, { messages: chat(40, 2500).map((m, i) => (i % 7 === 0 && Array.isArray(m.content) ? { ...m, content: [...m.content, image(4000)] } : m)) }],
  ["reminder at start", F, { messages: [{ role: "user", content: "<system-reminder>keep</system-reminder>\n" + prose(300) }, ...chat(40, 2500).slice(1)] }],
  ["compacted", F, { system: system(26000), messages: [{ role: "user", content: "old" }, { role: "assistant", content: [{ type: "compaction", content: "summary" }] }, ...chat(40, 2500)] }],
  ["compacted without system", F, { messages: [{ role: "user", content: "old" }, { role: "assistant", content: [{ type: "compaction", content: "summary" }] }, ...chat(40, 2500)] }],
  ["pins", F, { system: prose(200) + "\n> pxpipe pin From the system", messages: [{ role: "user", content: "@pxpipe pin Speak French" }, { role: "assistant", content: "@pxpipe 1 pinned" }, { role: "user", content: [T("@pxpipe pin " + "z".repeat(400) + "\nreal question"), result(prose(20000))] }, { role: "assistant", content: "ok" }, { role: "user", content: "@pxpipe pin two\n@pxpipe unpin 1\nGo" }] }],
  ["pins only", F, { messages: [{ role: "user", content: [result(prose(20000))] }, { role: "assistant", content: "x" }, { role: "user", content: [T("@pxpipe pin A"), T("@pxpipe unpin all\n@pxpipe pin B", { cache_control: cc })] }] }],
  ["unsupported shape", F, { messages: [null] }],
  ["old model", "claude-sonnet-4-5", { system: prose(30000), messages: chat(30, 2500) }],
];
process.env.PXPIPE_MODELS = "claude";
const made = [];
for (const [name, model, body] of cases) {
  const min = 25000, r = await transformAnthropicMessages({ body: new TextEncoder().encode(JSON.stringify(body)), model, options: { minCompressChars: min } });
  const { info } = r;
  made.push({ name, model, min, body, applied: r.applied, detail: r.detail ?? null, info: [info.compressedChars, info.imageCount, info.imagePixels ?? 0], ...(r.applied ? { out: normalize2(JSON.parse(new TextDecoder().decode(r.body))) } : {}) });
}
const file = new URL("../crates/rorchestrator-server/src/api/pxpipe/cases.json.gz", import.meta.url), text = JSON.stringify(made);
if (option === "--write") writeFileSync(file, gzipSync(text, { level: 9 }));
assert.equal(gunzipSync(readFileSync(file)).toString(), text);
console.log(made.length, "requests:", made.map((c) => `${c.name} ${c.applied ? c.info[1] : "-"}`).join(", "));
