// In place of the database table where 9Router keeps thoughts that a service wants back. They stay
// in memory here, for as long as the bridge runs.
const kept = new Map();
const name = (kind, id) => JSON.stringify([kind, id]);
const DAY = 24 * 60 * 60 * 1000;

export function readThinking(kind, id) {
  const found = id && kept.get(name(kind, id));
  return found && found.until > Date.now() ? JSON.parse(found.value) : null;
}

/** `changes`: `[{ kind, id, value }]`, where a value of null forgets it. */
export function writeThinking(changes) {
  for (const { kind, id, value } of changes) {
    kept.delete(name(kind, id));
    const text = value === null ? "" : JSON.stringify(value);
    if (text && text.length < 1 << 21) kept.set(name(kind, id), { value: text, until: Date.now() + DAY });
  }
  while (kept.size > 2000) kept.delete(kept.keys().next().value);
  return changes.length > 0;
}

export default { readThinking, writeThinking };
