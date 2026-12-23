// The globals of a codemode script. `host` holds CodePal's functions; everything crosses as JSON.
(host, tools, stored) => {
  "use strict";
  const { stringify, parse } = JSON;
  const waiting = new Map();
  let next = 0;
  const call = (kind, name, args) => new Promise((resolve, reject) => {
    const id = ++next;
    waiting.set(id, { resolve, reject });
    host.call(id, kind, name, stringify(args === undefined ? {} : args));
  });
  const show = (v) => (typeof v === "string" ? v : stringify(v) ?? String(v));
  const line = (...args) => host.out("console", args.map((a) => (a instanceof Error ? String(a.stack || a) : show(a))).join(" "));
  const Exit = {};
  const define = (name, value) => Object.defineProperty(globalThis, name, { value, enumerable: true });

  define("tools", Object.freeze(Object.fromEntries(tools.map((t) => [t.name, (args) => call("tool", t.name, args)]))));
  define("ALL_TOOLS", Object.freeze(tools.map((t) => Object.freeze({ name: t.name, description: t.description }))));
  define("text", (value) => host.out("text", show(value)));
  define("image", (value) => {
    const url = typeof value === "string" ? value : value?.image_url?.url ?? value?.image_url;
    const data = typeof url === "string" ? /^data:[^,]*;base64,(.*)$/s.exec(url)?.[1] : value?.type === "image" ? value.data : undefined;
    if (typeof data !== "string") throw new TypeError("image() expects a base64 data: URL, { image_url }, or an image block { type: \"image\", data, mimeType }");
    const problem = host.out("image", data);
    if (problem) throw new Error(problem);
  });
  define("console", Object.freeze({ log: line, info: line, warn: line, error: line, debug: line }));
  define("exit", () => { throw Exit; });
  define("load", (key) => { const v = stored.get(String(key)); return v === undefined ? undefined : parse(v); });
  define("store", (key, value) => {
    if (typeof key !== "string") throw new TypeError("store() expects a string key");
    const json = stringify(value);
    const problem = host.store(key, json ?? null);
    if (problem) throw new Error(problem);
    if (json === undefined) stored.delete(key); else stored.set(key, json);
  });
  define("searchTools", async (query, options) => {
    if (typeof query !== "string") throw new Error("searchTools() expects a query string");
    const limit = options?.limit ?? 8;
    if (!Number.isInteger(limit) || limit <= 0) throw new Error("searchTools() limit must be a positive integer");
    return parse(host.search(query, limit, options?.namespace == null ? null : String(options.namespace)));
  });
  define("describeTool", async (name) => tools.find((t) => t.name === name || t.raw === name)?.description);
  define("describeNamespace", async (name) => parse(host.namespace(String(name))) ?? undefined);

  return {
    settle(id, ok, json) {
      const w = waiting.get(id);
      waiting.delete(id);
      if (ok) w.resolve(json === undefined ? undefined : parse(json)); else w.reject(new Error(json));
    },
    run(script) {
      script().then(
        (value) => host.done(true, value === undefined ? null : show(value)),
        (error) => error === Exit ? host.done(true, null)
          : host.done(false, error instanceof Error ? `${error.name}: ${error.message}\n${error.stack ?? ""}`.trim() : `Error: ${show(error)}`),
      );
    },
  };
}
