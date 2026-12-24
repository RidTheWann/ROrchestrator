export const marked = {
  parse: (src = "") => String(src).replace(/[&<>]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;" }[c])),
  setOptions: () => {},
};
export default marked;
