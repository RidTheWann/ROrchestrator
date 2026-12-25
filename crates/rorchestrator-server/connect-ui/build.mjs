import esbuild from "esbuild";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const vendorSrc = path.join(__dirname, "vendor", "src");
const vendorOpenSse = path.join(__dirname, "vendor", "open-sse");
const vendorRoot = path.join(__dirname, "vendor");
const shimsDir = path.join(__dirname, "shims");
const outDir = path.join(__dirname, "..", "ui");

function resolveWithExtensions(base) {
  const candidates = [
    base,
    `${base}.js`,
    `${base}.jsx`,
    `${base}.json`,
    `${base}.css`,
    path.join(base, "index.js"),
    path.join(base, "index.jsx"),
  ];
  for (const c of candidates) {
    if (fs.existsSync(c) && fs.statSync(c).isFile()) return c;
  }
  return null;
}

// The server writes its own name into the settings of apps and names its fields after it, and the
// dictionaries have the texts with that name. So the pages of 9Router must use it too. Addresses
// and the extension for VS Code, which is a product of 9Router, keep the name they have.
const KEEP_NAME = /https?:\/\/[^\s"'`<>]+|9Router for Github Copilot|9Router: Configure Server|9Router extension/;
const NAMES = { "9Router": "ROrchestrator", "9router": "rorchestrator" };
const renamed = (text) =>
  text.replace(new RegExp(`${KEEP_NAME.source}|9[Rr]outer`, "g"), (hit) => NAMES[hit] ?? hit);
// Only addresses and the package of 9Router.
const upstreamConfig = path.join(vendorSrc, "shared", "constants", "config.js");

// Where the page of 9Router asks the address of a tunnel itself. The Content-Security-Policy of the
// dashboard refuses that, and the page would say "Tunnel checking..." for ever.
const endpointPage = path.join(vendorSrc, "app", "(dashboard)", "dashboard", "endpoint");
const HEALTH_CHECKS = new Map([
  [path.join(endpointPage, "endpointPing.js"), ["fetch(`${url}/api/health`, "]],
  [path.join(endpointPage, "EndpointPageClient.js"), ["fetch(h, ", "fetch(healthUrl, "]],
]);
function askingTheServer(file, source) {
  const checks = HEALTH_CHECKS.get(file) || [];
  let out = source;
  for (const check of checks) {
    if (out.split(check).length !== 2) throw new Error(`${file}: expected "${check}" once. Look how 9Router checks a tunnel now`);
    out = out.replace(check, () => check.replace("fetch(", "tunnelHealth("));
  }
  // Each check that is left out of the list above would fail without a word.
  if (/\bfetch\([^)]*mode: "(no-)?cors"/.test(out)) throw new Error(`${file}: a request to another site, which the dashboard refuses`);
  return checks.length ? `import { tunnelHealth } from "connect-tunnel-health";\n${out}` : out;
}

const connectResolverPlugin = {
  name: "connect-resolver",
  setup(build) {
    const jsxRuntimePath = path.join(shimsDir, "jsx", "jsx-runtime.js");
    const jsxDevRuntimePath = path.join(shimsDir, "jsx", "jsx-dev-runtime.js");
    const reactDomShim = path.join(shimsDir, "react-dom.js");
    const i18nShim = path.join(shimsDir, "i18n-runtime.js");
    const nextLinkShim = path.join(shimsDir, "next-link.jsx");
    const nextImageShim = path.join(shimsDir, "next-image.jsx");
    const nextNavShim = path.join(shimsDir, "next-navigation.js");
    const osShim = path.join(shimsDir, "node-os.js");
    const uuidShim = path.join(shimsDir, "uuid.js");
    const markedShim = path.join(shimsDir, "marked.js");

    build.onResolve({ filter: /^connect-jsx\/jsx-runtime$/ }, () => ({ path: jsxRuntimePath }));
    build.onResolve({ filter: /^connect-jsx\/jsx-dev-runtime$/ }, () => ({ path: jsxDevRuntimePath }));

    build.onResolve({ filter: /^connect-tunnel-health$/ }, () => ({ path: path.join(shimsDir, "tunnel-health.js") }));

    build.onResolve({ filter: /^next\/link$/ }, () => ({ path: nextLinkShim }));
    build.onResolve({ filter: /^next\/image$/ }, () => ({ path: nextImageShim }));
    build.onResolve({ filter: /^next\/navigation$/ }, () => ({ path: nextNavShim }));
    build.onResolve({ filter: /^os$/ }, () => ({ path: osShim }));
    build.onResolve({ filter: /^uuid$/ }, () => ({ path: uuidShim }));
    build.onResolve({ filter: /^marked$/ }, () => ({ path: markedShim }));

    build.onResolve({ filter: /^react-dom$/ }, (args) => {
      if (args.importer === reactDomShim) return null;
      return { path: reactDomShim };
    });

    build.onResolve({ filter: /^@\/i18n\/runtime(\.js)?$/ }, () => ({ path: i18nShim }));

    build.onResolve({ filter: /^@\// }, (args) => {
      const target = path.join(vendorSrc, args.path.slice(2));
      const resolved = resolveWithExtensions(target);
      if (resolved) return { path: resolved };
      return null;
    });

    build.onResolve({ filter: /^open-sse\// }, (args) => {
      const target = path.join(vendorOpenSse, args.path.slice("open-sse/".length));
      const resolved = resolveWithExtensions(target);
      if (resolved) return { path: resolved };
      return null;
    });

    // Support relative package.json imports inside vendor
    build.onResolve({ filter: /package\.json$/ }, (args) => {
      if (args.importer.startsWith(vendorRoot)) {
        const candidate = path.resolve(path.dirname(args.importer), args.path);
        if (fs.existsSync(candidate)) return { path: candidate };
      }
      return null;
    });

    // Ensure .js files inside vendor that contain JSX are loaded as jsx
    build.onLoad({ filter: /\.(js|jsx)$/ }, async (args) => {
      if (!args.path.startsWith(vendorRoot) && !args.path.startsWith(shimsDir) && !args.path.startsWith(path.join(__dirname, "src"))) {
        return null;
      }
      const source = await fs.promises.readFile(args.path, "utf8");
      const isPage = args.path.startsWith(vendorSrc) && args.path !== upstreamConfig;
      const contents = isPage ? renamed(askingTheServer(args.path, source)) : source;
      return { contents, loader: "jsx" };
    });
  },
};

fs.mkdirSync(outDir, { recursive: true });

await esbuild.build({
  entryPoints: [path.join(__dirname, "src", "entry.jsx")],
  bundle: true,
  minify: true,
  format: "iife",
  platform: "browser",
  target: ["es2020"],
  jsx: "automatic",
  jsxImportSource: "connect-jsx",
  outfile: path.join(outDir, "connect.js"),
  loader: {
    ".js": "jsx",
    ".jsx": "jsx",
    ".json": "json",
    ".css": "css",
  },
  define: {
    // A browser has no `process`. Settings that are read by a name made at run time are never set.
    "process.env": "{}",
    "process.env.NODE_ENV": '"production"',
    "process.env.NEXT_PUBLIC_CLOUD_URL": '""',
    "process.env.CLAUDE_CLI_VERSION": '""',
    "process.env.FETCH_FRESH_RETRY": '""',
    global: "window",
  },
  plugins: [connectResolverPlugin],
  logLevel: "info",
});

// Ensure connect.css exists even if esbuild didn't emit one
const cssOut = path.join(outDir, "connect.css");
if (!fs.existsSync(cssOut)) {
  fs.writeFileSync(cssOut, "/* connect-ui styles */\n");
}
console.log("connect-ui built:", path.join(outDir, "connect.js"), "and", cssOut);
