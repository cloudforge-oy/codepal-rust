// CodePal's helpers inside a page. They run in a JavaScript world of their own: the page's scripts
// can't see or change them. `codepalRecord` reports what the user does, for a recording.
var codepal = globalThis.codepal ?? (() => {
  "use strict";
  const clean = (s) => (s ?? "").replace(/\s+/g, " ").trim();
  const quote = (s) => `'${s.replace(/\\/g, "\\\\").replace(/'/g, "\\'")}'`;
  const visible = (el) => el.checkVisibility({ visibilityProperty: true });
  const tag = (el) => el.tagName.toLowerCase();
  const isText = (el) => tag(el) === "textarea" || el.isContentEditable ||
    (tag(el) === "input" && !/^(checkbox|radio|button|submit|reset|image|file|hidden|range|color)$/.test(el.type));

  // ---------------------------------------------------------------- roles and names
  const INPUT = { checkbox: "checkbox", radio: "radio", button: "button", submit: "button", reset: "button", image: "button",
    range: "slider", number: "spinbutton", search: "searchbox", text: "textbox", email: "textbox", tel: "textbox", url: "textbox" };
  const TAG = { button: "button", summary: "button", textarea: "textbox", img: "img", h1: "heading", h2: "heading", h3: "heading", h4: "heading",
    h5: "heading", h6: "heading", li: "listitem", ul: "list", ol: "list", nav: "navigation", main: "main", option: "option", table: "table",
    tr: "row", td: "cell", th: "columnheader", dialog: "dialog", p: "paragraph", article: "article", form: "form", progress: "progressbar" };
  function role(el) {
    const own = clean(el.getAttribute("role")).split(" ")[0];
    if (own) return own;
    const t = tag(el);
    if (t === "a" || t === "area") return el.hasAttribute("href") ? "link" : null;
    if (t === "input") return el.list ? "combobox" : INPUT[el.type] ?? null;
    if (t === "select") return el.multiple || el.size > 1 ? "listbox" : "combobox";
    return TAG[t] ?? null;
  }
  const FROM_TEXT = /^(button|link|heading|checkbox|radio|tab|menuitem|menuitemcheckbox|menuitemradio|option|switch|treeitem|cell|columnheader|rowheader|tooltip)$/;
  function name(el) {
    const by = clean(el.getAttribute("aria-labelledby"));
    if (by) {
      const text = clean(by.split(" ").map((id) => el.getRootNode().getElementById?.(id)?.textContent ?? "").join(" "));
      if (text) return text;
    }
    const t = tag(el);
    const label = clean(el.getAttribute("aria-label")) || clean([...(el.labels ?? [])].map((l) => l.innerText).join(" "));
    if (label) return label;
    if (t === "img" || t === "area" || (t === "input" && el.type === "image")) return clean(el.alt) || clean(el.title);
    if (t === "input" && /^(button|submit|reset)$/.test(el.type)) return clean(el.value) || { submit: "Submit", reset: "Reset" }[el.type] || "";
    if (FROM_TEXT.test(role(el) ?? "")) {
      const images = [...el.querySelectorAll("img[alt], [aria-label]")].map((i) => i.getAttribute("aria-label") ?? i.alt).join(" ");
      const text = clean(el.innerText) || clean(images);
      if (text) return text;
    }
    return clean(el.title) || clean(el.placeholder);
  }

  // ---------------------------------------------------------------- locators
  function* everything(root) {
    for (const el of root.querySelectorAll("*")) {
      yield el;
      if (el.shadowRoot) yield* everything(el.shadowRoot);
    }
  }
  function css(el) {
    if (el.id && !/\d{3,}|[:]/.test(el.id)) return `#${CSS.escape(el.id)}`;
    const parts = [];
    for (let e = el; e && e !== e.ownerDocument.documentElement; e = e.parentElement) {
      if (e.id && !/\d{3,}|[:]/.test(e.id)) { parts.unshift(`#${CSS.escape(e.id)}`); break; }
      const same = [...(e.parentElement?.children ?? [])].filter((s) => s.tagName === e.tagName);
      parts.unshift(tag(e) + (same.length > 1 ? `:nth-of-type(${same.indexOf(e) + 1})` : ""));
    }
    return parts.join(" > ");
  }
  /** Playwright code that finds the element, as a person would describe it. */
  function locator(el) {
    const short = (s) => s && s.length <= 100;
    const kinds = []; // [value of an element, code for a value, extra options]
    const id = el.getAttribute("data-testid");
    if (id) kinds.push([(e) => e.getAttribute("data-testid"), (v) => `getByTestId(${quote(v)})`, true]);
    const r = role(el);
    if (r && short(name(el))) {
      kinds.push([(e) => (role(e) === r ? name(e) : null), (v, x) => `getByRole('${r}', { name: ${quote(v)}${x ? ", exact: true" : ""} })`]);
    }
    const exact = (x) => (x ? ", { exact: true }" : "");
    const labelled = (e) => (e.labels?.length || e.hasAttribute("aria-label") || e.hasAttribute("aria-labelledby") ? name(e) : null);
    if (short(labelled(el))) kinds.push([labelled, (v, x) => `getByLabel(${quote(v)}${exact(x)})`]);
    if (short(el.placeholder)) kinds.push([(e) => e.placeholder, (v, x) => `getByPlaceholder(${quote(v)}${exact(x)})`]);
    const own = (e) => (e.childElementCount === 0 && !/^(script|style|input|textarea|select|option)$/.test(tag(e)) ? clean(e.textContent) : null);
    if (short(own(el))) kinds.push([own, (v, x) => `getByText(${quote(v)}${exact(x)})`]);
    const all = [...everything(document)].filter(visible);
    let fallback = null;
    for (const [value, code, whole] of kinds) {
      const wanted = value(el);
      if (!wanted) continue;
      // Playwright looks for part of the text in any case, unless told `exact`.
      const loose = all.filter((e) => value(e)?.toLowerCase().includes(wanted.toLowerCase()));
      if (!whole && loose.length === 1) return code(wanted, false);
      const strict = all.filter((e) => value(e) === wanted);
      if (strict.length === 1) return code(wanted, !whole);
      if (strict.includes(el)) fallback ??= `${code(wanted, !whole)}.nth(${strict.indexOf(el)})`;
    }
    return fallback ?? `locator(${quote(css(el))})`;
  }

  // ---------------------------------------------------------------- acting on elements
  const pause = (ms) => new Promise((r) => setTimeout(r, ms));
  const box = (el) => { const b = el.getBoundingClientRect(); return [b.x, b.y, b.width, b.height].join(); };
  const short = (el) => { const t = el.cloneNode(false).outerHTML; return t.length > 120 ? `${t.slice(0, 117)}…` : t; };
  /** Why the element can't be used now, or null. */
  async function blocked(el, need) {
    if (!el.isConnected) return "gone";
    if (!visible(el)) return "not visible";
    if (need.enabled && (el.matches(":disabled") || el.closest("[aria-disabled=true]"))) return "disabled";
    if (need.editable && (el.readOnly || el.getAttribute("aria-readonly") === "true")) return "read-only";
    if (need.still) {
      const before = box(el);
      await pause(40);
      if (!el.isConnected || box(el) !== before) return "moving";
    }
    return null;
  }
  /** The element something else covers this one with at its middle, or null. */
  function covered(el) {
    const r = [...el.getClientRects()].find((r) => r.width > 0 && r.height > 0);
    if (!r) return "nothing to click: it has no size";
    const mid = (a, b, max) => (Math.max(a, 0) + Math.min(b, max)) / 2;
    const [x, y] = [mid(r.left, r.right, innerWidth), mid(r.top, r.bottom, innerHeight)];
    let hit = document.elementFromPoint(x, y);
    while (hit?.shadowRoot) {
      const inner = hit.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === hit) break;
      hit = inner;
    }
    if (!hit) return "outside the window";
    for (let e = hit; e; e = e.parentElement ?? e.getRootNode().host) if (e === el) return null;
    if (el.contains(hit) || [...(el.labels ?? [])].some((l) => l.contains(hit)) || hit.closest("label")?.control === el) return null;
    return `covered by ${short(hit)}`;
  }
  const changed = (el) => {
    el.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  };
  /** Prepares a field for typing: "type" (everything in it is selected), or "done" when set here. */
  function fill(el, value) {
    if (tag(el) === "label" && el.control) el = el.control;
    if (tag(el) === "select") throw new Error("Element is a <select>; use command \"select\"");
    if (tag(el) === "input" && /^(date|time|datetime-local|month|week|color|range)$/.test(el.type)) {
      el.focus();
      el.value = value;
      if (el.value !== value) throw new Error(`Not a valid value for a field of type "${el.type}"`);
      changed(el);
      report(el, "fill", { value });
      return "done";
    }
    if (!isText(el)) throw new Error(`Element ${short(el)} can't be filled`);
    el.focus();
    if (el.isContentEditable) {
      const range = document.createRange();
      range.selectNodeContents(el);
      const s = getSelection();
      s.removeAllRanges();
      s.addRange(range);
    } else {
      el.select();
    }
    return "type";
  }
  const chosen = (el) => (el.multiple ? [...el.selectedOptions].map((o) => o.value) : el.value);
  function select(el, wanted) {
    if (tag(el) === "label" && el.control) el = el.control;
    if (tag(el) !== "select") throw new Error("Element is not a <select> element");
    const options = [...el.options];
    const found = wanted.map((w) => {
      const o = options.find((o) => o.value === w) ?? options.find((o) => clean(o.label) === clean(w));
      if (!o) throw new Error(`No option "${w}". Options: ${options.slice(0, 50).map((o) => clean(o.label)).join(", ")}`);
      return o;
    });
    if (el.multiple) for (const o of options) o.selected = found.includes(o);
    else found.at(-1).selected = true;
    changed(el);
    report(el, "selectOption", { value: chosen(el) });
  }
  function checked(el) {
    if (tag(el) === "label" && el.control) el = el.control;
    if (tag(el) === "input" && /^(checkbox|radio)$/.test(el.type)) return el.checked;
    const aria = el.getAttribute("aria-checked");
    if (aria === null) throw new Error("Not a checkbox or radio button");
    return aria === "true";
  }

  // ---------------------------------------------------------------- recording
  let last = [null, ""];
  function report(el, action, more) {
    if (typeof codepalRecord !== "function") return;
    try {
      // Looking a field up again for every letter would slow typing down.
      if (action !== "fill" || last[0] !== el) last = [el, locator(el)];
      codepalRecord(JSON.stringify({ action, locator: last[1], ...(window === top ? {} : { frame: location.href }), ...more }));
    } catch { /* the page is going away */ }
  }
  const target = (e) => { const t = e.composedPath()[0]; return t instanceof Element ? t : t?.parentElement ?? null; };
  const on = (type, f) => addEventListener(type, (e) => { const t = target(e); if (e.isTrusted && t) f(t, e); }, { capture: true, passive: true });
  const click = (action) => (t, e) => {
    const el = t.closest("a[href], button, input, select, textarea, summary, label, [role], [data-testid]") ?? t;
    // Choosing and typing are recorded by what they change; a click made with a key (detail 0) by the key.
    if (e.detail === 0 || el.control || isText(el) || tag(el) === "select" || (tag(el) === "input" && /^(checkbox|radio|file)$/.test(el.type))) return;
    report(el, action);
  };
  on("click", click("click"));
  on("dblclick", click("dblclick"));
  // Fields that ever held a password, also when the page shows it afterwards.
  const secrets = new WeakSet();
  const secret = (el) => {
    if (el.type === "password" || /password|one-time-code|cc-/.test(el.autocomplete ?? "")) secrets.add(el);
    return secrets.has(el);
  };
  on("focusin", (t) => { secret(t); });
  on("input", (t) => {
    const el = t.isContentEditable ? t.closest("[contenteditable]") ?? t : t;
    if (isText(el)) report(el, "fill", { value: el.isContentEditable ? el.innerText : el.value, secret: secret(el) });
  });
  on("change", (t) => {
    if (tag(t) === "select") report(t, "selectOption", { value: chosen(t) });
    else if (tag(t) !== "input") return;
    else if (t.type === "file") report(t, "setInputFiles", { files: [...t.files].map((f) => f.name) });
    else if (/^(checkbox|radio)$/.test(t.type)) report(t, t.checked ? "check" : "uncheck");
  });
  on("keydown", (t, e) => {
    const command = e.ctrlKey || e.metaKey;
    const space = e.key === " " && /^(button|summary)$/.test(tag(t));
    if (!space && !(command && e.key.length === 1) && !/^(Enter|Escape|Tab|Arrow\w+|F\d+)$/.test(e.key)) return;
    if (isText(t) && ((command && /^[acvxyz]$/i.test(e.key)) || (e.key === "Enter" && tag(t) !== "input") || /^Arrow/.test(e.key))) return;
    const keys = [command && "ControlOrMeta", e.altKey && "Alt", e.shiftKey && "Shift", e.key === " " ? "Space" : e.key].filter(Boolean).join("+");
    report(t, "press", { value: keys });
  });

  return { locator, blocked, covered, fill, select, checked };
})();
