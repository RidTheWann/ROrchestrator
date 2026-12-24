import { AsyncLocalStorage } from "node:async_hooks";
import { once } from "node:events";
import http from "node:http";
import { createInterface } from "node:readline";
import { Readable } from "node:stream";
import { PROVIDERS } from "./providers.mjs";

// Never crash the bridge if a host pipe closes (e.g. GUI desktop app without a console).
process.stdout.on("error", () => {});
process.stderr.on("error", () => {});
// Keep stdout clean for the READY handshake; route console logs to stderr.
const _toStderr = (...args) => {
  try {
    process.stderr.write(`${args.map((a) => (typeof a === "string" ? a : String(a))).join(" ")}\n`);
  } catch {}
};
console.log = _toStderr;
console.info = _toStderr;
console.debug = _toStderr;

const BRIDGE_TOKEN = process.env.RO_BRIDGE_TOKEN || "";
const HOP_BY_HOP = new Set([
  "connection",
  "keep-alive",
  "proxy-authenticate",
  "proxy-authorization",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
  "content-length",
  // undici / wreq-js already decompress response streams; forwarding content-encoding
  // causes reqwest to attempt double-decompression and fail with a decode error (502).
  "content-encoding",
]);

// Exit cleanly when Rust closes our stdin pipe so no orphan process remains.
process.stdin.on("end", () => process.exit(0));
process.stdin.on("close", () => process.exit(0));

// The first line has the version and the tables of ROrchestrator. The code of 9Router reads them
// when it starts, so it starts after that, one after the other: its parts import each other.
const [tables] = await once(createInterface({ input: process.stdin }), "line");
process.stdin.resume();
globalThis.rorchestrator = { ...JSON.parse(tables), proxy: new AsyncLocalStorage() };
const { getExecutor } = await import("./open-sse/executors/index.js");
const { refreshTokenByProvider } = await import("./open-sse/services/tokenRefresh.js");
const oauth = await import("./src/lib/oauth/providers.js");

// Sign-ins and renewals. What 9Router would log can hold parts of an account.
const quiet = { debug() {}, info() {}, warn() {}, error() {}, log() {} };
const calls = {
  refresh: (a) => refreshTokenByProvider(a.provider, a.credentials, quiet),
  rejected: (a) => getExecutor(a.provider).refreshCredentials(a.credentials, quiet, a.proxy),
  authorize: (a) => oauth.generateAuthData(a.provider, a.redirect, a.meta),
  exchange: (a) => oauth.exchangeTokens(a.provider, a.code, a.redirect, a.verifier, a.state, a.meta),
  device: (a) => oauth.requestDeviceCode(a.provider, a.challenge, a.options),
  poll: (a) => oauth.pollForToken(a.provider, a.code, a.verifier, a.extra),
  flows: () => Object.fromEntries(Object.entries(oauth.PROVIDERS).map(([name, p]) => [name, p.flowType])),
};
/** An error as `ExecError` has it. */
const problem = (e) => ({ error: e?.message || String(e), name: e?.name, code: e?.cause?.code ?? e?.code, cause: e?.cause?.message });

function authorized(req) {
  if (!BRIDGE_TOKEN) return true;
  return req.headers["x-ro-bridge-token"] === BRIDGE_TOKEN;
}

function sendJson(res, status, data) {
  const payload = JSON.stringify(data);
  res.writeHead(status, {
    "content-type": "application/json",
    "content-length": Buffer.byteLength(payload),
  });
  res.end(payload);
}

function readJsonBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let total = 0;
    req.on("data", (c) => {
      total += c.length;
      if (total > 64 * 1024 * 1024) {
        reject(new Error("Request payload too large"));
        req.destroy();
        return;
      }
      chunks.push(c);
    });
    req.on("end", () => {
      try {
        resolve(JSON.parse(Buffer.concat(chunks).toString("utf8")));
      } catch (e) {
        reject(new Error(`Invalid JSON body: ${e.message}`));
      }
    });
    req.on("error", reject);
  });
}

const server = http.createServer(async (req, res) => {
  if (!authorized(req)) {
    sendJson(res, 401, { error: "Unauthorized bridge request" });
    return;
  }

  if (req.method === "GET" && req.url === "/health") {
    sendJson(res, 200, { ok: true, providers: PROVIDERS });
    return;
  }

  if (req.method === "POST" && req.url === "/call") {
    try {
      const { call, args } = await readJsonBody(req);
      if (!Object.hasOwn(calls, call)) throw new Error("Unknown call");
      sendJson(res, 200, { done: (await globalThis.rorchestrator.proxy.run(args.proxy, () => calls[call](args))) ?? null });
    } catch (e) {
      sendJson(res, 500, problem(e));
    }
    return;
  }

  if (req.method !== "POST" || req.url !== "/execute") {
    sendJson(res, 404, { error: "Not found" });
    return;
  }

  const abortController = new AbortController();
  // Only abort when the *response* socket closes prematurely.
  // Listening on req "close" aborts immediately after reading the POST body on Node HTTP!
  const onResClose = () => {
    if (!res.writableEnded) abortController.abort();
  };
  res.on("close", onResClose);

  try {
    const payload = await readJsonBody(req);
    const {
      provider,
      model,
      body,
      stream = true,
      credentials = {},
      clientHeaders = {},
      proxy = null,
      sessionId = "",
      clientTool = "",
      overrides = null,
      buffersJson = false,
    } = payload || {};

    if (!provider) {
      sendJson(res, 400, { error: "Missing provider" });
      return;
    }

    const executor = getExecutor(provider);
    const mergedCreds = {
      ...(credentials && typeof credentials === "object" ? credentials : {}),
      rawHeaders: clientHeaders && typeof clientHeaders === "object" ? clientHeaders : {},
    };

    const result = await executor.execute({
      model,
      body,
      stream,
      credentials: mergedCreds,
      signal: abortController.signal,
      proxyOptions: proxy && typeof proxy === "object" && Object.keys(proxy).length > 0 ? proxy : null,
      providerSessionId: sessionId || undefined,
      clientTool: clientTool || undefined,
      providerOverrides: overrides && typeof overrides === "object" ? overrides : null,
      ...(buffersJson && !PROVIDERS.includes(provider) ? { clientRequestedStreaming: false } : {}),
    });

    const upstream = result?.response;
    if (!upstream) {
      sendJson(res, 502, { error: `Executor ${provider} returned no response` });
      return;
    }

    const outHeaders = {};
    if (upstream.headers?.forEach) {
      upstream.headers.forEach((value, key) => {
        const lower = key.toLowerCase();
        if (!HOP_BY_HOP.has(lower)) outHeaders[lower] = value;
      });
    }
    // What was sent goes first, for the details of a request. The answer follows.
    const sent = Buffer.from(JSON.stringify({ url: String(result.url || ""), headers: result.headers ?? null, body: result.transformedBody ?? null }));
    outHeaders["x-ro-sent"] = String(sent.length);

    res.writeHead(upstream.status || 502, outHeaders);
    res.write(sent);
    if (!upstream.body) {
      res.end();
      return;
    }

    const nodeStream =
      typeof upstream.body.getReader === "function"
        ? Readable.fromWeb(upstream.body)
        : upstream.body;
    nodeStream.on("error", (err) => {
      process.stderr.write(`[open-sse-bridge] stream error: ${err?.message || err}\n`);
      // An answer that broke off must not look like a whole one.
      res.destroy();
    });
    // Nobody reads any more: the service must stop as well.
    res.on("close", () => nodeStream.destroy());
    nodeStream.pipe(res);
  } catch (err) {
    process.stderr.write(`[open-sse-bridge] execute error: ${err?.stack || err?.message || err}\n`);
    if (!res.headersSent) {
      res.setHeader("x-ro-failed", "1");
      sendJson(res, 502, problem(err));
    } else if (!res.writableEnded) {
      res.end();
    }
  }
});

server.listen(0, "127.0.0.1", () => {
  const addr = server.address();
  const port = typeof addr === "object" && addr ? addr.port : 0;
  process.stdout.write(`READY ${port}\n`);
});
