// Standard output belongs to the answers, and what 9Router logs can hold parts of an account.
for (const name of ["log", "info", "warn", "error", "debug", "trace"]) console[name] = () => {};
