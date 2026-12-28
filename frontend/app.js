const invoke = window.__TAURI__.core.invoke;
const listen = window.__TAURI__.event.listen;
const state = { apps: [], discovered_apps: [], settings: {}, lastScanPhases: {}, filter: "all", query: "", busy: false, deepBusy: false, everythingAvailable: false };
const el = (id) => document.getElementById(id);

function toast(message) {
  const node = el("toast");
  node.textContent = message;
  node.classList.add("visible");
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => node.classList.remove("visible"), 3200);
}

function formatScan(value) {
  if (!value) return "Ready to scan this PC";
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? `Last scanned ${value}` : `Last scanned ${date.toLocaleString([], { dateStyle: "medium", timeStyle: "short" })}`;
}

function updateCounts() {
  const apps = state.apps;
  const live = apps.filter((a) => !a.ignored && !a.filtered_reason);
  const updates = live.filter((a) => a.update_status === "update_available").length;
  const linked = live.filter((a) => a.github_repo).length;
  el("metric-total").textContent = String(live.length);
  el("metric-updates").textContent = String(updates);
  el("metric-github").textContent = String(linked);
  const counts = {
    all: apps.filter((a) => !a.ignored && (state.settings.show_filtered || !a.filtered_reason)).length,
    updates: apps.filter((a) => !a.ignored && a.update_status === "update_available" && (state.settings.show_filtered || !a.filtered_reason)).length,
    github: apps.filter((a) => !a.ignored && a.github_repo && (state.settings.show_filtered || !a.filtered_reason)).length,
    candidates: apps.filter((a) => !a.ignored && !a.github_repo && ((a.github_candidates || []).length || a.github_suggestion) && (state.settings.show_filtered || !a.filtered_reason)).length,
    "non-github": apps.filter((a) => !a.ignored && a.is_non_github && (state.settings.show_filtered || !a.filtered_reason)).length,
    winget: apps.filter((a) => !a.ignored && a.source === "winget" && (state.settings.show_filtered || !a.filtered_reason)).length,
    portable: apps.filter((a) => !a.ignored && a.source === "portable" && (state.settings.show_filtered || !a.filtered_reason)).length,
    discovered: state.discovered_apps.filter((a) => a.decision === "pending").length,
    ignored: apps.filter((a) => a.ignored).length,
  };
  document.querySelectorAll(".pill").forEach((pill) => { pill.querySelector("span").textContent = String(counts[pill.dataset.filter] ?? 0); });
}

function visibleApps() {
  const query = state.query.trim().toLowerCase();
  return state.apps.filter((app) => {
    if (state.filter === "ignored" && !app.ignored) return false;
    if (state.filter !== "ignored" && app.ignored) return false;
    if (!state.settings.show_filtered && app.filtered_reason && state.filter !== "ignored") return false;
    if (state.filter === "updates" && app.update_status !== "update_available") return false;
    if (state.filter === "github" && !app.github_repo) return false;
    if (state.filter === "candidates" && (app.github_repo || (!(app.github_candidates || []).length && !app.github_suggestion))) return false;
    if (state.filter === "non-github" && !app.is_non_github) return false;
    if (state.filter === "winget" && app.source !== "winget") return false;
    if (state.filter === "portable" && app.source !== "portable") return false;
    if (query && ![app.name, app.publisher, app.winget_id, app.github_repo, app.install_location].filter(Boolean).join(" ").toLowerCase().includes(query)) return false;
    return true;
  }).sort((a, b) => a.name.localeCompare(b.name));
}

function makeButton(label, title, action, app, disabled = false, extraClass = "") {
  const button = document.createElement("button");
  button.type = "button";
  button.className = `action-button ${extraClass}`;
  button.textContent = label;
  button.title = title;
  button.setAttribute("aria-label", title);
  button.disabled = disabled;
  button.addEventListener("click", () => action(app));
  return button;
}

function sourceText(app) {
  if (app.source === "winget") return "WinGet";
  return ({ portable: "Portable", registry: "Registry", scoop: "Scoop", choco: "Chocolatey", cargo: "Cargo", appx: "Appx" })[app.source] || "Other";
}

function statusText(app) {
  if (app.ignored) return ["Ignored", "status"];
  if (app.filtered_reason) return ["Filtered", "status"];
  if (app.update_status === "update_available") return ["Update available", "status status-update"];
  if (app.update_status === "up_to_date") return ["Up to date", "status status-current"];
  if (app.update_status === "pre_release") return ["Pre-release", "status status-update"];
  if (app.update_status === "suggestion") return ["Review match", "status status-suggestion"];
  if (app.update_status === "no_releases") return ["No Releases", "status"];
  if (app.update_status === "manual_check" || app.is_non_github) return ["Manual Check", "status"];
  if (app.source === "winget" && app.update_status !== "update_available") return ["WinGet Update", "status"];
  if (["scoop", "choco", "cargo"].includes(app.source)) return ["Managed", "status"];
  if (!app.github_repo) return ["Manual Check", "status"];
  return ["Unknown", "status"];
}

function render() {
  updateCounts();
  const showingDiscovered = state.filter === "discovered";
  el("inventory-card").hidden = showingDiscovered;
  el("discovered-card").hidden = !showingDiscovered;
  if (showingDiscovered) { renderDiscoveries(); return; }
  const apps = visibleApps();
  const body = el("app-rows");
  body.replaceChildren();
  el("visible-count").textContent = String(apps.length);
  el("empty-state").hidden = apps.length !== 0;
  for (const app of apps) {
    const row = document.createElement("tr");
    if (app.filtered_reason) row.classList.add("is-filtered");
    if (app.ignored) row.classList.add("is-ignored");
    const appCell = document.createElement("td");
    const wrap = document.createElement("div"); wrap.className = "app-cell";
    const icon = makeAppIcon(app);
    const copy = document.createElement("div"); copy.className = "app-copy";
    const name = document.createElement("span"); name.className = "app-name"; name.textContent = app.name; name.title = app.filtered_reason ? `${app.name} · ${app.filtered_reason}` : app.name;
    const meta = document.createElement("span"); meta.className = "app-meta"; meta.textContent = app.publisher || app.winget_id || app.github_repo || app.install_location || app.source_detail;
    copy.append(name, meta); wrap.append(icon, copy); appCell.append(wrap);

    const sourceCell = document.createElement("td");
    const source = document.createElement("span"); source.className = `source-badge source-${app.source}`;
    const dot = document.createElement("i"); dot.className = "source-dot"; source.append(dot, document.createTextNode(sourceText(app))); sourceCell.append(source);

    const versionCell = document.createElement("td"); versionCell.className = "version";
    const local = document.createElement("strong"); local.textContent = app.version || "—"; versionCell.append(local);
    if (app.latest_version) {
      const arrow = document.createElement("span"); arrow.className = "arrow"; arrow.textContent = "→";
      const latest = document.createElement("span"); latest.className = "latest"; latest.textContent = app.latest_version;
      versionCell.append(arrow, latest);
    }

    const statusCell = document.createElement("td");
    const [label, className] = statusText(app); const status = document.createElement("span"); status.className = className; status.textContent = label;
    statusCell.append(status);

    const actionsCell = document.createElement("td"); const actions = document.createElement("div"); actions.className = "row-actions";
    actions.append(makeButton("↗", "Open GitHub repository", (a) => invoke("open_github", { repo: a.github_repo }).catch((e) => toast(String(e))), app, !app.github_repo));
    const candidateRepo = app.github_suggestion || (app.github_candidates || [])[0]?.repo;
    if (candidateRepo && !app.github_repo) {
      actions.append(makeButton("✓", `Accept candidate ${candidateRepo}`, (a) => acceptSuggestion(a, candidateRepo), app, false, "suggestion-action"));
      actions.append(makeButton("×", `Reject candidate ${candidateRepo}`, (a) => rejectCandidate(a, candidateRepo), app, false, "suggestion-action"));
    }
    actions.append(makeButton("▣", "Open install folder", (a) => invoke("open_path", { path: a.install_location || a.executable_path }).catch((e) => toast(String(e))), app, !app.install_location && !app.executable_path));
    actions.append(makeButton("✎", "Edit GitHub repository", editRepo, app));
    if (app.filtered_reason) actions.append(makeButton("☆", `Keep visible · ${app.filtered_reason}`, promoteFilteredApp, app, false, "suggestion-action"));
    actions.append(makeButton(app.ignored ? "↶" : "⊘", app.ignored ? "Unignore app" : "Ignore app", toggleIgnored, app, false, app.ignored ? "ignored" : ""));
    actionsCell.append(actions);
    row.append(appCell, sourceCell, versionCell, statusCell, actionsCell);
    body.append(row);
  }
  el("table-note").textContent = `${state.apps.filter((a) => a.filtered_reason).length} filtered by noise rules`;
}

function renderDiscoveries() {
  const query = state.query.trim().toLowerCase();
  const discoveries = state.discovered_apps.filter((app) => !query || [app.name, app.publisher, app.executable_path].filter(Boolean).join(" ").toLowerCase().includes(query)).sort((a, b) => a.name.localeCompare(b.name));
  const body = el("discovered-rows");
  body.replaceChildren();
  el("discovered-count").textContent = String(discoveries.length);
  el("discovered-empty").hidden = discoveries.length !== 0;
  el("discovered-note").textContent = state.lastDeepScan ? `Last scanned ${new Date(state.lastDeepScan).toLocaleString()} · pending apps stay out of exports` : "Review each app before adding it to your inventory";
  for (const app of discoveries) {
    const row = document.createElement("tr");
    const appCell = document.createElement("td");
    const wrap = document.createElement("div"); wrap.className = "app-cell";
    const icon = makeAppIcon(app, "discovered-icon");
    const copy = document.createElement("div"); copy.className = "app-copy";
    const name = document.createElement("span"); name.className = "app-name"; name.textContent = app.name; name.title = app.name;
    const meta = document.createElement("span"); meta.className = "app-meta"; meta.textContent = app.publisher || app.executable_path;
    copy.append(name, meta); wrap.append(icon, copy); appCell.append(wrap);

    const sourceCell = document.createElement("td");
    const source = document.createElement("span"); source.className = "source-badge source-everything";
    const dot = document.createElement("i"); dot.className = "source-dot"; source.append(dot, document.createTextNode("Everything")); sourceCell.append(source);

    const versionCell = document.createElement("td"); versionCell.className = "version";
    const version = document.createElement("strong"); version.textContent = app.version || "Version unknown";
    const size = document.createElement("span"); size.className = "discovered-size"; size.textContent = formatBytes(app.file_size);
    versionCell.append(version, size);

    const statusCell = document.createElement("td");
    const status = document.createElement("span");
    status.className = app.decision === "kept" ? "status status-current" : app.decision === "ignored" ? "status status-unmatched" : "status";
    status.textContent = app.decision === "kept" ? "Kept" : app.decision === "ignored" ? "Ignored" : "Needs review";
    statusCell.append(status);

    const actionsCell = document.createElement("td"); const actions = document.createElement("div"); actions.className = "review-actions";
    const keep = document.createElement("button"); keep.type = "button"; keep.className = "decision-button keep"; keep.textContent = app.decision === "kept" ? "✓ Kept" : "Keep"; keep.disabled = app.decision === "kept";
    keep.addEventListener("click", () => updateDiscovery(app, "kept"));
    const ignore = document.createElement("button"); ignore.type = "button"; ignore.className = "decision-button ignore"; ignore.textContent = app.decision === "ignored" ? "Ignored" : "Ignore"; ignore.disabled = app.decision === "ignored";
    ignore.addEventListener("click", () => updateDiscovery(app, "ignored"));
    actions.append(keep, ignore); actionsCell.append(actions);
    row.append(appCell, sourceCell, versionCell, statusCell, actionsCell);
    body.append(row);
  }
}

function makeAppIcon(app, extraClass = "") {
  const icon = document.createElement("div");
  icon.className = `app-icon ${extraClass}`.trim();
  if (state.settings.show_icons !== false && app.icon_data) {
    const image = document.createElement("img"); image.src = app.icon_data; image.alt = ""; image.decoding = "async";
    image.onerror = () => { icon.replaceChildren(document.createTextNode((app.name || "?").trim().charAt(0).toUpperCase())); };
    icon.append(image);
  } else icon.textContent = (app.name || "?").trim().charAt(0).toUpperCase();
  return icon;
}

function formatBytes(bytes) {
  if (!bytes) return "Size unknown";
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

async function applyState(next) {
  Object.assign(state, { apps: next.apps || [], discovered_apps: next.discovered_apps || [], settings: next.settings || {}, lastScan: next.last_scan || null, lastDeepScan: next.last_deep_scan || null, lastScanPhases: next.last_scan_phases || {} });
  el("last-scan").textContent = formatScan(state.lastScan);
  el("show-filtered").checked = Boolean(state.settings.show_filtered);
  document.body.classList.toggle("comfortable", state.settings.row_density === "comfortable");
  render();
}

async function scan(fullScan = false) {
  if (state.busy || state.deepBusy) return;
  state.busy = true;
  el("progress-line").hidden = false;
  el("rescan-button").disabled = true;
  el("full-scan-button").disabled = true;
  el("deep-scan-button").disabled = true;
  el("footer-message").textContent = fullScan ? "Full scan · icon cache refresh queued…" : "Fast scan · using cached icons…";
  try { await applyState(await invoke("scan_apps", { fullScan })); }
  catch (error) { toast(`Scan failed: ${error}`); }
  finally {
    state.busy = false; el("progress-line").hidden = true; el("rescan-button").disabled = false; el("full-scan-button").disabled = false;
    el("deep-scan-button").disabled = !state.everythingAvailable;
    const discoveryMs = Number(state.lastScanPhases.discovery_ms || 0);
    el("footer-message").textContent = discoveryMs ? `Discovery ${(discoveryMs / 1000).toFixed(2)}s · ${fullScan ? "full" : "fast"} icon pass queued` : "Inventory is local to this PC";
  }
}

async function deepScan() {
  if (!state.everythingAvailable || state.busy || state.deepBusy) return;
  state.deepBusy = true;
  el("deep-scan-button").disabled = true;
  el("rescan-button").disabled = true;
  el("progress-line").hidden = false;
  el("footer-message").textContent = "Everything is scanning .exe files…";
  try {
    const next = await invoke("deep_scan_everything");
    await applyState(next);
    state.filter = "discovered";
    document.querySelectorAll(".pill").forEach((button) => button.classList.toggle("active", button.dataset.filter === "discovered"));
    render();
    toast(`${state.discovered_apps.filter((a) => a.decision === "pending").length} apps ready for review`);
  } catch (error) { toast(`Deep scan failed: ${error}`); }
  finally {
    state.deepBusy = false;
    el("progress-line").hidden = true;
    el("rescan-button").disabled = false; el("full-scan-button").disabled = false;
    el("deep-scan-button").disabled = !state.everythingAvailable;
    el("footer-message").textContent = "Inventory is local to this PC";
  }
}

async function updateDiscovery(app, decision) {
  try { await applyState(await invoke("update_discovery_decision", { id: app.id, decision })); }
  catch (error) { toast(`Could not save discovery choice: ${error}`); }
}

async function detectEverything() {
  let detectedPath = null;
  let reason = "";
  try {
    detectedPath = await invoke("everything_available");
    state.everythingAvailable = true;
  } catch (error) {
    state.everythingAvailable = false;
    reason = String(error);
  }
  const button = el("deep-scan-button");
  button.disabled = !state.everythingAvailable;
  button.title = state.everythingAvailable ? `Detected ${detectedPath}. Everything must be running to answer the query.` : reason;
  const status = el("everything-detection-status");
  if (status) status.textContent = state.everythingAvailable ? `Found es.exe: ${detectedPath}` : reason;
}

async function editRepo(app) {
  const current = app.github_repo ? `https://github.com/${app.github_repo}` : "";
  const value = window.prompt(`GitHub repository for ${app.name} (owner/repo or URL). Leave empty to remove the match.`, current);
  if (value === null) return;
  try { await applyState(await invoke("update_override", { input: { app_id: app.id, github_repo: value, ignored: null } })); toast(value.trim() ? "Repository saved" : "Repository match cleared"); }
  catch (error) { toast(String(error)); }
}

async function acceptSuggestion(app, repo = app.github_suggestion || (app.github_candidates || [])[0]?.repo) {
  if (!repo) return;
  try { await applyState(await invoke("update_override", { input: { app_id: app.id, github_repo: repo, ignored: null, rejected_repo: null } })); toast(`Linked ${repo}`); }
  catch (error) { toast(String(error)); }
}

async function rejectCandidate(app, repo) {
  try { await applyState(await invoke("update_override", { input: { app_id: app.id, github_repo: null, ignored: null, rejected_repo: repo } })); toast(`Rejected ${repo}`); }
  catch (error) { toast(String(error)); }
}

async function promoteFilteredApp(app) {
  try { await applyState(await invoke("promote_filtered_app", { appId: app.id })); toast(`${app.name} added to the allowlist`); }
  catch (error) { toast(String(error)); }
}

async function toggleIgnored(app) {
  try { await applyState(await invoke("update_override", { input: { app_id: app.id, github_repo: null, ignored: !app.ignored } })); }
  catch (error) { toast(String(error)); }
}

el("filter-pills").addEventListener("click", (event) => {
  const pill = event.target.closest(".pill");
  if (!pill) return;
  state.filter = pill.dataset.filter;
  document.querySelectorAll(".pill").forEach((button) => button.classList.toggle("active", button === pill));
  render();
});
el("search").addEventListener("input", (event) => { state.query = event.target.value; render(); });
el("show-filtered").addEventListener("change", async (event) => {
  state.settings.show_filtered = event.target.checked;
  try { await applyState(await invoke("update_settings", { settings: state.settings })); }
  catch (error) { toast(`Could not save setting: ${error}`); }
});
el("rescan-button").addEventListener("click", scan);
el("full-scan-button").addEventListener("click", () => scan(true));
el("deep-scan-button").addEventListener("click", deepScan);
el("export-button").addEventListener("click", async () => {
  try { const folder = await invoke("export_snapshot"); toast(`Snapshot saved to ${folder}`); }
  catch (error) { toast(`Export failed: ${error}`); }
});
el("settings-button").addEventListener("click", () => {
  el("scan-roots").value = (state.settings.scan_roots || []).join("\n");
  el("blacklist").value = (state.settings.extra_blacklist || []).join("\n");
  el("allowlist").value = (state.settings.allowlist || []).join("\n");
  el("driver-allowlist").value = (state.settings.driver_allowlist || []).join("\n");
  el("github-pat").value = state.settings.github_pat || "";
  el("github-batch").value = state.settings.github_batch_size || 15;
  el("batch-value").textContent = `${el("github-batch").value} apps per scan`;
  el("github-confidence").value = Math.round((state.settings.github_confidence_threshold || 0.78) * 100);
  el("confidence-value").textContent = `${el("github-confidence").value}%`;
  el("max-depth").value = state.settings.max_scan_depth || 3;
  el("everything-path").value = state.settings.everything_cli_path || "";
  el("include-appx").checked = Boolean(state.settings.include_appx);
  el("hide-system-packages").checked = state.settings.hide_system_packages !== false;
  el("hide-hardware-drivers").checked = state.settings.hide_hardware_drivers !== false;
  el("hide-dev-runtimes").checked = state.settings.hide_dev_runtimes !== false;
  el("seed-map-enabled").checked = state.settings.seed_map_enabled !== false;
  el("community-manifest-enabled").checked = Boolean(state.settings.community_manifest_enabled);
  el("row-density").value = state.settings.row_density || "compact";
  el("show-icons-setting").checked = state.settings.show_icons !== false;
  el("export-folder").value = state.settings.export_folder || "";
  el("export-json").checked = state.settings.export_json !== false;
  el("export-markdown").checked = state.settings.export_markdown !== false;
  el("export-csv").checked = Boolean(state.settings.export_csv);
  const enabled = state.settings.enabled_sources || ["winget", "registry", "portable", "scoop", "choco", "cargo", "everything"];
  document.querySelectorAll("[data-source]").forEach((input) => { input.checked = input.dataset.source === "appx" ? Boolean(state.settings.include_appx) : enabled.includes(input.dataset.source); });
  el("settings-dialog").showModal();
});
el("save-settings").addEventListener("click", async () => {
  const enabled = [...document.querySelectorAll("[data-source]:checked")].map((input) => input.dataset.source);
  const includeAppx = el("include-appx").checked || enabled.includes("appx");
  if (includeAppx && !enabled.includes("appx")) enabled.push("appx");
  if (!includeAppx) enabled.splice(enabled.indexOf("appx"), 1);
  const settings = { ...state.settings,
    scan_roots: el("scan-roots").value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean),
    extra_blacklist: el("blacklist").value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean),
    allowlist: el("allowlist").value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean),
    driver_allowlist: el("driver-allowlist").value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean),
    hide_system_packages: el("hide-system-packages").checked,
    hide_hardware_drivers: el("hide-hardware-drivers").checked,
    hide_dev_runtimes: el("hide-dev-runtimes").checked,
    seed_map_enabled: el("seed-map-enabled").checked,
    community_manifest_enabled: el("community-manifest-enabled").checked,
    github_pat: el("github-pat").value.trim() || null,
    github_batch_size: Math.max(1, Math.min(100, Number(el("github-batch").value) || 15)),
    github_confidence_threshold: Math.max(0.45, Math.min(0.98, Number(el("github-confidence").value) / 100)),
    enabled_sources: enabled,
    max_scan_depth: Math.max(1, Math.min(10, Number(el("max-depth").value) || 3)),
    everything_cli_path: el("everything-path").value.trim() || null,
    include_appx: includeAppx,
    row_density: el("row-density").value,
    show_icons: el("show-icons-setting").checked,
    export_folder: el("export-folder").value.trim() || null,
    export_json: el("export-json").checked,
    export_markdown: el("export-markdown").checked,
    export_csv: el("export-csv").checked,
  };
  try { await applyState(await invoke("update_settings", { settings })); await detectEverything(); el("settings-dialog").close(); toast("Settings saved"); }
  catch (error) { toast(`Could not save settings: ${error}`); }
});
el("github-confidence").addEventListener("input", () => { el("confidence-value").textContent = `${el("github-confidence").value}%`; });
el("github-batch").addEventListener("input", () => { el("batch-value").textContent = `${el("github-batch").value} apps per scan`; });
document.querySelectorAll('[data-source="appx"]').forEach((input) => input.addEventListener("change", () => { el("include-appx").checked = input.checked; }));
el("include-appx").addEventListener("change", () => { document.querySelector('[data-source="appx"]').checked = el("include-appx").checked; });
el("check-rate").addEventListener("click", async () => {
  el("rate-status").textContent = "Checking GitHub API limits…";
  try {
    const rate = await invoke("github_rate_limit", { token: el("github-pat").value.trim() || null });
    el("rate-status").textContent = `Core ${rate.core_remaining}/${rate.core_limit} · Search ${rate.search_remaining}/${rate.search_limit} requests remaining`;
  } catch (error) { el("rate-status").textContent = `Could not read limits: ${error}`; }
});
el("clear-etags").addEventListener("click", async () => {
  try { await applyState(await invoke("clear_github_etags")); toast("GitHub search and release cache cleared"); }
  catch (error) { toast(`Could not clear cache: ${error}`); }
});
el("clear-icons").addEventListener("click", async () => {
  try { const count = await invoke("clear_icon_cache"); toast(`Cleared ${count} cached icons`); }
  catch (error) { toast(`Could not clear icon cache: ${error}`); }
});
el("refresh-manifest").addEventListener("click", async () => {
  const button = el("refresh-manifest"); button.disabled = true; button.textContent = "Refreshing…";
  try { const count = await invoke("refresh_manifest_index"); toast(`Cached ${count} community repo entries`); }
  catch (error) { toast(`Manifest refresh failed: ${error}`); }
  finally { button.disabled = false; button.textContent = "Refresh manifest index"; }
});
el("reset-filters").addEventListener("click", async () => {
  try {
    await applyState(await invoke("reset_filters"));
    el("blacklist").value = "";
    el("allowlist").value = (state.settings.allowlist || []).join("\n");
    el("driver-allowlist").value = (state.settings.driver_allowlist || []).join("\n");
    el("hide-system-packages").checked = state.settings.hide_system_packages;
    el("hide-hardware-drivers").checked = state.settings.hide_hardware_drivers;
    el("hide-dev-runtimes").checked = state.settings.hide_dev_runtimes;
    toast("Filters reset to defaults");
  }
  catch (error) { toast(`Could not reset filters: ${error}`); }
});
el("match-remaining").addEventListener("click", async () => {
  if (state.matchingBusy) return;
  state.matchingBusy = true; el("match-remaining").disabled = true; el("progress-line").hidden = false;
  el("match-status").textContent = "GitHub matching is queued…";
  try { await applyState(await invoke("match_remaining")); el("match-status").textContent = "GitHub matching finished."; toast("GitHub matching finished"); }
  catch (error) { el("match-status").textContent = `Matching failed: ${error}`; }
  finally { state.matchingBusy = false; el("match-remaining").disabled = false; el("progress-line").hidden = true; }
});
document.addEventListener("keydown", (event) => {
  if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "k") { event.preventDefault(); el("search").focus(); }
});
listen("scan-progress", (event) => { el("footer-message").textContent = event.payload.message || "Scanning…"; }).catch(() => {});
listen("match-progress", (event) => { const payload = event.payload || {}; el("match-status").textContent = payload.total ? `${payload.message} (${payload.done}/${payload.total})` : payload.message; }).catch(() => {});
listen("icons-ready", (event) => applyState(event.payload).catch(() => {})).catch(() => {});
listen("inventory-updated", (event) => applyState(event.payload).catch(() => {})).catch(() => {});
listen("scan-timing", (event) => {
  const timing = event.payload || {};
  if (timing.phase === "icons") el("footer-message").textContent = `${timing.mode} icon phase · ${timing.processed} entries · ${(timing.elapsed_ms / 1000).toFixed(1)}s`;
  if (timing.phase === "github") el("footer-message").textContent = `GitHub enrichment · ${(timing.elapsed_ms / 1000).toFixed(1)}s`;
}).catch(() => {});
listen("icon-progress", (event) => {
  const { done = 0, total = 0 } = event.payload || {};
  if (total) el("footer-message").textContent = `Extracting icons · ${done}/${total}`;
}).catch(() => {});

(async () => {
  await detectEverything();
  try { await applyState(await invoke("get_state")); }
  catch (error) { toast(`Could not load local state: ${error}`); }
  await scan();
})();

