// Stands in for what 9Router uses at a terminal of its own, and for its database.
const nothing = new Proxy(function () {}, {
  get: (_, key) => (key === "then" || typeof key === "symbol" ? undefined : key === "__esModule" ? true : nothing),
  apply: () => undefined,
  construct: () => ({}),
});
module.exports = nothing;
