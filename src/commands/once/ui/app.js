/* Ino console. The page talks only to this local console, which holds the
 * server key and forwards each call. Server-supplied text is always inserted
 * with textContent or attributes, never as HTML. */
(() => {
  "use strict";

  const SVG_NS = "http://www.w3.org/2000/svg";
  const NAME_PATTERN = /^[A-Za-z_][A-Za-z0-9_]*$/;
  const POLL_MS = 15000;
  const FOLLOW_MS = 3000;
  const RESTART_WAIT_MS = 90000;

  const ICONS = {
    eye: "M2 12s3.6-6.5 10-6.5S22 12 22 12s-3.6 6.5-10 6.5S2 12 2 12Z M12 9.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 0 0 0-5Z",
    eyeOff: "M3 3l18 18 M10.6 6.1A10 10 0 0 1 12 5.5c6.5 0 10 6.5 10 6.5a17 17 0 0 1-3.1 3.7 M6.3 6.8A17 17 0 0 0 2 12s3.5 6.5 10 6.5c1.7 0 3.2-.4 4.5-1 M9.9 9.9a2.5 2.5 0 0 0 3.6 3.6",
    copy: "M9 9h10v11H9z M5 15V5h10",
    x: "M6 6l12 12 M18 6L6 18",
    plus: "M12 5v14 M5 12h14",
    play: "M8 5.5v13l10.5-6.5z",
    stop: "M7 7h10v10H7z",
    refresh: "M20 12a8 8 0 1 1-2.3-5.6 M20 4v4.5h-4.5",
  };

  const params = new URLSearchParams(location.search);
  const token = params.get("token") || sessionStorage.getItem("ino.console-token") || "";
  if (params.has("token")) {
    sessionStorage.setItem("ino.console-token", token);
    history.replaceState(null, "", "/");
  }

  const state = {
    apps: [],
    filter: "all",
    query: "",
    selected: null,
    detail: null,
    tab: "env",
    env: null,
    logs: { tail: 100, follow: false, timer: null },
    exec: { history: [], last: null },
  };

  const $ = (id) => document.getElementById(id);
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const appPath = (host) => `/apps/${encodeURIComponent(host)}`;
  const plural = (count, word) => `${count} ${word}${count === 1 ? "" : "s"}`;

  // ---------- DOM helpers ----------

  function el(tag, props = {}, ...children) {
    const node = document.createElement(tag);
    for (const [key, value] of Object.entries(props)) {
      if (value === undefined || value === null || value === false) continue;
      if (key === "class") node.className = value;
      else if (key === "text") node.textContent = value;
      else if (key === "value" || key === "checked") node[key] = value;
      else if (key.startsWith("on")) node.addEventListener(key.slice(2), value);
      else if (value === true) node.setAttribute(key, "");
      else node.setAttribute(key, String(value));
    }
    for (const child of children.flat()) {
      if (child === undefined || child === null || child === false) continue;
      node.append(child instanceof Node ? child : document.createTextNode(String(child)));
    }
    return node;
  }

  function icon(name) {
    const svg = document.createElementNS(SVG_NS, "svg");
    const attributes = {
      viewBox: "0 0 24 24",
      width: 16,
      height: 16,
      fill: "none",
      stroke: "currentColor",
      "stroke-width": 1.8,
      "stroke-linecap": "round",
      "stroke-linejoin": "round",
      "aria-hidden": "true",
    };
    for (const [attribute, value] of Object.entries(attributes)) {
      svg.setAttribute(attribute, String(value));
    }
    const path = document.createElementNS(SVG_NS, "path");
    path.setAttribute("d", ICONS[name]);
    svg.append(path);
    return svg;
  }

  /** Replaces a node's children. Conditional slots that evaluate to null are left out. */
  function fill(node, ...children) {
    node.replaceChildren(...children.filter((child) => child !== null && child !== undefined && child !== false));
  }

  function fact(label, value, mono) {
    return el(
      "div",
      { class: "fact" },
      el("dt", {}, label),
      el("dd", { class: mono ? "mono" : "" }, value),
    );
  }

  function toast(message, kind = "ok") {
    const node = el("div", { class: "toast", role: "status", "data-kind": kind, text: message });
    $("toasts").append(node);
    setTimeout(() => node.classList.add("leaving"), 4200);
    setTimeout(() => node.remove(), 4600);
  }

  function setLink(level, text) {
    $("link-state").dataset.state = level;
    $("link-text").textContent = text;
  }

  // ---------- API ----------

  class ApiError extends Error {
    constructor(status, code, message) {
      super(message);
      this.status = status;
      this.code = code;
    }
  }

  async function api(path, { method = "GET", body } = {}) {
    const headers = { "x-ino-token": token };
    const init = { method, headers, cache: "no-store" };
    if (body !== undefined) {
      headers["content-type"] = "application/json";
      init.body = JSON.stringify(body);
    }
    let response;
    try {
      response = await fetch(`/api/v1${path}`, init);
    } catch {
      throw new ApiError(0, "console_offline", "The console stopped responding. Check the terminal running ino once server ui.");
    }
    const text = await response.text();
    let data = null;
    if (text) {
      try {
        data = JSON.parse(text);
      } catch {
        data = null;
      }
    }
    if (!response.ok) {
      const error = (data && data.error) || {};
      throw new ApiError(
        response.status,
        error.code || `http_${response.status}`,
        error.message || response.statusText || "The request failed.",
      );
    }
    return data;
  }

  function linkLevelFor(error) {
    switch (error.code) {
      case "console_offline":
        return ["error", "Console offline"];
      case "server_unreachable":
        return ["warn", "Server unreachable"];
      case "unauthorized":
        return ["error", "Key rejected by server"];
      case "console_session":
        return ["error", "Reopen the link from your terminal"];
      default:
        return ["ok", "Connected"];
    }
  }

  function reportError(error, { quiet = false } = {}) {
    const [level, text] = linkLevelFor(error);
    setLink(level, text);
    if (!quiet) toast(error.message || "Something went wrong.", "error");
  }

  /** The server replaced itself while the request was in flight. Wait for it to answer again. */
  async function waitForServer() {
    setLink("warn", "Server restarting…");
    const started = Date.now();
    while (Date.now() - started < RESTART_WAIT_MS) {
      await sleep(2000);
      try {
        await api("/apps");
        setLink("ok", "Connected");
        return true;
      } catch {
        // Keep waiting until the replacement container answers.
      }
    }
    setLink("error", "Server did not come back");
    return false;
  }

  async function recoverFromRestart(error) {
    if (error.code !== "server_unreachable") return false;
    if (await waitForServer()) {
      toast("The server restarted and is answering again.");
      await refreshAll();
    }
    return true;
  }

  // ---------- Loading ----------

  async function loadSession() {
    try {
      const response = await fetch("/_console/session", {
        headers: { "x-ino-token": token },
        cache: "no-store",
      });
      if (!response.ok) return;
      const data = await response.json();
      $("server-line").textContent = `Managing ${data.server}`;
    } catch {
      // The tagline stays generic; the link indicator reports real failures.
    }
  }

  async function pulse() {
    try {
      const response = await fetch("/up", { headers: { "x-ino-token": token }, cache: "no-store" });
      if (response.status === 401) {
        setLink("error", "Reopen the link from your terminal");
        return;
      }
      if (!response.ok) {
        setLink("warn", "Server unreachable");
        return;
      }
    } catch {
      setLink("error", "Console offline");
      return;
    }
    await loadApps({ quiet: true });
  }

  async function loadApps({ quiet = false } = {}) {
    try {
      const apps = await api("/apps");
      state.apps = apps;
      setLink("ok", "Connected");
      renderRail();
      if (state.selected && state.detail) {
        const summary = apps.find((app) => app.host === state.selected);
        if (summary) {
          Object.assign(state.detail, summary);
          renderHeader();
          if (state.tab === "overview") renderDetail();
        } else {
          toast(`${state.detail.name} is no longer on the server.`, "warn");
          clearSelection();
        }
      }
    } catch (error) {
      reportError(error, { quiet });
    }
  }

  async function refreshSelected() {
    const host = state.selected;
    if (!host) return;
    try {
      const detail = await api(appPath(host));
      if (state.selected !== host) return;
      state.detail = detail;
      renderDetail();
    } catch (error) {
      if (!(await recoverFromRestart(error))) reportError(error);
    }
  }

  async function refreshAll() {
    await loadApps({ quiet: true });
    await refreshSelected();
  }

  // ---------- Rail ----------

  function versionOf(image) {
    const leaf = image.split("@")[0].split("/").pop() || "";
    const colon = leaf.lastIndexOf(":");
    return colon === -1 ? "latest" : leaf.slice(colon + 1);
  }

  function appCard(app) {
    return el(
      "li",
      {},
      el(
        "button",
        {
          class: "app-card",
          type: "button",
          "aria-current": String(app.host === state.selected),
          onclick: () => selectApp(app.host),
        },
        el("span", { class: "bloom", "data-running": String(app.running), "aria-hidden": "true" }),
        el(
          "span",
          { class: "app-text" },
          el("span", { class: "name" }, app.name, app.isServer ? el("span", { class: "tag" }, "server") : null),
          el("span", { class: "host" }, app.host),
        ),
        el("span", { class: "version" }, versionOf(app.image)),
      ),
    );
  }

  function renderRail() {
    const running = state.apps.filter((app) => app.running).length;
    $("count-all").textContent = String(state.apps.length);
    $("count-running").textContent = String(running);
    $("count-stopped").textContent = String(state.apps.length - running);

    const query = state.query.trim().toLowerCase();
    const visible = state.apps
      .filter((app) => state.filter === "all" || (state.filter === "running") === app.running)
      .filter((app) => {
        if (!query) return true;
        return [app.name, app.host, app.image].some((field) => field.toLowerCase().includes(query));
      })
      .sort((a, b) => Number(a.isServer) - Number(b.isServer) || a.name.localeCompare(b.name) || a.host.localeCompare(b.host));

    $("app-list").replaceChildren(...visible.map(appCard));
    const empty = $("rail-empty");
    empty.hidden = visible.length > 0;
    empty.textContent = state.apps.length === 0
      ? "No apps yet. Plant one with New app."
      : "Nothing matches this view.";
  }

  // ---------- Selection and header ----------

  function selectApp(host) {
    state.selected = host;
    state.detail = null;
    state.env = null;
    $("welcome").hidden = true;
    $("detail").hidden = false;
    $("detail-eyebrow").textContent = "App";
    $("detail-name").textContent = host;
    $("detail-url").removeAttribute("href");
    $("detail-url").textContent = "";
    $("detail-status").textContent = "";
    $("detail-status").removeAttribute("data-running");
    $("panel").replaceChildren(el("p", { class: "muted" }, "Loading…"));
    renderRail();
    loadSelection(host);
  }

  async function loadSelection(host) {
    try {
      const [detail, environment] = await Promise.all([
        api(appPath(host)),
        api(`${appPath(host)}/env`),
      ]);
      if (state.selected !== host) return;
      state.detail = detail;
      state.env = makeEditor(environment);
      renderDetail();
    } catch (error) {
      if (state.selected === host) reportError(error);
    }
  }

  function clearSelection() {
    state.selected = null;
    state.detail = null;
    state.env = null;
    syncFollow();
    $("detail").hidden = true;
    $("welcome").hidden = false;
    renderRail();
  }

  function renderHeader() {
    const detail = state.detail;
    if (!detail) return;
    $("detail-eyebrow").textContent = detail.isServer ? "Ino server" : "App";
    $("detail-name").textContent = detail.name;
    const link = $("detail-url");
    if (detail.url) {
      link.href = detail.url;
      link.textContent = detail.url.replace(/^https?:\/\//, "");
    } else {
      link.removeAttribute("href");
      link.textContent = `${detail.host} · no public address`;
    }
    const status = $("detail-status");
    status.dataset.running = String(detail.running);
    status.textContent = detail.running ? "Running" : "Stopped";
  }

  function renderDetail() {
    const detail = state.detail;
    if (!detail) return;
    renderHeader();
    document.querySelectorAll(".tab").forEach((tab) => {
      tab.setAttribute("aria-selected", String(tab.dataset.tab === state.tab));
    });
    const panel = $("panel");
    syncFollow();
    switch (state.tab) {
      case "overview":
        return renderOverview(panel, detail);
      case "logs":
        return renderLogs(panel);
      case "console":
        return renderConsole(panel, detail);
      case "settings":
        return renderSettings(panel, detail);
      default:
        return state.env ? renderEnv(panel, detail) : undefined;
    }
  }

  // ---------- Environment ----------

  let rowSeq = 0;

  function newRow(key = "", value = "") {
    rowSeq += 1;
    return { id: rowSeq, key, value, error: "", nodes: null };
  }

  function makeEditor(data, reveal = false) {
    const entries = Object.entries(data.env || {}).sort(([a], [b]) => a.localeCompare(b));
    return {
      original: Object.fromEntries(entries),
      reserved: new Set(data.reserved || []),
      rows: entries.map(([key, value]) => newRow(key, value)),
      reveal,
      saving: false,
    };
  }

  /** Validates every row and reports what would be saved. */
  function analyze(editor) {
    const counts = new Map();
    for (const row of editor.rows) {
      if (row.key) counts.set(row.key, (counts.get(row.key) || 0) + 1);
    }
    const env = {};
    let problems = 0;
    for (const row of editor.rows) {
      let message = "";
      const blank = row.key === "" && row.value === "";
      if (!blank) {
        if (!row.key) message = "Give this variable a name.";
        else if (row.key.length > 128 || !NAME_PATTERN.test(row.key)) {
          message = "Use letters, digits and underscores, and do not start with a digit.";
        } else if (editor.reserved.has(row.key)) message = "Ino manages this one, so it cannot be set here.";
        else if (counts.get(row.key) > 1) message = "This name appears more than once.";
        else if (row.value.includes("\u0000")) message = "Values cannot contain NUL characters.";
      }
      row.error = message;
      if (message) problems += 1;
      else if (row.key) env[row.key] = row.value;
    }
    const changes = countChanges(editor.original, env);
    return { env, problems, changes };
  }

  function countChanges(original, env) {
    const keys = new Set([...Object.keys(original), ...Object.keys(env)]);
    let changed = 0;
    for (const key of keys) {
      if (original[key] !== env[key]) changed += 1;
    }
    return changed;
  }

  function rowIsDirty(editor, row) {
    if (!row.key) return row.value !== "";
    return editor.original[row.key] !== row.value;
  }

  function refreshEnv() {
    const editor = state.env;
    if (!editor || !$("env-list")) return;
    const result = analyze(editor);
    for (const row of editor.rows) {
      const nodes = row.nodes;
      if (!nodes) continue;
      nodes.error.textContent = row.error;
      nodes.root.classList.toggle("invalid", Boolean(row.error));
      nodes.root.classList.toggle("dirty", !row.error && rowIsDirty(editor, row));
    }
    const summary = $("env-summary");
    if (result.problems) {
      summary.textContent = `${plural(result.problems, "line")} to fix`;
    } else if (result.changes) {
      summary.replaceChildren(
        el("strong", {}, String(result.changes)),
        ` unsaved ${result.changes === 1 ? "change" : "changes"}`,
      );
    } else {
      summary.textContent = "Everything is saved.";
    }
    summary.dataset.dirty = String(result.changes > 0 && result.problems === 0);
    const running = state.detail ? state.detail.running : false;
    $("env-save").disabled = result.problems > 0 || result.changes === 0 || editor.saving || !running;
    $("env-discard").disabled = result.changes === 0 || editor.saving;
  }

  function buildRow(editor, row) {
    const keyInput = el("input", {
      class: "key",
      value: row.key,
      placeholder: "NAME",
      spellcheck: "false",
      autocomplete: "off",
      autocapitalize: "off",
      "aria-label": "Variable name",
      oninput: (event) => {
        row.key = event.target.value;
        refreshEnv();
      },
    });
    const valueInput = el("input", {
      type: editor.reveal ? "text" : "password",
      value: row.value,
      placeholder: "value",
      spellcheck: "false",
      autocomplete: "off",
      autocapitalize: "off",
      "aria-label": "Variable value",
      oninput: (event) => {
        row.value = event.target.value;
        refreshEnv();
      },
    });
    const revealButton = el(
      "button",
      {
        class: "icon-btn",
        type: "button",
        title: "Show or hide this value",
        "aria-label": "Show or hide this value",
        onclick: () => {
          valueInput.type = valueInput.type === "password" ? "text" : "password";
          revealButton.querySelector("path").setAttribute("d", valueInput.type === "password" ? ICONS.eye : ICONS.eyeOff);
        },
      },
      icon("eye"),
    );
    const root = el(
      "div",
      { class: "env-row" },
      el("div", { class: "field-control" }, keyInput),
      el("div", { class: "field-control value" }, valueInput, revealButton),
      el(
        "div",
        { class: "actions" },
        el("button", {
          class: "icon-btn",
          type: "button",
          title: "Copy value",
          "aria-label": "Copy value",
          onclick: () => copyText(row.value),
        }, icon("copy")),
        el("button", {
          class: "icon-btn danger",
          type: "button",
          title: "Remove variable",
          "aria-label": "Remove variable",
          onclick: () => removeEnvRow(row.id),
        }, icon("x")),
      ),
      el("p", { class: "row-error", "aria-live": "polite" }),
    );
    row.nodes = { root, keyInput, valueInput, error: root.querySelector(".row-error") };
    return root;
  }

  function renderEnvRows() {
    const editor = state.env;
    const list = $("env-list");
    if (!editor || !list) return;
    if (editor.rows.length === 0) {
      list.replaceChildren(el("div", { class: "env-empty" }, "No variables yet. Add one, or paste a .env file."));
    } else {
      list.replaceChildren(...editor.rows.map((row) => buildRow(editor, row)));
    }
    refreshEnv();
  }

  function addEnvRow() {
    const row = newRow();
    state.env.rows.push(row);
    renderEnvRows();
    row.nodes.keyInput.focus();
  }

  function removeEnvRow(id) {
    state.env.rows = state.env.rows.filter((row) => row.id !== id);
    renderEnvRows();
  }

  /** Parses .env-style lines. Comments and blank lines are skipped; malformed lines are reported. */
  function parseEnvText(text) {
    const pairs = [];
    for (const raw of text.split(/\r?\n/)) {
      let line = raw.trim();
      if (!line || line.startsWith("#")) continue;
      if (line.startsWith("export ")) line = line.slice("export ".length).trim();
      const separator = line.indexOf("=");
      if (separator < 1) {
        pairs.push({ error: raw });
        continue;
      }
      const key = line.slice(0, separator).trim();
      let value = line.slice(separator + 1).trim();
      if (value.length >= 2 && (value[0] === '"' || value[0] === "'") && value.at(-1) === value[0]) {
        value = value.slice(1, -1);
      }
      pairs.push({ key, value });
    }
    return pairs;
  }

  function importEnv(text) {
    const editor = state.env;
    const pairs = parseEnvText(text);
    let added = 0;
    let updated = 0;
    let skipped = 0;
    for (const pair of pairs) {
      if (pair.error !== undefined) {
        skipped += 1;
        continue;
      }
      const existing = editor.rows.find((row) => row.key === pair.key);
      if (existing) {
        existing.value = pair.value;
        updated += 1;
      } else {
        editor.rows.push(newRow(pair.key, pair.value));
        added += 1;
      }
    }
    $("env-paste-text").value = "";
    $("env-paste").hidden = true;
    renderEnvRows();
    const message = `Imported ${added} new and ${updated} updated${skipped ? `; skipped ${skipped} line${skipped === 1 ? "" : "s"} without NAME=value` : ""}.`;
    toast(message, skipped ? "warn" : "ok");
  }

  function renderEnv(panel, detail) {
    const editor = state.env;
    fill(
      panel,
      el("p", { class: "panel-intro" }, "Each variable is stored on the app. Saving redeploys it with the new set, and its image stays as it is."),
      detail.isServer
        ? el("p", { class: "note" }, "This is the Ino server. Saving restarts it, so the connection may pause briefly.")
        : null,
      detail.running
        ? null
        : el("p", { class: "note quiet" }, "This app is stopped. Start it from Overview before changing its variables."),
      el(
        "div",
        { class: "env-toolbar" },
        el(
          "div",
          { class: "left" },
          el("button", { class: "btn small", type: "button", onclick: addEnvRow }, icon("plus"), "Add variable"),
          el("button", {
            class: "btn small ghost",
            type: "button",
            onclick: () => {
              const paste = $("env-paste");
              paste.hidden = !paste.hidden;
              if (!paste.hidden) $("env-paste-text").focus();
            },
          }, "Paste .env"),
        ),
        el(
          "label",
          { class: "switch" },
          el("input", {
            type: "checkbox",
            checked: editor.reveal,
            onchange: (event) => {
              editor.reveal = event.target.checked;
              for (const row of editor.rows) {
                if (row.nodes) row.nodes.valueInput.type = editor.reveal ? "text" : "password";
              }
            },
          }),
          "Show values",
        ),
      ),
      el(
        "div",
        { class: "paste", id: "env-paste", hidden: true },
        el("span", { class: "muted" }, "Paste NAME=value lines. Matching names are updated and everything else is kept."),
        el("textarea", {
          id: "env-paste-text",
          rows: 6,
          spellcheck: "false",
          placeholder: "DATABASE_URL=postgres://…\n# comments are skipped\nexport API_TOKEN=\"quoted value\"",
        }),
        el(
          "div",
          { class: "paste-actions" },
          el("button", {
            class: "btn ghost small",
            type: "button",
            onclick: () => {
              $("env-paste").hidden = true;
            },
          }, "Close"),
          el("button", {
            class: "btn primary small",
            type: "button",
            onclick: () => importEnv($("env-paste-text").value),
          }, "Import"),
        ),
      ),
      el("div", { class: "env-head" }, el("span", {}, "Name"), el("span", {}, "Value"), el("span", {}, "")),
      el("div", { class: "env-list", id: "env-list" }),
      el(
        "div",
        { class: "env-footer" },
        el("span", { class: "summary", id: "env-summary" }),
        el(
          "div",
          { class: "lifecycle" },
          el("button", { class: "btn ghost", type: "button", id: "env-discard", onclick: discardEnv }, "Discard"),
          el("button", { class: "btn primary", type: "button", id: "env-save", onclick: saveEnv }, "Save and redeploy"),
        ),
      ),
    );
    renderEnvRows();
  }

  function discardEnv() {
    const editor = state.env;
    state.env = makeEditor({ env: editor.original, reserved: [...editor.reserved] }, editor.reveal);
    renderDetail();
  }

  async function saveEnv() {
    const editor = state.env;
    const host = state.selected;
    const result = analyze(editor);
    if (result.problems) {
      toast("Fix the highlighted variables first.", "warn");
      return;
    }
    if (!result.changes) return;
    editor.saving = true;
    refreshEnv();
    try {
      const saved = await api(`${appPath(host)}/env`, { method: "PUT", body: { env: result.env } });
      if (state.selected !== host) return;
      state.env = makeEditor(saved, editor.reveal);
      renderDetail();
      toast(`Saved. ${state.detail.name} is redeployed with ${plural(Object.keys(result.env).length, "variable")}.`);
      loadApps({ quiet: true });
    } catch (error) {
      if (error.code === "application_state_conflict") {
        toast("Start the app before changing its variables.", "warn");
      } else if (!(await recoverFromRestart(error))) {
        toast(error.message, "error");
      }
    } finally {
      editor.saving = false;
      refreshEnv();
    }
  }

  // ---------- Overview ----------

  async function lifecycle(action) {
    const detail = state.detail;
    if (!detail) return;
    const past = { start: "Started", stop: "Stopped", restart: "Restarted" }[action];
    try {
      await api(`${appPath(detail.host)}/${action}`, { method: "POST" });
      toast(`${past} ${detail.name}.`);
      await refreshAll();
    } catch (error) {
      if (!(await recoverFromRestart(error))) toast(error.message, "error");
    }
  }

  function renderOverview(panel, detail) {
    const serverNote = detail.isServer
      ? "The Ino server cannot start, stop or remove itself. Use the ino command on the VPS for that."
      : null;
    fill(
      panel,
      el("p", { class: "panel-intro" }, "How this app is running right now. Variables, settings and logs have their own tabs."),
      el(
        "dl",
        { class: "facts" },
        fact("Image", detail.image, true),
        fact("Address", detail.url ? detail.url.replace(/^https?:\/\//, "") : "Not published", true),
        fact("Image updates", detail.autoUpdate ? "Follow the image" : "Manual", false),
        fact("HTTPS", detail.disableTLS ? "Off" : "On", false),
        fact("CPUs", detail.resources.cpus ? String(detail.resources.cpus) : "No limit", false),
        fact("Memory", detail.resources.memoryMB ? `${detail.resources.memoryMB} MB` : "No limit", false),
        fact(
          "Backups",
          detail.backup.path
            ? `${detail.backup.path}${detail.backup.autoBackup ? " · automatic" : ""}`
            : "Not configured",
          true,
        ),
      ),
      el("h3", {}, "Lifecycle"),
      el(
        "div",
        { class: "lifecycle" },
        el("button", {
          class: "btn",
          type: "button",
          disabled: detail.isServer || detail.running,
          onclick: () => lifecycle("start"),
        }, icon("play"), "Start"),
        el("button", {
          class: "btn",
          type: "button",
          disabled: detail.isServer || !detail.running,
          onclick: () => lifecycle("stop"),
        }, icon("stop"), "Stop"),
        el("button", {
          class: "btn",
          type: "button",
          disabled: detail.isServer || !detail.running,
          onclick: () => lifecycle("restart"),
        }, icon("refresh"), "Restart"),
        serverNote ? el("span", { class: "hint" }, serverNote) : null,
      ),
    );
  }

  // ---------- Logs ----------

  function syncFollow() {
    clearInterval(state.logs.timer);
    state.logs.timer = null;
    if (state.tab === "logs" && state.logs.follow && state.selected) {
      state.logs.timer = setInterval(fetchLogs, FOLLOW_MS);
    }
  }

  function renderLogs(panel) {
    fill(
      panel,
      el(
        "div",
        { class: "toolbar" },
        el(
          "select",
          {
            class: "select",
            "aria-label": "Number of lines",
            onchange: (event) => {
              state.logs.tail = Number(event.target.value);
              fetchLogs();
            },
          },
          ...[100, 300, 500].map((count) =>
            el("option", { value: count, selected: count === state.logs.tail }, `Last ${count} lines`),
          ),
        ),
        el("button", { class: "btn small ghost", type: "button", onclick: fetchLogs }, icon("refresh"), "Refresh"),
        el(
          "label",
          { class: "switch" },
          el("input", {
            type: "checkbox",
            checked: state.logs.follow,
            onchange: (event) => {
              state.logs.follow = event.target.checked;
              syncFollow();
              if (state.logs.follow) fetchLogs();
            },
          }),
          "Follow",
        ),
      ),
      el("p", { class: "muted", id: "log-note" }),
      el("pre", { class: "terminal", id: "log-output", "aria-label": "Application logs" }),
    );
    fetchLogs();
  }

  async function fetchLogs() {
    const host = state.selected;
    if (!host) return;
    try {
      const data = await api(`${appPath(host)}/logs?tail=${state.logs.tail}`);
      const output = $("log-output");
      if (state.selected !== host || !output) return;
      const pinned = output.scrollTop + output.clientHeight >= output.scrollHeight - 24;
      output.textContent = data.output || "";
      $("log-note").textContent = data.truncated
        ? "Showing the newest output. Older lines were cut to keep the response small."
        : "";
      if (state.logs.follow || pinned) output.scrollTop = output.scrollHeight;
    } catch (error) {
      if (!(await recoverFromRestart(error))) reportError(error, { quiet: state.logs.follow });
    }
  }

  // ---------- Console (exec) ----------

  /** Splits a command line on whitespace, honouring single and double quotes. */
  function tokenize(line) {
    return (line.match(/"[^"]*"|'[^']*'|\S+/g) || []).map((part) => {
      const quoted = part.length >= 2 && (part[0] === '"' || part[0] === "'") && part.at(-1) === part[0];
      return quoted ? part.slice(1, -1) : part;
    });
  }

  async function runExec(host, line) {
    const command = tokenize(line);
    if (!command.length) return;
    const node = $("exec-result");
    if (node) node.replaceChildren(el("p", { class: "muted" }, "Running…"));
    try {
      const data = await api(`${appPath(host)}/exec`, { method: "POST", body: { command } });
      state.exec.last = { host, line, ...data };
    } catch (error) {
      if (await recoverFromRestart(error)) return;
      state.exec.last = { host, line, error: error.message };
    }
    renderExecResult();
  }

  function renderExecResult() {
    const node = $("exec-result");
    if (!node) return;
    const last = state.exec.last;
    if (!last || last.host !== state.selected) {
      node.replaceChildren();
      return;
    }
    if (last.error) {
      node.replaceChildren(el("p", { class: "note" }, last.error));
      return;
    }
    fill(
      node,
      el(
        "div",
        { class: "result-meta" },
        el("span", { class: "code-badge", "data-ok": String(last.exitCode === 0) }, `exit ${last.exitCode}`),
        el("span", { class: "mono" }, last.line),
        last.truncated ? el("span", {}, "· output trimmed") : null,
      ),
      el("pre", { class: "terminal", "aria-label": "Standard output" }, last.stdout || null),
      last.stderr ? el("pre", { class: "terminal stderr", "aria-label": "Standard error" }, last.stderr) : null,
    );
  }

  function renderConsole(panel, detail) {
    const input = el("input", {
      placeholder: "ls /storage",
      "aria-label": "Command to run",
      spellcheck: "false",
      autocomplete: "off",
      autocapitalize: "off",
    });
    let cursor = state.exec.history.length;
    input.addEventListener("keydown", (event) => {
      if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
      event.preventDefault();
      const step = event.key === "ArrowUp" ? -1 : 1;
      cursor = Math.min(state.exec.history.length, Math.max(0, cursor + step));
      input.value = state.exec.history[cursor] ?? "";
    });
    const host = detail.host;
    fill(
      panel,
      el("p", { class: "panel-intro" }, "Runs one command inside this app's container, without a terminal. Quote arguments that contain spaces."),
      detail.running ? null : el("p", { class: "note quiet" }, "Start the app to run commands in it."),
      el(
        "form",
        {
          class: "exec-line",
          onsubmit: (event) => {
            event.preventDefault();
            const line = input.value.trim();
            if (!line) return;
            state.exec.history.push(line);
            cursor = state.exec.history.length;
            input.value = "";
            runExec(host, line);
          },
        },
        el("span", { class: "prompt", "aria-hidden": "true" }, "$"),
        input,
        el("button", { class: "btn primary small", type: "submit", disabled: !detail.running }, "Run"),
      ),
      el("div", { id: "exec-result" }),
    );
    renderExecResult();
    input.focus();
  }

  // ---------- Settings ----------

  async function saveSettings(detail) {
    const data = new FormData($("settings-form"));
    const body = {};
    const settings = {};

    const image = String(data.get("image") || "").trim();
    if (image && image !== detail.image) body.image = image;

    const host = String(data.get("host") || "").trim();
    if (host && host !== detail.host) settings.host = host;

    const wantsTLS = data.get("tls") === "on";
    if (wantsTLS === detail.disableTLS) settings.disableTLS = !wantsTLS;

    const autoUpdate = data.get("autoUpdate") === "on";
    if (autoUpdate !== detail.autoUpdate) settings.autoUpdate = autoUpdate;

    const cpus = Number(data.get("cpus"));
    const memoryMB = Number(data.get("memoryMB"));
    if (![cpus, memoryMB].every((value) => Number.isInteger(value) && value >= 0)) {
      toast("CPUs and memory must be whole numbers, zero or more.", "warn");
      return;
    }
    if (cpus !== detail.resources.cpus || memoryMB !== detail.resources.memoryMB) {
      settings.resources = { cpus, memoryMB };
    }

    if (!body.image && Object.keys(settings).length === 0) {
      toast("Nothing has changed.");
      return;
    }
    if (Object.keys(settings).length) body.settings = settings;

    try {
      await api(appPath(detail.host), { method: "PATCH", body });
      toast("Settings saved.");
      state.selected = settings.host || detail.host;
      await refreshAll();
    } catch (error) {
      if (!(await recoverFromRestart(error))) toast(error.message, "error");
    }
  }

  function renderSettings(panel, detail) {
    fill(
      panel,
      el("p", { class: "panel-intro" }, "Saving redeploys the app with these settings. Only changed fields are sent."),
      el(
        "form",
        {
          class: "form",
          id: "settings-form",
          onsubmit: (event) => {
            event.preventDefault();
            saveSettings(detail);
          },
        },
        el(
          "label",
          { class: "field wide" },
          el("span", {}, "Image"),
          el("input", { name: "image", value: detail.image, spellcheck: "false", autocomplete: "off" }),
        ),
        el(
          "label",
          { class: "field" },
          el("span", {}, "Hostname"),
          el("input", { name: "host", value: detail.host, spellcheck: "false", autocomplete: "off" }),
          el("small", { class: "muted" }, "Changing it moves the app to a new address."),
        ),
        el(
          "div",
          { class: "toggles wide" },
          el(
            "label",
            { class: "toggle" },
            el("input", { type: "checkbox", name: "tls", checked: !detail.disableTLS }),
            "Serve over HTTPS",
          ),
          el(
            "label",
            { class: "toggle" },
            el("input", { type: "checkbox", name: "autoUpdate", checked: detail.autoUpdate }),
            "Follow the image when it changes",
          ),
        ),
        el(
          "label",
          { class: "field" },
          el("span", {}, "CPUs ", el("small", {}, "0 means no limit")),
          el("input", { type: "number", min: "0", step: "1", name: "cpus", value: detail.resources.cpus }),
        ),
        el(
          "label",
          { class: "field" },
          el("span", {}, "Memory in MB ", el("small", {}, "0 means no limit")),
          el("input", { type: "number", min: "0", step: "1", name: "memoryMB", value: detail.resources.memoryMB }),
        ),
        el(
          "div",
          { class: "form-actions wide" },
          el("button", { class: "btn primary", type: "submit" }, "Save settings"),
        ),
      ),
      el(
        "div",
        { class: "danger-zone" },
        el(
          "div",
          {},
          el("h3", {}, "Remove app"),
          el(
            "p",
            { class: "muted" },
            detail.isServer
              ? "The Ino server cannot remove itself. Use the ino command on the VPS."
              : "Stops the app and removes its container. Stored data stays unless you choose to delete it.",
          ),
        ),
        detail.isServer
          ? null
          : el("button", { class: "btn danger", type: "button", onclick: openRemove }, "Remove app…"),
      ),
    );
  }

  // ---------- Dialogs ----------

  let pendingRemoval = null;

  function openNewApp() {
    const dialog = $("new-app-dialog");
    $("new-app-form").reset();
    dialog.showModal();
    dialog.querySelector('input[name="image"]').focus();
  }

  function openRemove() {
    const detail = state.detail;
    if (!detail) return;
    pendingRemoval = detail.host;
    const form = $("confirm-form");
    form.reset();
    $("confirm-body").textContent = `This stops ${detail.name} at ${detail.host} and removes its container.`;
    $("confirm-submit").disabled = true;
    $("confirm-dialog").showModal();
    form.elements.namedItem("confirm").focus();
  }

  function initDialogs() {
    document.querySelectorAll("[data-close]").forEach((button) => {
      button.addEventListener("click", () => button.closest("dialog").close());
    });

    $("new-app-form").addEventListener("submit", async (event) => {
      event.preventDefault();
      const form = event.currentTarget;
      const data = new FormData(form);
      const pairs = parseEnvText(String(data.get("env") || ""));
      const malformed = pairs.filter((pair) => pair.error !== undefined).length;
      if (malformed) {
        toast(`Check ${plural(malformed, "line")}: each needs NAME=value.`, "warn");
        return;
      }
      const env = {};
      for (const pair of pairs) env[pair.key] = pair.value;
      const submit = $("new-app-submit");
      submit.disabled = true;
      submit.textContent = "Deploying…";
      try {
        const created = await api("/apps", {
          method: "POST",
          body: {
            image: String(data.get("image") || "").trim(),
            settings: {
              host: String(data.get("host") || "").trim(),
              disableTLS: data.get("tls") !== "on",
              autoUpdate: data.get("autoUpdate") === "on",
              env,
            },
          },
        });
        $("new-app-dialog").close();
        toast(`Planted ${created.name} at ${created.host}.`);
        await loadApps({ quiet: true });
        selectApp(created.host);
      } catch (error) {
        if (error.code === "host_conflict") toast("Another app already uses that hostname.", "warn");
        else if (!(await recoverFromRestart(error))) toast(error.message, "error");
      } finally {
        submit.disabled = false;
        submit.textContent = "Deploy";
      }
    });

    const confirmInput = $("confirm-form").elements.namedItem("confirm");
    confirmInput.addEventListener("input", () => {
      $("confirm-submit").disabled = !pendingRemoval || confirmInput.value.trim() !== pendingRemoval;
    });

    $("confirm-form").addEventListener("submit", async (event) => {
      event.preventDefault();
      if (!pendingRemoval) return;
      const host = pendingRemoval;
      const removeData = $("confirm-form").elements.namedItem("removeData").checked;
      try {
        await api(`${appPath(host)}?remove_data=${removeData}`, { method: "DELETE" });
        $("confirm-dialog").close();
        pendingRemoval = null;
        toast(`Removed ${host}.`);
        if (state.selected === host) clearSelection();
        await loadApps({ quiet: true });
      } catch (error) {
        if (!(await recoverFromRestart(error))) toast(error.message, "error");
      }
    });

    $("confirm-dialog").addEventListener("close", () => {
      pendingRemoval = null;
    });
  }

  // ---------- Wiring ----------

  function initRail() {
    $("search").addEventListener("input", (event) => {
      state.query = event.target.value;
      renderRail();
    });
    $("search").addEventListener("keydown", (event) => {
      if (event.key === "Escape" && event.target.value) {
        event.target.value = "";
        state.query = "";
        renderRail();
      }
    });
    document.querySelectorAll(".chip").forEach((chip) => {
      chip.addEventListener("click", () => {
        state.filter = chip.dataset.filter;
        document.querySelectorAll(".chip").forEach((other) => {
          other.setAttribute("aria-pressed", String(other === chip));
        });
        renderRail();
      });
    });
  }

  function isTyping() {
    const active = document.activeElement;
    return Boolean(active && (/^(INPUT|TEXTAREA|SELECT)$/.test(active.tagName) || active.isContentEditable));
  }

  function init() {
    initRail();
    initDialogs();

    document.querySelectorAll(".tab").forEach((tab) => {
      tab.addEventListener("click", () => {
        state.tab = tab.dataset.tab;
        renderDetail();
      });
    });

    $("refresh-btn").addEventListener("click", refreshAll);
    $("new-app-btn").addEventListener("click", openNewApp);

    document.addEventListener("keydown", (event) => {
      if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return;
      if (document.querySelector("dialog[open]") || isTyping()) return;
      if (event.key === "/") {
        event.preventDefault();
        $("search").focus();
      } else if (event.key === "n") {
        openNewApp();
      } else if (event.key === "r") {
        refreshAll();
      }
    });

    loadSession();
    pulse();
    setInterval(pulse, POLL_MS);
  }

  init();
})();
