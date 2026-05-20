const $ = (id) => document.getElementById(id);

/** Resolve `/api/...` against the current page path (works behind a path prefix). */
function apiUrl(pathWithQuery) {
  const path = pathWithQuery.startsWith("/")
    ? pathWithQuery.slice(1)
    : pathWithQuery;
  const { origin, pathname } = window.location;
  const baseDir =
    pathname === "/" || pathname.endsWith("/")
      ? origin + pathname
      : origin + pathname.slice(0, pathname.lastIndexOf("/") + 1);
  return new URL(path, baseDir).href;
}

const STORAGE_SCOPE = "sa-scope";
const STORAGE_BROWSE_MODE = "sa-browse-mode";
const STORAGE_BROWSE_SORT = "sa-browse-sort";
const STORAGE_BROWSE_STATUS = "sa-browse-status";
const STORAGE_BROWSE_MATCH = "sa-browse-match-only";
const STORAGE_BROWSE_SEARCH = "sa-browse-search";
const STORAGE_BROWSE_COMPARE = "sa-browse-compare";

const BROWSE_PAGE_SIZE = 50;

const fetchOpts = { credentials: "same-origin" };

let authConfig = { authRequired: true };
let currentUser = null;

const BROWSE_SORT_VALUES = new Set([
  "num-asc",
  "num-desc",
  "title-asc",
  "constraints-asc",
  "time-asc",
  "time-desc",
  "status",
]);

let state = null;
let currentNext = null;
/** @type {string[]} */
let includeTags = [];
/** @type {string[]} */
let excludeTags = [];
/** @type {"filtered" | "all"} — stats + browse list */
let scopeMode = "filtered";
let browsePage = 0;
let lastBrowseFilterSig = null;

/** @type {string} */
let browseSort = "num-asc";
/** @type {"all" | "queue" | "solved" | "skipped"} */
let browseStatusFilter = "all";
let browseMatchOnly = false;
/** @type {string} */
let browseSearchRaw = "";
/** @type {string} */
let browseCompareUserId = "";

function loadScopeFromStorage() {
  try {
    let m = sessionStorage.getItem(STORAGE_SCOPE);
    if (!m) {
      m = sessionStorage.getItem(STORAGE_BROWSE_MODE);
      if (m) sessionStorage.setItem(STORAGE_SCOPE, m);
    }
    if (m === "all" || m === "filtered") scopeMode = m;
  } catch {
    scopeMode = "filtered";
  }
}

function persistScopeMode() {
  sessionStorage.setItem(STORAGE_SCOPE, scopeMode);
}

function loadBrowsePrefsFromStorage() {
  try {
    const s = sessionStorage.getItem(STORAGE_BROWSE_SORT);
    if (s && BROWSE_SORT_VALUES.has(s)) browseSort = s;
    const st = sessionStorage.getItem(STORAGE_BROWSE_STATUS);
    if (st === "all" || st === "queue" || st === "solved" || st === "skipped") {
      browseStatusFilter = st;
    }
    browseMatchOnly = sessionStorage.getItem(STORAGE_BROWSE_MATCH) === "1";
    const q = sessionStorage.getItem(STORAGE_BROWSE_SEARCH);
    if (typeof q === "string") browseSearchRaw = q;
  } catch {
    /* keep defaults */
  }
}

function persistBrowseSort() {
  try {
    sessionStorage.setItem(STORAGE_BROWSE_SORT, browseSort);
  } catch {
    /* ignore */
  }
}

function persistBrowseStatusFilter() {
  try {
    sessionStorage.setItem(STORAGE_BROWSE_STATUS, browseStatusFilter);
  } catch {
    /* ignore */
  }
}

function persistBrowseMatchOnly() {
  try {
    sessionStorage.setItem(STORAGE_BROWSE_MATCH, browseMatchOnly ? "1" : "0");
  } catch {
    /* ignore */
  }
}

function persistBrowseSearch() {
  try {
    sessionStorage.setItem(STORAGE_BROWSE_SEARCH, browseSearchRaw);
  } catch {
    /* ignore */
  }
}

function syncBrowseControlsFromState() {
  const sortEl = $("browse-sort");
  const statusWrap = $("browse-status-wrap");
  const statusEl = $("browse-status");
  const compareEl = $("browse-compare-user");
  const matchEl = $("browse-match-only");
  const searchEl = $("browse-search");
  if (sortEl) sortEl.value = browseSort;
  if (statusEl) statusEl.value = browseStatusFilter;
  if (compareEl && document.activeElement !== compareEl) {
    compareEl.value = browseCompareUserId;
  }
  if (statusWrap) statusWrap.hidden = isCompareMode();
  if (matchEl) matchEl.checked = browseMatchOnly;
  if (searchEl && document.activeElement !== searchEl) {
    searchEl.value = browseSearchRaw;
  }
}

function browseStatusRank(p) {
  if (p.solved) return 2;
  if (p.skipped) return 1;
  return 0;
}

function compareBrowseTimeAsc(a, b) {
  const ta = Number.isFinite(a.timeSeconds) ? a.timeSeconds : null;
  const tb = Number.isFinite(b.timeSeconds) ? b.timeSeconds : null;
  if (ta == null && tb == null) return a.number - b.number;
  if (ta == null) return 1;
  if (tb == null) return -1;
  if (ta !== tb) return ta - tb;
  return a.number - b.number;
}

function browseRowPassesStatus(p) {
  switch (browseStatusFilter) {
    case "queue":
      return !p.solved && !p.skipped;
    case "solved":
      return !!p.solved;
    case "skipped":
      return !!p.skipped && !p.solved;
    default:
      return true;
  }
}

function browseRowPassesMatchOnly(p) {
  if (scopeMode !== "all" || !browseMatchOnly) return true;
  return p.matchesFilter !== false;
}

function browseRowPassesSearch(p) {
  const q = browseSearchRaw.trim().toLowerCase();
  if (!q) return true;
  const hay = `${p.title || ""}\n${p.constraints || ""}\n${p.setter || ""}`.toLowerCase();
  return hay.includes(q);
}

function sortBrowseList(list) {
  const out = list.slice();
  switch (browseSort) {
    case "num-desc":
      out.sort((a, b) => b.number - a.number);
      break;
    case "title-asc":
      out.sort((a, b) => {
        const c = String(a.title || "").localeCompare(
          String(b.title || ""),
          undefined,
          { sensitivity: "base" }
        );
        return c !== 0 ? c : a.number - b.number;
      });
      break;
    case "constraints-asc":
      out.sort((a, b) => {
        const c = String(a.constraints || "").localeCompare(
          String(b.constraints || ""),
          undefined,
          { sensitivity: "base" }
        );
        return c !== 0 ? c : a.number - b.number;
      });
      break;
    case "time-asc":
      out.sort(compareBrowseTimeAsc);
      break;
    case "time-desc":
      out.sort((a, b) => compareBrowseTimeAsc(b, a));
      break;
    case "status":
      out.sort((a, b) => {
        const ra = browseStatusRank(a);
        const rb = browseStatusRank(b);
        if (ra !== rb) return ra - rb;
        return a.number - b.number;
      });
      break;
    default:
      out.sort((a, b) => a.number - b.number);
  }
  return out;
}

function isCompareMode() {
  return browseCompareUserId !== "";
}

function browseRowPassesCompare(p) {
  if (!isCompareMode()) return true;
  return p.timeSeconds != null && p.compareTimeSeconds != null;
}

function prepareBrowseList() {
  const raw = getBrowseList();
  let list = raw.filter(
    (p) =>
      (isCompareMode() || browseRowPassesStatus(p)) &&
      browseRowPassesMatchOnly(p) &&
      browseRowPassesSearch(p) &&
      browseRowPassesCompare(p)
  );
  list = sortBrowseList(list);
  return { list, rawLen: raw.length };
}

function tagsToQueryValue(tags) {
  return tags.map((t) => t.trim()).filter(Boolean).join("\n");
}

function parseFilterValue(raw) {
  const lines = String(raw || "")
    .split(/\r?\n/)
    .map((s) => s.trim())
    .filter(Boolean);
  const out = [];
  const seen = new Set();
  for (const line of lines) {
    const key = line.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(line);
  }
  return out;
}

function filterSignature() {
  return `${tagsToQueryValue(includeTags)}\0${tagsToQueryValue(excludeTags)}`;
}

async function saveFiltersToDb() {
  const res = await fetch(apiUrl("api/filters"), {
    ...fetchOpts,
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      include: tagsToQueryValue(includeTags),
      exclude: tagsToQueryValue(excludeTags),
    }),
  });
  if (!res.ok) throw new Error(await res.text());
}

async function loadState() {
  let url = "api/state";
  if (browseCompareUserId) {
    url += `?compareUserId=${encodeURIComponent(browseCompareUserId)}`;
  }
  const res = await fetch(apiUrl(url), fetchOpts);
  if (res.status === 401) {
    window.location.href = apiUrl("api/auth/login");
    throw new Error("Sign in required");
  }
  if (!res.ok) throw new Error(await res.text());
  state = await res.json();
  includeTags = parseFilterValue(state.include);
  excludeTags = parseFilterValue(state.exclude);
  if (state.auth?.user) currentUser = state.auth.user;
  populateCompareUserSelect();
  return state;
}

function populateCompareUserSelect() {
  const sel = $("browse-compare-user");
  if (!sel) return;
  const keep = browseCompareUserId;
  sel.innerHTML = '<option value="">—</option>';
  const users = state?.users || [];
  for (const u of users) {
    const o = document.createElement("option");
    o.value = String(u.id);
    o.textContent = u.displayName || `User ${u.id}`;
    sel.appendChild(o);
  }
  if ([...sel.options].some((o) => o.value === keep)) sel.value = keep;
}

function renderAuthChrome() {
  const login = $("btn-login");
  const logout = $("btn-logout");
  const label = $("auth-user");
  if (!login || !logout || !label) return;

  login.href = apiUrl("api/auth/login");

  if (currentUser) {
    login.hidden = true;
    logout.hidden = false;
    label.hidden = false;
    label.textContent = currentUser.displayName || currentUser.email || "Signed in";
  } else {
    login.hidden = false;
    logout.hidden = true;
    label.hidden = true;
  }
}

async function initAuth() {
  const cfgRes = await fetch(apiUrl("api/auth/config"), fetchOpts);
  if (cfgRes.ok) authConfig = await cfgRes.json();

  const meRes = await fetch(apiUrl("api/auth/me"), fetchOpts);
  if (meRes.ok) {
    currentUser = await meRes.json();
  } else if (authConfig.authRequired) {
    window.location.href = apiUrl("api/auth/login");
    throw new Error("Sign in required");
  }
  renderAuthChrome();
}

function loadBrowseCompareFromStorage() {
  try {
    const v = sessionStorage.getItem(STORAGE_BROWSE_COMPARE);
    browseCompareUserId = v && /^\d+$/.test(v) ? v : "";
  } catch {
    browseCompareUserId = "";
  }
}

function persistBrowseCompare() {
  try {
    if (browseCompareUserId) {
      sessionStorage.setItem(STORAGE_BROWSE_COMPARE, browseCompareUserId);
    } else {
      sessionStorage.removeItem(STORAGE_BROWSE_COMPARE);
    }
  } catch {
    /* ignore */
  }
}

function compareUserDisplayName() {
  const sel = $("browse-compare-user");
  if (!sel || !browseCompareUserId) return "them";
  const opt = sel.selectedOptions[0];
  return opt?.textContent || "them";
}

function fillConstraintSelect(constraints) {
  const sel = $("constraint-select");
  const keep = sel.value;
  sel.innerHTML = "";
  const opt0 = document.createElement("option");
  opt0.value = "";
  opt0.textContent = "— Choose from sheet —";
  sel.appendChild(opt0);
  const byNorm = new Map();
  for (const c of constraints) {
    const display = String(c).trim().replace(/\s+/g, " ");
    const key = display.toLowerCase();
    if (!key) continue;
    if (!byNorm.has(key)) byNorm.set(key, display);
  }
  const sorted = [...byNorm.values()].sort((a, b) =>
    a.localeCompare(b, undefined, { sensitivity: "base" })
  );
  for (const c of sorted) {
    const o = document.createElement("option");
    o.value = c;
    o.textContent = c;
    sel.appendChild(o);
  }
  if ([...sel.options].some((o) => o.value === keep)) sel.value = keep;
}

function renderChipLists() {
  renderChipContainer($("include-chips"), includeTags, "include");
  renderChipContainer($("exclude-chips"), excludeTags, "exclude");
}

function renderChipContainer(el, tags, which) {
  el.innerHTML = "";
  tags.forEach((text, idx) => {
    const wrap = document.createElement("span");
    wrap.className = which === "exclude" ? "chip exclude" : "chip";
    const label = document.createElement("span");
    label.textContent = text;
    const rm = document.createElement("button");
    rm.type = "button";
    rm.setAttribute("aria-label", `Remove ${text}`);
    rm.textContent = "×";
    rm.addEventListener("click", async () => {
      if (which === "include") includeTags.splice(idx, 1);
      else excludeTags.splice(idx, 1);
      try {
        await saveFiltersToDb();
        await refreshAll();
      } catch (err) {
        setMsg(String(err.message || err), true);
      }
    });
    wrap.appendChild(label);
    wrap.appendChild(rm);
    el.appendChild(wrap);
  });
}

function getPickerValue() {
  const sel = $("constraint-select").value.trim();
  const cust = $("constraint-custom").value.trim();
  if (sel) return sel;
  if (cust) return cust;
  return "";
}

function hasTagInsensitive(list, t) {
  const low = t.toLowerCase();
  return list.some((x) => x.toLowerCase() === low);
}

function addTag(which, raw) {
  const t = String(raw || "").trim();
  if (!t) return false;
  const list = which === "include" ? includeTags : excludeTags;
  const other = which === "include" ? excludeTags : includeTags;
  if (hasTagInsensitive(list, t)) return false;
  if (hasTagInsensitive(other, t)) {
    setMsg(
      `"${t}" is already in the ${which === "include" ? "exclude" : "include"} list. Remove it there first.`,
      true
    );
    return false;
  }
  list.push(t);
  $("constraint-custom").value = "";
  $("constraint-select").value = "";
  renderChipLists();
  return true;
}

function formatIntervalHuman(ms) {
  if (!Number.isFinite(ms) || ms < 1000) return "—";
  if (ms % 86_400_000 === 0) return `${ms / 86_400_000} day(s)`;
  if (ms % 3_600_000 === 0) return `${ms / 3_600_000} hour(s)`;
  if (ms % 60_000 === 0) return `${ms / 60_000} minute(s)`;
  if (ms % 1000 === 0) return `${ms / 1000} second(s)`;
  return `${Math.round(ms / 1000)}s`;
}

function parseFlexibleTime(str) {
  if (str == null || String(str).trim() === "") return null;
  const s = String(str).trim().replace(/\s+/g, "");
  const parts = s.split(":").map((p) => p.trim());
  if (parts.some((p) => p === "" || !/^\d+$/.test(p))) return null;
  if (parts.length === 3) {
    const h = parseInt(parts[0], 10);
    const m = parseInt(parts[1], 10);
    const sec = parseInt(parts[2], 10);
    if (m > 59 || sec > 59) return null;
    return h * 3600 + m * 60 + sec;
  }
  if (parts.length === 2) {
    const minutes = parseInt(parts[0], 10);
    const sec = parseInt(parts[1], 10);
    if (sec > 59) return null;
    return minutes * 60 + sec;
  }
  return null;
}

function timeFromCombinedInput() {
  return parseFlexibleTime($("t-combined").value);
}

function setTimeInputs(seconds) {
  if (seconds == null || seconds === "") {
    $("t-combined").value = "";
    return;
  }
  const n = parseInt(String(seconds), 10);
  if (!Number.isFinite(n) || n <= 0) {
    $("t-combined").value = "";
    return;
  }
  $("t-combined").value = formatHMS(n);
}

function syncVideoRadios(p) {
  const v = p?.videoUsed;
  const val =
    v === "partial" ? "partial" : v === "full" ? "full" : "none";
  for (const input of document.querySelectorAll('input[name="video-used"]')) {
    input.checked = input.value === val;
  }
}

function getSelectedVideoUsed() {
  const el = document.querySelector('input[name="video-used"]:checked');
  return el && el.value ? el.value : "none";
}

function puzzleStatusLabel(p) {
  if (p.solved) return "Solved";
  if (p.skipped) return "Skip";
  return "";
}

function renderNext() {
  const next = state.next;
  currentNext = next;
  const msg = $("next-msg");
  msg.textContent = "";
  msg.classList.remove("err");

  if (!next) {
    $("next-label").textContent = "No puzzle";
    $("next-number").textContent = "";
    $("next-title").textContent =
      "No matching puzzles in queue (solved or skipped, or adjust filters).";
    $("next-setter").textContent = "";
    $("next-constraints").textContent = "";
    $("next-links").innerHTML = "";
    setTimeInputs(null);
    syncVideoRadios(null);
    return;
  }

  if (next.skipped) {
    $("next-label").textContent = "Skipped puzzle";
  } else if (next.solved) {
    $("next-label").textContent = "Solved puzzle";
  } else {
    $("next-label").textContent = "Next puzzle";
  }
  $("next-number").textContent = `#${next.number}`;
  $("next-title").textContent = next.title || "(untitled)";
  $("next-setter").textContent = next.setter ? `Setter: ${next.setter}` : "";
  $("next-constraints").textContent = next.constraints || "—";

  const links = $("next-links");
  links.innerHTML = "";
  if (next.puzzleLink) {
    const a = document.createElement("a");
    a.href = next.puzzleLink;
    a.target = "_blank";
    a.rel = "noopener";
    a.textContent = "Puzzle";
    links.appendChild(a);
  }
  if (next.videoLink) {
    const a = document.createElement("a");
    a.href = next.videoLink;
    a.target = "_blank";
    a.rel = "noopener";
    a.textContent = "Solution";
    links.appendChild(a);
  }

  setTimeInputs(next.timeSeconds);
  syncVideoRadios(next);
}

/** Stats for the stats card — always from the puzzle rows in scope (catalog vs filtered). */
function statsFromPuzzleList(list) {
  const solved = list.filter((p) => p.solved);
  const skipped = list.filter((p) => p.skipped && !p.solved);
  const active = list.filter((p) => !p.solved && !p.skipped);
  const withTime = solved.filter((p) => p.timeSeconds != null);
  const sum = withTime.reduce((a, p) => a + p.timeSeconds, 0);
  const avg =
    withTime.length > 0 ? Math.round(sum / withTime.length) : null;
  return {
    totalPuzzles: list.length,
    solvedCount: solved.length,
    skippedCount: skipped.length,
    activeRemaining: active.length,
    averageFormatted: avg != null ? formatHMS(avg) : "",
  };
}

function currentStats() {
  if (!state) return null;
  const list =
    scopeMode === "all"
      ? Array.isArray(state.catalog)
        ? state.catalog
        : state.puzzles || []
      : state.puzzles || [];
  return statsFromPuzzleList(list);
}

function renderStats() {
  const s = currentStats();
  if (!s) return;
  $("st-solved").textContent = `${s.solvedCount} / ${s.totalPuzzles}`;
  $("st-skipped").textContent = `${s.skippedCount} / ${s.totalPuzzles}`;
  $("st-remain").textContent = String(s.activeRemaining);
  $("st-avg").textContent = s.averageFormatted || "—";
  $("scope-mode").value = scopeMode;
}

function getCatalog() {
  if (!state) return [];
  if (Array.isArray(state.catalog)) return state.catalog;
  return state.puzzles || [];
}

function getBrowseList() {
  if (!state) return [];
  if (scopeMode === "all") return getCatalog();
  return state.puzzles || [];
}

function renderBrowsePager(total, pageCount) {
  const el = $("browse-pager");
  if (!total) {
    el.innerHTML = "";
    return;
  }
  const cur = browsePage + 1;
  const atStart = browsePage <= 0;
  const atEnd = browsePage >= pageCount - 1;
  el.innerHTML = `
    <span class="pager-info">Page ${cur} of ${pageCount} (${BROWSE_PAGE_SIZE} / page)</span>
    <button type="button" class="btn ghost" data-pager="first" ${atStart ? "disabled" : ""}>« First</button>
    <button type="button" class="btn ghost" data-pager="prev" ${atStart ? "disabled" : ""}>‹ Prev</button>
    <button type="button" class="btn ghost" data-pager="next" ${atEnd ? "disabled" : ""}>Next ›</button>
    <button type="button" class="btn ghost" data-pager="last" ${atEnd ? "disabled" : ""}>Last »</button>
  `;
  el.querySelectorAll("[data-pager]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const a = btn.dataset.pager;
      if (a === "first") browsePage = 0;
      else if (a === "prev") browsePage = Math.max(0, browsePage - 1);
      else if (a === "next") browsePage = Math.min(pageCount - 1, browsePage + 1);
      else if (a === "last") browsePage = pageCount - 1;
      renderBrowse();
    });
  });
}

function renderBrowse() {
  const tbody = $("browse-body");
  tbody.innerHTML = "";

  const matchWrap = $("browse-match-wrap");
  if (matchWrap) matchWrap.hidden = scopeMode !== "all";

  const comparing = isCompareMode();
  const thCompare = $("browse-th-compare");
  const thFocus = $("browse-th-focus");
  if (thCompare) {
    thCompare.hidden = !comparing;
    thCompare.textContent = comparing
      ? `${compareUserDisplayName()}'s time`
      : "Their time";
  }
  if (thFocus) thFocus.hidden = comparing;

  syncBrowseControlsFromState();

  const { list, rawLen } = prepareBrowseList();
  const total = list.length;
  const hasActiveFilters =
    (includeTags && includeTags.length > 0) ||
    (excludeTags && excludeTags.length > 0);

  $("browse-scope-note").textContent =
    scopeMode === "all"
      ? "List: all puzzles (same scope as Stats)"
      : "List: filtered (same scope as Stats)";

  const pageCount = Math.max(1, Math.ceil(total / BROWSE_PAGE_SIZE));
  browsePage = Math.max(0, Math.min(browsePage, pageCount - 1));
  const start = browsePage * BROWSE_PAGE_SIZE;
  const pageRows = list.slice(start, start + BROWSE_PAGE_SIZE);

  for (const p of pageRows) {
    const tr = document.createElement("tr");
    if (
      scopeMode === "all" &&
      hasActiveFilters &&
      p.matchesFilter === false
    ) {
      tr.className = "row-outside-filter";
      tr.title = "Does not match current include / exclude filters";
    }
    const compareLabel = comparing
      ? `${compareUserDisplayName()}'s time`
      : "Their time";
    const compareCell = comparing
      ? `<td class="num" data-label="${escapeHtml(compareLabel)}">${escapeHtml(p.compareTimeFormatted || "")}</td>`
      : "";
    const focusCell = comparing
      ? ""
      : `<td class="browse-action-cell"><button type="button" class="btn ghost btn-focus" data-n="${p.number}">Focus</button></td>`;
    tr.innerHTML = `
      <td class="num" data-label="#">${p.number}</td>
      <td data-label="Title">${escapeHtml(p.title)}</td>
      <td data-label="Constraints">${escapeHtml(p.constraints)}</td>
      <td data-label="Status">${escapeHtml(puzzleStatusLabel(p))}</td>
      <td class="num" data-label="Time">${p.timeFormatted || ""}</td>
      ${compareCell}
      <td data-label="Video">${escapeHtml(p.videoUsedLabel || "")}</td>
      ${focusCell}
    `;
    tbody.appendChild(tr);
  }
  if (!comparing) {
    tbody.querySelectorAll(".btn-focus").forEach((btn) => {
      btn.addEventListener("click", () => {
        focusPuzzle(parseInt(btn.dataset.n, 10));
      });
    });
  }

  renderBrowsePager(total, pageCount);

  const note = $("browse-note");
  if (total === 0) {
    if (comparing) {
      note.textContent = `No puzzles with times for both you and ${compareUserDisplayName()}.`;
    } else if (rawLen === 0) {
      note.textContent =
        scopeMode === "filtered"
          ? "No puzzles match the current filters."
          : "No puzzles loaded.";
    } else {
      note.textContent =
        "No puzzles match the browse filters (status, search, or matching constraints only).";
    }
    return;
  }

  const from = start + 1;
  const to = start + pageRows.length;
  let noteText;
  if (scopeMode === "filtered") {
    noteText = `${total} puzzle(s) in filtered list. Rows ${from}–${to} of ${total}.`;
  } else if (hasActiveFilters) {
    const matching = getCatalog().filter((p) => p.matchesFilter !== false)
      .length;
    noteText = `${rawLen} puzzles in catalog (${matching} match constraint filters). Rows ${from}–${to} of ${total}. Dimmed rows are outside the filter.`;
  } else {
    noteText = `${rawLen} puzzles in catalog. Rows ${from}–${to} of ${total}.`;
  }
  if (total < rawLen) {
    noteText += ` (${total} of ${rawLen} rows pass browse filters.)`;
  }
  note.textContent = noteText;
}

function escapeHtml(s) {
  return String(s)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

async function focusPuzzle(num) {
  const p = getCatalog().find((x) => x.number === num);
  if (!p) return;
  state.next = { ...p };
  renderNext();
  $("browse-wrap").open = false;
  window.scrollTo({ top: 0, behavior: "smooth" });
}

async function putProgress(num, body) {
  const res = await fetch(apiUrl(`api/progress/${num}`), {
    ...fetchOpts,
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  if (!res.ok) {
    const err = await res.json().catch(() => ({}));
    throw new Error(err.error || res.statusText);
  }
}

function setMsg(text, isErr) {
  const el = $("next-msg");
  el.textContent = text;
  el.classList.toggle("err", !!isErr);
}

function updateSyncStatus() {
  const st = $("sync-status");
  const intervalMs = state.sheetSyncIntervalMs;
  const intervalLabel = formatIntervalHuman(intervalMs);
  if (state.lastSyncError) {
    st.textContent = `Last sync error: ${state.lastSyncError} · Auto-refresh: every ${intervalLabel}`;
  } else if (state.lastSyncAt) {
    st.textContent = `Sheet data from ${new Date(state.lastSyncAt).toLocaleString()} · Auto-refresh: every ${intervalLabel}`;
  } else {
    st.textContent = `Auto-refresh from sheet: every ${intervalLabel}`;
  }
}

async function refreshAll() {
  await loadState();
  const sig = JSON.stringify({ include: includeTags, exclude: excludeTags });
  if (lastBrowseFilterSig !== null && sig !== lastBrowseFilterSig) {
    browsePage = 0;
  }
  lastBrowseFilterSig = sig;
  fillConstraintSelect(state.uniqueConstraints || []);
  renderChipLists();
  renderNext();
  renderStats();
  renderBrowse();
  updateSyncStatus();
}

async function onRefreshSheet() {
  $("btn-refresh").disabled = true;
  try {
    const res = await fetch(apiUrl("api/refresh"), { ...fetchOpts, method: "POST" });
    if (!res.ok) {
      const j = await res.json().catch(() => ({}));
      throw new Error(j.error || "Refresh failed");
    }
    await refreshAll();
  } catch (e) {
    $("sync-status").textContent = String(e.message || e);
  } finally {
    $("btn-refresh").disabled = false;
  }
}

$("btn-add-include").addEventListener("click", async () => {
  const v = getPickerValue();
  if (!v) {
    setMsg("Pick a constraint from the list or enter custom text.", true);
    return;
  }
  setMsg("", false);
  if (!addTag("include", v)) {
    if (hasTagInsensitive(includeTags, v)) setMsg("Already in include list.", true);
    return;
  }
  try {
    await saveFiltersToDb();
    await refreshAll();
  } catch (e) {
    setMsg(String(e.message || e), true);
  }
});

$("btn-add-exclude").addEventListener("click", async () => {
  const v = getPickerValue();
  if (!v) {
    setMsg("Pick a constraint from the list or enter custom text.", true);
    return;
  }
  setMsg("", false);
  if (!addTag("exclude", v)) {
    if (hasTagInsensitive(excludeTags, v)) setMsg("Already in exclude list.", true);
    return;
  }
  try {
    await saveFiltersToDb();
    await refreshAll();
  } catch (e) {
    setMsg(String(e.message || e), true);
  }
});

$("btn-clear-filters").addEventListener("click", async () => {
  includeTags = [];
  excludeTags = [];
  renderChipLists();
  try {
    await saveFiltersToDb();
    await refreshAll();
  } catch (e) {
    setMsg(String(e.message || e), true);
  }
});

$("btn-refresh").addEventListener("click", onRefreshSheet);

$("btn-solved").addEventListener("click", async () => {
  if (!currentNext) return;
  try {
    const raw = $("t-combined").value.trim();
    const sec = raw ? timeFromCombinedInput() : null;
    if (raw && sec == null) {
      setMsg("Could not parse that time. Use a format like 0:04:50.", true);
      return;
    }
    const body = {
      solved: true,
      videoUsed: getSelectedVideoUsed(),
    };
    if (sec != null) body.timeSeconds = sec;
    await putProgress(currentNext.number, body);
    setMsg("Marked solved.");
    await refreshAll();
  } catch (e) {
    setMsg(String(e.message || e), true);
  }
});

$("btn-skip").addEventListener("click", async () => {
  if (!currentNext) return;
  try {
    await putProgress(currentNext.number, {
      skipped: true,
      videoUsed: getSelectedVideoUsed(),
    });
    setMsg("Marked skip (won’t do).");
    await refreshAll();
  } catch (e) {
    setMsg(String(e.message || e), true);
  }
});

$("btn-active").addEventListener("click", async () => {
  if (!currentNext) return;
  try {
    await putProgress(currentNext.number, { active: true });
    setMsg("Back in queue (not solved, not skipped).");
    await refreshAll();
  } catch (e) {
    setMsg(String(e.message || e), true);
  }
});

$("btn-reset").addEventListener("click", async () => {
  if (!currentNext) return;
  try {
    await putProgress(currentNext.number, {
      clearStatus: true,
      clearTime: true,
      videoUsed: null,
    });
    setTimeInputs(null);
    syncVideoRadios(null);
    setMsg("Reset.");
    await refreshAll();
  } catch (e) {
    setMsg(String(e.message || e), true);
  }
});

function formatHMS(totalSeconds) {
  const h = Math.floor(totalSeconds / 3600);
  const m = Math.floor((totalSeconds % 3600) / 60);
  const s = totalSeconds % 60;
  return `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
}

function setImportMsg(text, isErr) {
  const el = $("import-msg");
  el.textContent = text;
  el.classList.toggle("err", !!isErr);
}

$("btn-import").addEventListener("click", async () => {
  const url = $("import-url").value.trim();
  if (!url) {
    setImportMsg("Enter a CSV export URL.", true);
    return;
  }
  $("btn-import").disabled = true;
  setImportMsg("Importing…", false);
  try {
    const res = await fetch(apiUrl("api/import-from-url"), {
      ...fetchOpts,
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        url,
        replaceAll: $("import-replace-all").checked,
      }),
    });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.error || res.statusText);
    setImportMsg(`Imported ${data.importedCount} puzzle row(s).`, false);
    await refreshAll();
  } catch (e) {
    setImportMsg(String(e.message || e), true);
  } finally {
    $("btn-import").disabled = false;
  }
});

$("scope-mode").addEventListener("change", () => {
  scopeMode = $("scope-mode").value === "all" ? "all" : "filtered";
  browsePage = 0;
  persistScopeMode();
  renderStats();
  renderBrowse();
});

$("browse-sort").addEventListener("change", () => {
  browseSort = $("browse-sort").value;
  if (!BROWSE_SORT_VALUES.has(browseSort)) browseSort = "num-asc";
  browsePage = 0;
  persistBrowseSort();
  renderBrowse();
});

$("browse-status").addEventListener("change", () => {
  const v = $("browse-status").value;
  browseStatusFilter =
    v === "queue" || v === "solved" || v === "skipped" ? v : "all";
  browsePage = 0;
  persistBrowseStatusFilter();
  renderBrowse();
});

$("browse-match-only").addEventListener("change", () => {
  browseMatchOnly = $("browse-match-only").checked;
  browsePage = 0;
  persistBrowseMatchOnly();
  renderBrowse();
});

$("browse-search").addEventListener("input", () => {
  browseSearchRaw = $("browse-search").value;
  browsePage = 0;
  persistBrowseSearch();
  renderBrowse();
});

$("browse-compare-user")?.addEventListener("change", async () => {
  const v = $("browse-compare-user").value;
  browseCompareUserId = v && /^\d+$/.test(v) ? v : "";
  if (isCompareMode()) browseStatusFilter = "all";
  browsePage = 0;
  persistBrowseCompare();
  try {
    await refreshAll();
  } catch (e) {
    setMsg(String(e.message || e), true);
  }
});

$("btn-logout")?.addEventListener("click", async () => {
  try {
    await fetch(apiUrl("api/auth/logout"), { ...fetchOpts, method: "POST" });
    window.location.href = apiUrl("api/auth/login");
  } catch (e) {
    setMsg(String(e.message || e), true);
  }
});

loadScopeFromStorage();
loadBrowsePrefsFromStorage();
loadBrowseCompareFromStorage();
syncBrowseControlsFromState();
renderChipLists();
initAuth()
  .then(() => refreshAll())
  .catch((e) => {
    $("next-title").textContent = "Failed to load";
    setMsg(String(e.message || e), true);
  });
