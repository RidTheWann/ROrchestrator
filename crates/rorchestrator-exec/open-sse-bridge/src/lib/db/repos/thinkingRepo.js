// In-memory thinkingRepo shim for open-sse thinking stores inside the standalone bridge.
const mem = new Map();

export function readThinking(scope, key) {
  return mem.get(`${scope}::${key}`) ?? null;
}

export function writeThinking(scope, key, value) {
  if (value === null || value === undefined) {
    mem.delete(`${scope}::${key}`);
    return;
  }
  if (mem.size > 4000) mem.delete(mem.keys().next().value);
  mem.set(`${scope}::${key}`, value);
}

export default { readThinking, writeThinking };
