// Stands in for modules of 9Router that have no place here: its database, terminal output, and
// the loader that installs npm packages while the program runs.
const nothing = new Proxy(function () {}, {
  get: (_, key) => (key === "then" || typeof key === "symbol" ? undefined : key === "__esModule" ? true : nothing),
  apply: () => undefined,
  construct: () => ({}),
});
module.exports = nothing;
