// The registry of 9Router with the tables of ROrchestrator in it, so that both sides know the same
// services, models and efforts. Functions exist only there. The services in `providers.mjs` keep
// what 9Router has for them.
import theirs from "9router:registry";
import { PROVIDERS } from "./providers.mjs";

const isMap = (v) => v !== null && typeof v === "object" && !Array.isArray(v);
function overlay(old, ours) {
  if (isMap(ours) && ("$fn" in ours || "$re" in ours)) return old;
  if (old instanceof Set) return new Set(ours);
  if (Array.isArray(ours)) {
    const list = Array.isArray(old) ? old : [];
    const named = new Map(list.filter((x) => typeof x?.id === "string").map((x) => [x.id, x]));
    return ours.map((x, i) => overlay(typeof x?.id === "string" ? named.get(x.id) : list[i], x));
  }
  if (isMap(ours)) return Object.fromEntries(Object.entries(ours).map(([key, x]) => [key, overlay(isMap(old) ? old[key] : undefined, x)]));
  return ours;
}
const known = new Map(theirs.map((p) => [p.id, p]));
export default globalThis.rorchestrator.registry.map((p) => (PROVIDERS.includes(p.id) && known.get(p.id)) || overlay(known.get(p.id), p));
