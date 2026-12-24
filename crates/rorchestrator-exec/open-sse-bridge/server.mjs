import http from "node:http";
import { Readable } from "node:stream";
import { getExecutor } from "./open-sse/executors/index.js";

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

const PROVIDERS = [
  "claude",
  "opencode",
  "opencode-zen",
  "mimo-free",
  "mmf",
  "grok-web",
  "antigravity",
  "chatgpt-web",
  "deepseek-web",
];

// Exit cleanly when Rust closes our stdin pipe so no orphan process remains.
process.stdin.resume();
process.stdin.on("end", () => process.exit(0));
process.stdin.on("close", () => process.exit(0));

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
    if (result.url) {
      outHeaders["x-ro-exec-url"] = String(result.url);
    }

    res.writeHead(upstream.status || 502, outHeaders);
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
      if (!res.writableEnded) res.end();
    });
    nodeStream.pipe(res);
  } catch (err) {
    process.stderr.write(`[open-sse-bridge] execute error: ${err?.stack || err?.message || err}\n`);
    if (!res.headersSent) {
      sendJson(res, 502, { error: err?.message || String(err) });
    } else if (!res.writableEnded) {
      res.end();
    }
  } finally {
    res.off("close", onResClose);
  }
});

server.listen(0, "127.0.0.1", () => {
  const addr = server.address();
  const port = typeof addr === "object" && addr ? addr.port : 0;
  process.stdout.write(`READY ${port}\n`);
});
