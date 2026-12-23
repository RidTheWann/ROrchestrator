// Writes the provider tables in crates/rorchestrator-providers/assets from a 9Router checkout.
// It only imports data modules of that checkout and contacts nobody.
//   node tools/sync-9router.mjs C:/path/to/9router-master [--check]
// With --check nothing is written: it lists the tables that differ and exits with 1.
import fs from "node:fs";
import path from "node:path";
import { registerHooks } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";

const [dir, flag] = process.argv.slice(2);
const ROOT = path.resolve(dir || ".");
if (!dir || !fs.existsSync(path.join(ROOT, "open-sse/providers/registry/index.js"))) {
  console.error("Give the directory of a 9Router checkout.");
  process.exit(2);
}
const file = (p) => [p, `${p}.js`, path.join(p, "index.js")].find((c) => fs.existsSync(c) && fs.statSync(c).isFile());
registerHooks({
  resolve(spec, ctx, next) {
    let base;
    if (spec.startsWith("@/")) base = path.join(ROOT, "src", spec.slice(2));
    else if (spec.startsWith("open-sse/")) base = path.join(ROOT, spec);
    else if (spec.startsWith(".") && ctx.parentURL?.startsWith("file:")) base = path.resolve(path.dirname(fileURLToPath(ctx.parentURL)), spec);
    const found = base && file(base);
    return found ? { url: pathToFileURL(found).href, shortCircuit: true } : next(spec, ctx);
  },
  load(url, ctx, next) {
    if (!url.startsWith(pathToFileURL(ROOT).href + "/") || url.includes("/node_modules/") || !url.endsWith(".js")) return next(url, ctx);
    const source = fs.readFileSync(fileURLToPath(url), "utf8");
    // A few files are CommonJS.
    if (/\bmodule\.exports\b/.test(source) && !/^\s*(import|export)\s/m.test(source)) return next(url, ctx);
    return { format: "module", source, shortCircuit: true };
  },
});

delete process.env.SEARXNG_URL;
const out = fileURLToPath(new URL("../crates/rorchestrator-providers/assets/", import.meta.url));
// Functions in the registry are named policies; the Rust side matches on them.
const enc = (v) => {
  if (typeof v === "function") return { $fn: v.name };
  if (v instanceof Set) return [...v].map(enc);
  if (v instanceof RegExp) return { $re: v.source, flags: v.flags };
  if (Array.isArray(v)) return v.map(enc);
  if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).filter(([, x]) => x !== undefined).map(([k, x]) => [k, enc(x)]));
  return v;
};
let differ = 0;
const save = (name, value) => {
  const target = path.join(out, name);
  // Requests and links name this program.
  const text = (JSON.stringify(enc(value), null, 1) + "\n")
    .replaceAll(`"User-Agent": "9Router"`, `"User-Agent": "ROrchestrator"`)
    .replaceAll("utm_source=9router", "utm_source=rorchestrator");
  if (fs.existsSync(target) && fs.readFileSync(target, "utf8").replaceAll("\r\n", "\n") === text) return;
  differ++;
  if (flag !== "--check") fs.writeFileSync(target, text);
  console.log(`${name}: ${flag === "--check" ? "differs" : "updated"}`);
};

const { default: REGISTRY } = await import("open-sse/providers/registry/index.js");
const P = await import("open-sse/providers/index.js");
const C = await import("open-sse/providers/capabilities.js");
const PR = await import("open-sse/providers/pricing.js");
const CB = await import("open-sse/providers/codebuddyCatalog.js");

save("registry.json", REGISTRY);
save("providers.json", { providers: P.PROVIDERS, models: P.PROVIDER_MODELS, oauth: P.PROVIDER_OAUTH, media: P.PROVIDER_MEDIA });
save("capabilities.json", {
  default: C.DEFAULT_CAPABILITIES,
  models: C.MODEL_CAPABILITIES,
  providers: C.PROVIDER_CAPABILITIES,
  patterns: C.PATTERN_CAPABILITIES,
});
save("pricing.json", { models: PR.MODEL_PRICING, providers: PR.PROVIDER_PRICING, patterns: PR.PATTERN_PRICING });
save("codebuddy.json", {
  entries: Object.fromEntries(Object.keys(CB.CODEBUDDY_STATIC_CAPABILITIES).map((id) => [id, CB.getStaticCodeBuddyEntry("codebuddy-cn", id)])),
  published: Object.fromEntries(CB.CODEBUDDY_PROVIDER_IDS.map((p) => [p, CB.listCodeBuddyStaticModels(p)])),
  legacy: Object.fromEntries(CB.CODEBUDDY_PROVIDER_IDS.map((p) => [p, CB.getCodeBuddyLegacyPublishedModels(p)])),
});
if (!differ) console.log("Tables are up to date.");
process.exit(flag === "--check" && differ ? 1 : 0);
