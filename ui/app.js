"use strict";
const byId = (id) => document.getElementById(id);
const desktop = window.__TAURI__;
const invoke = (command, args = {}) =>
  desktop
    ? desktop.core.invoke(command, args)
    : Promise.reject(new Error("请在桌面应用中打开日志"));
const el = (tag, cls, value) => {
  const n = document.createElement(tag);
  if (cls) n.className = cls;
  if (value !== undefined) n.textContent = value;
  return n;
};
const statusText = (value, tone = running ? "busy" : "ready") => {
  const label = byId("status");
  label.textContent = value;
  label.parentElement.dataset.tone = tone;
};
const failure = (error) => statusText(String(error?.message || error), "error");
const fmt = (value) => value.toLocaleString("zh-CN");
const tokenise = (text) =>
  text
    .split(/[;；\n]+/)
    .map((s) => s.trim())
    .filter(Boolean);
const lineHeight = parseFloat(
    getComputedStyle(document.documentElement).getPropertyValue("--hit-height"),
  ),
  pageSize = 100,
  prefKey = "logsearch.desktop.preferences.v2";
let roots = [],
  nodes = new Map(),
  parents = new Map(),
  treeButtons = new Map(),
  leaves = [],
  expanded = new Set(),
  groups = new Map(),
  order = [],
  total = 0;
let requestId = 0,
  running = false,
  selectedKey = null,
  activeKey = null,
  activeHit = null,
  resultId = 0;
let page = [],
  pageStart = 1,
  eof = true,
  readVersion = 0,
  contextVersion = 0,
  hitFrame = false,
  treeFrame = false,
  pendingReadPaint = false,
  dirtyLines = new Set(),
  pageKey = null,
  contextRows = [];
let readingPositions = new Map();
let readerReady = false;
let extending = false,
  loadingPage = false,
  readerPointerDown = false,
  appliedQuery = null;
let filterOnly = false,
  appliedFilters = false,
  matchedSources = false,
  preferMatchedSources = false,
  hasSearch = false,
  userNavigated = false;
let historyItems = [],
  favorites = [],
  dark = false,
  queryEncoding = "auto",
  filesErrored = 0,
  truncatedFiles = 0;
const emptyReader = byId("reader").firstElementChild.cloneNode(true);
const selectedLevels = () =>
  [...byId("levels").querySelectorAll(":checked")].map((c) => c.value);
function refreshFavorite() {
  const active = favorites.includes(byId("query").value.trim());
  const button = byId("favorite");
  button.setAttribute("aria-pressed", active);
  button.title = button.ariaLabel = active
    ? "取消收藏当前关键词"
    : "收藏当前关键词";
}
function refreshTheme() {
  const theme = dark ? "dark" : "light";
  document.documentElement.dataset.theme = theme;
  const nativeWindow = desktop?.window?.getCurrentWindow?.();
  if (nativeWindow?.setTheme) nativeWindow.setTheme(theme).catch(failure);
  byId("theme").textContent = dark ? "\uE706" : "\uE708";
  byId("theme").title = byId("theme").ariaLabel = dark
    ? "切换到浅色"
    : "切换到深色";
}
function bounded(id, min, max, fallback) {
  const n = byId(id).valueAsNumber;
  return Number.isFinite(n)
    ? Math.min(max, Math.max(min, Math.round(n)))
    : fallback;
}
function displayPrefs() {
  document.documentElement.style.setProperty(
    "--log-size",
    bounded("fontSize", 10, 32, 14) + "px",
  );
  document.body.classList.toggle("wrap", byId("wrap").checked);
}
function save() {
  const settings = {
    dark,
    wrap: byId("wrap").checked,
    fontPx: bounded("fontSize", 10, 32, 14),
    context: bounded("radius", 0, 50, 5),
    encoding: byId("encoding").value,
    match_mode: byId("mode").value,
    regex: byId("regex").checked,
    case: byId("case").checked,
    advanced: !byId("filters").hidden,
  };
  try {
    localStorage.setItem(
      prefKey,
      JSON.stringify({ history: historyItems, favorites, settings }),
    );
  } catch {
    /* Storage can be disabled in preview. */
  }
}
async function restore() {
  let pref;
  let currentTheme = false;
  try {
    pref = JSON.parse(localStorage.getItem(prefKey));
    currentTheme = typeof pref?.settings?.dark === "boolean";
    pref ??= JSON.parse(
      localStorage.getItem("logsearch.desktop.preferences.v1"),
    );
  } catch {
    /* Invalid preferences use defaults. */
  }
  if (!pref && desktop) {
    try {
      pref = await invoke("load_preferences");
    } catch {
      /* A first launch can have no preferences. */
    }
  }
  const s = pref?.settings || {};
  historyItems = (pref?.history || [])
    .filter((v) => typeof v === "string")
    .slice(0, 20);
  favorites = (pref?.favorites || [])
    .filter((v) => typeof v === "string")
    .slice(0, 20);
  dark = currentTheme ? s.dark : false;
  byId("wrap").checked = s.wrap !== false;
  byId("fontSize").value =
    s.fontPx ?? Math.round(((s.font_size || 10.5) * 4) / 3);
  byId("radius").value = s.context ?? 5;
  byId("mode").value = ["all", "全部"].includes(s.match_mode) ? "all" : "any";
  byId("encoding").value =
    s.encoding === "自动" ? "auto" : s.encoding || "auto";
  byId("regex").checked = !!s.regex;
  byId("case").checked = !!s.case;
  toggleFilters(!!s.advanced);
  refreshTheme();
  displayPrefs();
  refreshFavorite();
  save();
}
function toggleFilters(open) {
  byId("filters").hidden = !open;
  byId("advanced").setAttribute("aria-expanded", open);
}
function togglePopup(id, anchor) {
  const p = byId(id),
    show = p.hidden;
  closePopups();
  if (!show) return;
  p.hidden = false;
  anchor.setAttribute("aria-expanded", true);
  const box = anchor.getBoundingClientRect();
  p.style.top = `${box.bottom + 4}px`;
  p.style.left = `${Math.max(4, Math.min(box.right - p.offsetWidth, window.innerWidth - p.offsetWidth - 4))}px`;
  p.querySelector("button, input, select")?.focus({ preventScroll: true });
}
function closePopups(restoreFocus = false) {
  let trigger = null;
  for (const [panel, button] of [
    ["prefsPanel", "preferences"],
    ["historyPanel", "history"],
    ["sourceMenu", null],
  ]) {
    const p = byId(panel);
    if (!p || p.hidden) continue;
    trigger = button ? byId(button) : treeButtons.get(p.dataset.sourceKey);
    p.hidden = true;
    if (button) byId(button).setAttribute("aria-expanded", false);
  }
  if (restoreFocus) trigger?.focus({ preventScroll: true });
}
function populateHistory() {
  const p = byId("historyPanel");
  p.replaceChildren();
  for (const [title, items] of [
    ["收藏", favorites],
    ["最近搜索", historyItems],
  ]) {
    if (!items.length) continue;
    p.append(el("small", null, title));
    for (const v of items) {
      const b = el("button", null, v);
      b.title = v;
      b.onclick = () => {
        byId("query").value = v;
        closePopups();
        refreshFavorite();
        refreshFilterState();
        byId("query").focus();
      };
      p.append(b);
    }
  }
  if (!p.childElementCount) p.append(el("small", null, "暂无历史或收藏"));
}
function resetReader() {
  ++readVersion;
  ++contextVersion;
  page = [];
  pageStart = 1;
  eof = true;
  byId("reader").replaceChildren(emptyReader.cloneNode(true));
  byId("fileName").textContent = "";
  byId("context").replaceChildren();
  updateButtons();
}
function setRoots(next) {
  readingPositions.clear();
  readerReady = false;
  roots = [];
  const previous = nodes;
  nodes = new Map();
  leaves = [];
  parents.clear();
  // The same file can arrive both as a root and inside an imported folder.
  // Rust searches each source key once, in its first position in the tree.
  function visit(source, parent, siblings) {
    let node = nodes.get(source.key);
    if (!node) {
      node = source.children ? { ...source, children: [] } : source;
      nodes.set(node.key, node);
      siblings.push(node);
      if (parent) parents.set(node.key, parent);
      if (!node.children) leaves.push(node.key);
      else if (!parent && !previous.has(node.key)) expanded.add(node.key);
    }
    if (node.children && source.children)
      for (const child of source.children)
        visit(child, node.key, node.children);
  }
  for (const root of next) visit(root, null, roots);
  if (!nodes.has(selectedKey)) selectedKey = null;
  if (!nodes.has(activeKey)) {
    activeKey = null;
    activeHit = null;
    resetReader();
  }
  for (const key of groups.keys()) if (!nodes.has(key)) groups.delete(key);
  rebuildOrder();
  renderTree();
  scheduleHits();
  updateButtons();
}
function renderTree() {
  const tree = byId("tree");
  const focusedKey = tree.contains(document.activeElement)
    ? document.activeElement.dataset.key
    : null;
  treeButtons.clear();
  const visible = new Set();
  if (matchedSources)
    for (const [key, g] of groups)
      if (g.hits.length || g.error) {
        for (let k = key; k && !visible.has(k); k = parents.get(k))
          visible.add(k);
      }
  const frag = document.createDocumentFragment();
  function visit(n, depth) {
    if (matchedSources && !visible.has(n.key)) return;
    const folder = Array.isArray(n.children),
      b = el("button");
    treeButtons.set(n.key, b);
    b.dataset.key = n.key;
    b.tabIndex = -1;
    b.setAttribute("role", "treeitem");
    b.setAttribute("aria-level", depth + 1);
    b.setAttribute("aria-selected", n.key === selectedKey);
    if (folder) b.setAttribute("aria-expanded", expanded.has(n.key));
    b.title = n.label;
    const archive = ["zip", "tar", "tgz", "gz"].includes(n.kind);
    b.dataset.kind = archive ? "archive" : folder ? "folder" : "file";
    b.style.paddingLeft = 5 + Math.min(depth, 10) * 11 + "px";
    const disclosure = el(
      "span",
      "disclosure win-icon",
      folder ? (expanded.has(n.key) ? "\uE70D" : "\uE76C") : "",
    );
    const icon = el(
      "span",
      "treekind win-icon",
      archive ? "\uF012" : folder ? "\uE8B7" : "\uE8A5",
    );
    disclosure.setAttribute("aria-hidden", "true");
    icon.setAttribute("aria-hidden", "true");
    b.append(disclosure, icon, el("span", "treelabel", n.label));
    const g = groups.get(n.key);
    if (g?.hits.length) b.append(el("span", "count", fmt(g.hits.length)));
    if (g?.error) {
      b.title += "\n" + g.error;
      b.append(el("span", "count", "!"));
    }
    b.onclick = () => {
      selectedKey = n.key;
      if (folder) {
        if (expanded.has(n.key)) expanded.delete(n.key);
        else {
          expanded.add(n.key);
          requestAnimationFrame(() => {
            const child = n.children.find((entry) =>
              treeButtons.has(entry.key),
            );
            if (child && expanded.has(n.key))
              revealTreeItem(treeButtons.get(child.key));
          });
        }
      } else {
        userNavigated = true;
        openSource(n.key);
      }
      renderTree();
      scheduleHits();
      updateButtons();
    };
    b.oncontextmenu = (e) => {
      e.preventDefault();
      selectedKey = n.key;
      renderTree();
      updateButtons();
      sourceMenu(e.clientX, e.clientY, n);
    };
    frag.append(b);
    if (folder && expanded.has(n.key))
      for (const c of n.children) visit(c, depth + 1);
  }
  for (const n of roots) visit(n, 0);
  tree.replaceChildren(frag);
  byId("sourceCount").textContent = matchedSources
    ? `${fmt(collectedFiles)} / ${fmt(leaves.length)}`
    : fmt(leaves.length);
  const sourceView = byId("sourceView");
  sourceView.hidden = !hasSearch;
  sourceView.textContent = matchedSources ? "显示全部" : "仅看命中";
  sourceView.title = matchedSources ? "显示全部来源" : "只显示有命中的来源";
  sourceView.setAttribute("aria-pressed", String(matchedSources));
  let visibleFocus = focusedKey;
  while (visibleFocus && !treeButtons.has(visibleFocus))
    visibleFocus = parents.get(visibleFocus);
  const tabStop =
    treeButtons.get(visibleFocus) ||
    treeButtons.get(selectedKey) ||
    treeButtons.values().next().value;
  if (tabStop) tabStop.tabIndex = 0;
  if (focusedKey)
    (tabStop || (hasSearch ? byId("sourceView") : byId("query"))).focus({
      preventScroll: true,
    });
  refreshRemove();
}
function refreshRemove() {
  byId("remove").disabled = running || !treeButtons.has(selectedKey);
}
function revealTreeItem(row) {
  const tree = byId("tree"),
    bounds = tree.getBoundingClientRect(),
    item = row.getBoundingClientRect();
  if (item.bottom > bounds.bottom)
    tree.scrollTop += item.bottom - bounds.bottom;
  else if (item.top < bounds.top) tree.scrollTop += item.top - bounds.top;
}
function navigateTree(event) {
  const row = event.target.closest('[role="treeitem"]');
  if (
    !row ||
    event.isComposing ||
    event.ctrlKey ||
    event.metaKey ||
    event.altKey
  )
    return;
  const key = row.dataset.key,
    node = nodes.get(key);
  if (!node) return;
  const rows = Array.from(treeButtons.values()),
    index = rows.indexOf(row);
  let target;
  switch (event.key) {
    case "ArrowDown":
      target = rows[index + 1];
      break;
    case "ArrowUp":
      target = rows[index - 1];
      break;
    case "Home":
      target = rows[0];
      break;
    case "End":
      target = rows.at(-1);
      break;
    case "ArrowRight":
      if (node.children && !expanded.has(key)) row.click();
      else if (parents.get(rows[index + 1]?.dataset.key) === key)
        target = rows[index + 1];
      break;
    case "ArrowLeft":
      if (node.children && expanded.has(key)) row.click();
      else target = treeButtons.get(parents.get(key));
      break;
    case "F10":
      if (!event.shiftKey) return;
    // Shift+F10 and the keyboard menu key open at the focused row.
    case "ContextMenu": {
      const bounds = row.getBoundingClientRect();
      row.dispatchEvent(
        new MouseEvent("contextmenu", {
          bubbles: true,
          cancelable: true,
          clientX: bounds.left + 12,
          clientY: bounds.bottom,
        }),
      );
      break;
    }
    default:
      return;
  }
  event.preventDefault();
  if (target) {
    target.focus({ preventScroll: true });
    revealTreeItem(target);
  }
}
function scheduleTree() {
  if (treeFrame) return;
  treeFrame = true;
  requestAnimationFrame(() => {
    treeFrame = false;
    renderTree();
  });
}
let sourceOperation = Promise.resolve();
let pendingSources = 0;
function changeRoots(command, args) {
  if (running) {
    statusText("请先停止检索，再调整日志来源");
    return;
  }
  ++pendingSources;
  updateButtons();
  sourceOperation = sourceOperation
    .then(async () => {
      const next = await invoke(command, args);
      // The picker returns null on cancellation. Each successful mutation invalidates
      // the backend search, including re-importing an unchanged-looking file tree.
      if (next === null) return;
      closeFileFind(false);
      if (hasSearch) {
        ++requestId;
        resetResults();
        statusText("日志来源已更新");
      }
      setRoots(next);
      if (!activeKey && leaves.length) {
        activeKey = selectedKey = leaves[0];
        renderTree();
        await loadPage(1);
      } else if (activeKey) await loadPage(pageStart);
    })
    .catch(failure)
    .finally(() => {
      --pendingSources;
      updateButtons();
    });
  return sourceOperation;
}
function sourceMenu(x, y, node) {
  closePopups();
  const p = byId("sourceMenu");
  p.dataset.sourceKey = node.key;
  p.replaceChildren();
  const actions = [
    [
      "文件信息",
      async () => {
        const info = await invoke("source_info", { key: node.key });
        statusText(
          [
            info.path,
            info.encoding,
            Number.isFinite(info.size) ? fmt(info.size) + " 字节" : "",
          ]
            .filter(Boolean)
            .join(" · "),
        );
      },
    ],
    [
      "复制路径",
      async () => {
        const info = await invoke("source_info", { key: node.key });
        await navigator.clipboard.writeText(info.path);
        statusText("已复制路径");
      },
    ],
    ["打开所在目录", () => invoke("reveal_source", { key: node.key })],
    ["移除来源", () => changeRoots("remove_source", { key: node.key })],
  ];
  for (const [label, fn] of actions) {
    const b = el("button", null, label);
    b.setAttribute("role", "menuitem");
    b.onclick = () => {
      closePopups(true);
      Promise.resolve(fn()).catch(failure);
    };
    p.append(b);
  }
  p.hidden = false;
  p.style.left = Math.max(0, Math.min(x, innerWidth - p.offsetWidth)) + "px";
  p.style.top = Math.max(0, Math.min(y, innerHeight - p.offsetHeight)) + "px";
  p.firstElementChild?.focus({ preventScroll: true });
}
function group(key) {
  if (!groups.has(key)) groups.set(key, { hits: [], lines: [], error: null });
  return groups.get(key);
}
function rebuildOrder() {
  geometryDirty = true;
  total = 0;
  collectedTotal = 0;
  collectedFiles = 0;
  order = [];
  for (const key of leaves) {
    const collected = groups.get(key)?.hits.length || 0;
    collectedTotal += collected;
    if (collected) collectedFiles++;
    const hits = visibleGroup(key)?.hits;
    if (!hits?.length) continue;
    order.push({ key, hits, start: total, end: total + hits.length });
    total += hits.length;
  }
}
function firstAt(arr, predicate) {
  let lo = 0,
    hi = arr.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (predicate(arr[mid])) hi = mid;
    else lo = mid + 1;
  }
  return lo;
}
function entryAt(index) {
  const section = order[firstAt(order, (g) => g.end > index)];
  if (!section || index < 0) return null;
  return {
    key: section.key,
    hit: section.hits[index - section.start],
  };
}
function hitIndex(key = activeKey, hit = activeHit) {
  if (!hit) return -1;
  const g = order.find((g) => g.key === key);
  if (!g) return -1;
  const hs = g.hits;
  let i = firstAt(hs, (h) => h.lineNo >= hit.lineNo);
  while (i < hs.length && hs[i].lineNo === hit.lineNo) {
    if (hs[i] === hit) return i + g.start;
    i++;
  }
  return -1;
}
function draftQuery() {
  return {
    patterns: tokenise(byId("query").value),
    regex: byId("regex").checked,
    caseSensitive: byId("case").checked,
    matchMode: byId("mode").value,
    excludePatterns: tokenise(byId("exclude").value),
    levels: selectedLevels(),
    startTime: byId("from").value.trim(),
    endTime: byId("to").value.trim(),
    encoding: byId("encoding").value,
  };
}
function queryLabel(query) {
  const terms = [...query.patterns];
  if (query.excludePatterns.length)
    terms.push("排除 " + query.excludePatterns.join("、"));
  if (query.levels.length) terms.push(query.levels.join("/"));
  if (query.startTime || query.endTime)
    terms.push(
      (query.startTime || "开始") + " 至 " + (query.endTime || "现在"),
    );
  if (query.regex) terms.push("正则");
  if (query.caseSensitive) terms.push("区分大小写");
  if (query.matchMode === "all") terms.push("全部匹配");
  if (query.encoding !== "auto") terms.push(query.encoding);
  return terms.join(" · ");
}
function refreshFilterState() {
  const note = byId("resultDraft");
  const draft = draftQuery();
  const changed =
    appliedQuery !== null &&
    JSON.stringify(draft) !== JSON.stringify(appliedQuery);
  const filtersChanged =
    appliedQuery !== null &&
    JSON.stringify({ ...draft, patterns: [] }) !==
      JSON.stringify({ ...appliedQuery, patterns: [] });
  byId("filterState").textContent = !appliedQuery
    ? ""
    : filtersChanged
      ? "待应用"
      : "已应用";
  const label = appliedQuery ? queryLabel(appliedQuery) : "";
  note.hidden = !changed;
  note.title = note.textContent = changed
    ? "待搜索 · 当前结果来自「" + label + "」"
    : "";
  byId("position").title = appliedQuery
    ? "「" + label + "」的当前命中 / 总命中"
    : "当前命中 / 总命中";
  byId("export").title = appliedQuery
    ? "导出「" + label + "」的全部已收集命中"
    : "导出命中";
}
function updateButtons() {
  byId("contextTitle").textContent = filterOnly
    ? "原文上下文（含未匹配行）"
    : "原文上下文";
  document.body.classList.toggle("has-sources", roots.length > 0);
  document.body.classList.toggle("has-active-hit", !!activeHit);
  byId("hits").classList.toggle("has-results", total > 0);
  byId("emptyResults").textContent = running
    ? "正在检索…"
    : hasSearch
      ? subset !== null ? "当前二筛条件没有命中" : "没有匹配的日志"
      : "等待检索";
  byId("files").disabled = byId("folder").disabled = running;
  byId("search").disabled = running || pendingSources > 0;
  byId("apply").disabled = running || pendingSources > 0;
  byId("stop").hidden = !running;
  refreshRemove();
  byId("prevHit").disabled = byId("nextHit").disabled = !total;
  byId("export").disabled = !collectedTotal || running || pendingSources > 0;
  byId("prevPage").disabled =
    !activeKey ||
    (filterOnly
      ? !(visibleGroup(activeKey)?.lines[0] < pageStart)
      : visibleLine(byId("reader")) <= 1);
  byId("nextPage").disabled =
    !activeKey ||
    (filterOnly
      ? !(
          visibleGroup(activeKey)?.lines.at(-1) >
          (page.at(-1)?.lineNo || pageStart)
        )
      : eof &&
        visibleLine(byId("reader")) + pageSize > (page.at(-1)?.lineNo || 0));
  byId("filterView").hidden = !!fileFind || !hasSearch || !activeKey;
  byId("filterView").setAttribute("aria-pressed", String(filterOnly));
  byId("filterView").textContent = filterOnly ? "查看原文" : "仅看命中行";
  const count = fmt(total);
  const position = byId("position");
  let progress = "";
  if (hitIndex() >= 0) progress = `${fmt(hitIndex() + 1)} / ${count}`;
  else if (total) progress = `共 ${count} 处`;
  else if (hasSearch && !running) progress = "0 处";
  position.textContent = progress;
  position.style.minInlineSize = `${count.length * 2 + 3}ch`;
  byId("hitCount").textContent = count;
  refreshSearchViews();
}
function scheduleHits() {
  if (hitFrame) return;
  hitFrame = true;
  requestAnimationFrame(() => {
    hitFrame = false;
    renderHits();
  });
}
function renderHits() {
  renderGroupedResults();
  updateButtons();
}
// Only move complete fields. Cross-field matches must stay contiguous, and
// native match positions are Unicode code-point columns, not JS string offsets.
function appendHitPreview(meta, message, hit) {
  const line = hit.line;
  const stamp = hit.previewStart === 0 && timestamp.exec(line);
  const afterStamp = stamp ? stamp[0].length : 0;
  const level =
    hit.previewStart === 0 &&
    /^\s*\[?(TRACE|DEBUG|INFO|WARNING|WARN|ERROR|FATAL)\b\]?[:\s-]*/i.exec(
      line.slice(afterStamp),
    );
  const column = (index) => Array.from(line.slice(0, index)).length;
  let trim = stamp && hit.start >= column(afterStamp) ? afterStamp : 0;
  if (level && trim === afterStamp) {
    const end = afterStamp + level[0].length;
    const levelStart = column(afterStamp + level[0].indexOf(level[1]));
    const inLevel =
      hit.start >= levelStart && hit.end <= levelStart + level[1].length;
    if (inLevel || hit.start >= column(end)) {
      const badge = el("span", "hitlevel severity-" + level[1].toUpperCase());
      markText(badge, level[1], levelStart, inLevel ? [hit] : [], null);
      meta.append(badge);
      trim = end;
      const tag = /^\[[^\]\s]{1,32}\]\s+/.exec(line.slice(end));
      if (tag && (inLevel || hit.start >= column(end + tag[0].length)))
        trim += tag[0].length;
    }
  }
  if (!line.slice(trim).trim()) trim = 0;
  markText(
    message,
    line.slice(trim),
    hit.previewStart + column(trim),
    [hit],
    null,
  );
  return (
    stamp && trim >= afterStamp && stamp[0].match(/\d{2}:\d{2}:\d{2}/)?.[0]
  );
}
const timestamp =
  /^\s*(?:\[?\d{4}[-/]\d{2}[-/]\d{2}(?:[ T]\d{2}:\d{2}:\d{2}(?:[.,]\d{1,9})?(?:Z|[+-]\d{2}:?\d{2})?)?\]?|\d{2}:\d{2}:\d{2}[.,]\d{3})\s*/;
const severityToken = /\b(TRACE|DEBUG|INFO|WARN(?:ING)?|ERROR|FATAL)\b/i;
function markText(parent, text, offset, hits, focus) {
  const tokens = severityToken.exec(text.slice(0, 256));
  const stamp = offset === 0 && timestamp.exec(text);
  if (!hits.length && !tokens && !stamp) {
    parent.append(text);
    return;
  }
  const chars = Array.from(text),
    end = offset + chars.length;
  const ranges = stamp
    ? [
        {
          start: offset,
          end: offset + stamp[0].length,
          kind: "time",
          weight: 1,
        },
      ]
    : [];
  if (tokens) {
    const start = offset + Array.from(text.slice(0, tokens.index)).length;
    const levelEnd = start + tokens[0].length;
    ranges.push({
      start,
      end: levelEnd,
      kind: tokens[0].toUpperCase(),
      weight: 1,
      level: true,
    });
    if (parent.classList.contains("logcontent")) {
      const after = tokens.index + tokens[0].length;
      const component = /^([ \t]+)(\[[\p{L}\p{N}_.:/-]{1,48}\])/u.exec(
        text.slice(after, after + 128),
      );
      if (component) {
        const start = levelEnd + component[1].length;
        ranges.push({
          start,
          end: start + Array.from(component[2]).length,
          kind: "component",
          weight: 1,
        });
      }
    }
  }
  for (const hit of hits)
    if (hit.end > offset && hit.start < end)
      ranges.push({
        start: Math.max(offset, hit.start),
        end: Math.min(end, hit.end),
        kind: hit === focus ? "current" : "hit",
        weight: hit === focus ? 3 : 2,
      });
  const events = ranges
    .flatMap((r, i) => [
      { at: r.start, open: true, i },
      { at: r.end, open: false, i },
    ])
    .sort((a, b) => a.at - b.at || Number(a.open) - Number(b.open));
  const active = new Set();
  let at = offset;
  let lastKind = null,
    lastSeverity = null,
    lastNode = null;
  function append(stop) {
    if (stop <= at) return;
    const value = chars.slice(at - offset, stop - offset).join("");
    let top,
      severity = null;
    for (const i of active) {
      const range = ranges[i];
      if (!top || range.weight > top.weight) top = range;
      if (range.level) severity = range.kind;
    }
    const kind = top?.kind || "plain";
    if (kind === lastKind && severity === lastSeverity) {
      lastNode.appendData(value);
    } else {
      lastNode = document.createTextNode(value);
      if (!top) parent.append(lastNode);
      else {
        const span =
          top.weight === 1
            ? el("span", "severity severity-" + kind)
            : el("mark", kind === "current" ? "current" : "");
        if (top.weight > 1 && severity) span.dataset.level = severity;
        span.append(lastNode);
        parent.append(span);
      }
      lastKind = kind;
      lastSeverity = severity;
    }
    at = stop;
  }
  for (const e of events) {
    append(e.at);
    if (e.open) active.add(e.i);
    else active.delete(e.i);
  }
  append(end);
}
function hitsFor(line) {
  const hs = fileFind ? fileFind.hits : visibleGroup(activeKey)?.hits;
  if (!hs) return [];
  let i = firstAt(hs, (h) => h.lineNo >= line),
    end = i;
  while (end < hs.length && hs[end].lineNo === line) end++;
  return hs.slice(i, end);
}
function logRow(r, focus) {
  const current = focus?.lineNo === r.lineNo,
    row = el("div", "logrow" + (current ? " current" : "")),
    num = el("span", "lineno", r.lineNo);
  row.dataset.line = r.lineNo;
  const text = el("span", "logcontent");
  if (r.offset) text.append(el("span", "trim", "…"));
  const hits = hitsFor(r.lineNo);
  if (current) markTraceLinks(text, r, hits, focus);
  else markText(text, r.text, r.offset, hits, focus);
  if (r.offset + Array.from(r.text).length < r.totalChars)
    text.append(el("span", "trim", "…"));
  row.append(num, text);
  if (filterOnly && !fileFind) {
    if (hits.length) {
      const opened = expandedLine === r.lineNo;
      const toggle = el("button", "context-inline-toggle", opened ? "收起上下文" : "上下文");
      toggle.type = "button";
      toggle.setAttribute("aria-expanded", String(opened));
      toggle.title = "查看前后各 " + bounded("radius", 0, 50, 5) + " 行";
      toggle.onclick = () => {
        if (opened) { showContext(null); paintReader(); }
        else showContext(hits[0]);
      };
      row.append(toggle);
    } else row.classList.add("inline-context-row");
  }
  return row;
}
function drawRows(box, rows, focus, center) {
  const frag = document.createDocumentFragment(),
    digits = String(rows.at(-1)?.lineNo || 1).length;
  let anchor;
  for (const r of rows) {
    const row = logRow(r, focus);
    frag.append(row);
    if (focus?.lineNo === r.lineNo) anchor = row;
  }
  box.style.setProperty("--gutter-digits", digits);
  box.replaceChildren(frag);
  if (center) centerReader(box, anchor);
}
function centerReader(box, anchor) {
  if (anchor) {
    const m = anchor.querySelector("mark.current") || anchor;
    const rect = m.getBoundingClientRect(),
      outer = box.getBoundingClientRect();
    box.scrollTop +=
      rect.top -
      outer.top -
      (box.clientHeight - Math.min(rect.height, box.clientHeight)) / 2;
    if (!byId("wrap").checked)
      box.scrollLeft +=
        rect.left - outer.left - Math.max(0, box.clientWidth / 3);
  } else {
    box.scrollTop = 0;
    box.scrollLeft = 0;
  }
}
function windowArgs(start, count, focus, lane = "viewer") {
  const args = {
    key: activeKey,
    lane,
    startLine: start,
    count,
    encoding: hasSearch ? queryEncoding : byId("encoding").value,
  };
  if (focus) {
    args.focusLine = focus.lineNo;
    args.focusColumn = focus.start;
  }
  return args;
}
function rememberReader(nextKey) {
  if (!readerReady || activeKey === nextKey || activeKey !== pageKey) return;
  const box = byId("reader");
  const top = box.getBoundingClientRect().top;
  const row =
    box.children[
      firstAt(box.children, (node) => node.getBoundingClientRect().bottom > top)
    ];
  if (!row?.dataset.line) return;
  readingPositions.set(activeKey, {
    hit: activeHit,
    filterOnly,
    start: pageStart,
    count: page.length,
    line: Number(row.dataset.line),
    offset: row.getBoundingClientRect().top - top,
    left: box.scrollLeft,
  });
}
function openSource(key) {
  if (fileFind) closeFileFind(true, false);
  if (key === activeKey && (readerReady || loadingPage)) return;
  const saved = readingPositions.get(key);
  const section = order.find((entry) => entry.key === key);
  const index = saved ? hitIndex(key, saved.hit) : section?.start;
  if (index >= 0) {
    choose(index, true, saved);
    return;
  }
  rememberReader(key);
  activeKey = key;
  activeHit = null;
  filterOnly = false;
  showContext(null);
  loadPage(saved?.start ?? 1, null, saved);
}
function coversHit(rows, hit) {
  const row = rows[hit.lineNo - (rows[0]?.lineNo ?? 0)];
  if (!row || row.lineNo !== hit.lineNo || hit.start < row.offset) return false;
  // UTF-16 length is an inexpensive upper bound; cropped rows need exact columns.
  if (hit.end > row.offset + row.text.length) return false;
  return (
    hit.end <=
    row.offset +
      (row.offset === 0 && row.text.length === row.totalChars
        ? row.totalChars
        : Array.from(row.text).length)
  );
}
function focusCachedPage(focus) {
  const box = byId("reader");
  const previous = box.querySelector(".logrow.current");
  const changes = new Set(dirtyLines);
  if (previous) changes.add(Number(previous.dataset.line));
  changes.add(focus.lineNo);
  for (const lineNo of changes) {
    const row = page[lineNo - page[0].lineNo];
    if (!row) continue;
    const existing = box.querySelector('[data-line="' + lineNo + '"]');
    if (existing) existing.replaceWith(logRow(row, focus));
    else if (filterOnly && hitsFor(lineNo).length) {
      paintReader(true);
      return;
    }
  }
  centerReader(box, box.querySelector(".logrow.current"));
}
async function loadPage(
  start,
  focus = null,
  saved = null,
  navigateHit = false,
) {
  if (!activeKey) return;
  extending = false;
  const version = ++readVersion,
    key = activeKey;
  if (
    navigateHit &&
    !saved &&
    readerReady &&
    pageKey === key &&
    coversHit(page, focus)
  ) {
    loadingPage = false;
    focusCachedPage(focus);
    return;
  }
  loadingPage = true;
  readerReady = false;
  if (pageKey !== key || focus) {
    page = [];
    pageKey = key;
    byId("reader").replaceChildren(el("div", "subtle", "正在读取…"));
  }
  byId("fileName").textContent = nodes.get(key)?.label || "";
  byId("fileName").title = sourceBreadcrumb(key);
  try {
    const result = await invoke(
      "read_window",
      windowArgs(Math.max(1, start), saved?.count || pageSize, focus),
    );
    if (version !== readVersion || key !== activeKey) return;
    page = result.rows;
    pageStart = Math.max(1, start);
    eof = result.eof;
    paintReader(!saved?.line);
    if (saved?.line) {
      const box = byId("reader");
      const row = box.querySelector('[data-line="' + saved.line + '"]');
      if (row)
        box.scrollTop +=
          row.getBoundingClientRect().top -
          box.getBoundingClientRect().top -
          saved.offset;
      box.scrollLeft = saved.left;
    }
    readerReady = true;
    updateButtons();
  } catch (error) {
    if (version === readVersion) {
      page = [];
      eof = true;
      byId("reader").replaceChildren(el("div", "subtle", String(error)));
      updateButtons();
      failure(error);
    }
  } finally {
    if (version === readVersion) loadingPage = false;
  }
}
function paintReader(center = false) {
  let rows = page;
  if (filterOnly) {
    rows = page.filter((r) => hitsFor(r.lineNo).length);
    if (expandedLine !== null && rows.some((r) => r.lineNo === expandedLine)) {
      const byLine = new Map(contextRows.map((r) => [r.lineNo, r]));
      for (const r of rows) byLine.set(r.lineNo, r);
      rows = Array.from(byLine.values()).sort((a, b) => a.lineNo - b.lineNo);
    }
  }
  drawRows(byId("reader"), rows, readerFocus(), center);
  if (!rows.length)
    byId("reader").append(
      el("div", "subtle", filterOnly ? "当前范围内没有命中行" : "文件为空"),
    );
}
async function showContext(focus) {
  const version = ++contextVersion;
  contextRows = [];
  if (!focus || !filterOnly || fileFind || !activeKey) {
    expandedLine = null;
    return;
  }
  expandedLine = focus.lineNo;
  const radius = bounded("radius", 0, 50, 5);
  const start = Math.max(1, focus.lineNo - radius);
  const last = focus.lineNo + radius;
  try {
    if (pageKey === activeKey && page.length && page[0].lineNo <= start &&
        (eof || page.at(-1).lineNo >= last) && coversHit(page, focus)) {
      contextRows = page.slice(start - page[0].lineNo, last - page[0].lineNo + 1);
    } else {
      const result = await invoke("read_window", windowArgs(start, last - start + 1, focus, "context"));
      if (version !== contextVersion) return;
      contextRows = result.rows;
    }
    paintReader();
  } catch (error) {
    if (version === contextVersion) {
      expandedLine = null;
      failure(error);
      paintReader();
    }
  }
}
function choose(index, manual = true, saved = null) {
  const entry = entryAt(index);
  if (!entry) return;
  if (fileFind) closeFileFind(true, false);
  if (manual) userNavigated = true;
  rememberReader(entry.key);
  activeKey = selectedKey = entry.key;
  for (let k = parents.get(entry.key); k; k = parents.get(k)) expanded.add(k);
  activeHit = entry.hit;
  if (saved) filterOnly = saved.filterOnly;
  const start =
    saved?.start ?? Math.max(1, activeHit.lineNo - Math.floor(pageSize / 2));
  if (!saved)
    readingPositions.set(entry.key, { hit: activeHit, start, filterOnly });
  const hadContext = expandedLine !== null;
  showContext(null);
  if (hadContext && readerReady && pageKey === entry.key) paintReader();
  loadPage(start, activeHit, saved, true);
  dirtyLines.clear();
  revealResult(index);
  scheduleTree();
  scheduleHits();
  updateButtons();
}
function navigate(delta) {
  if (!total) return;
  const current = hitIndex();
  choose(
    current < 0
      ? delta < 0
        ? total - 1
        : 0
      : (current + delta + total) % total,
  );
}
function visibleLine(box) {
  const r = box.getBoundingClientRect(),
    row = document.elementFromPoint(r.left + 12, r.top + 2)?.closest(".logrow");
  return row && box.contains(row) ? Number(row.dataset.line) : pageStart;
}
function pageStep(direction) {
  if (!activeKey) return;
  userNavigated = true;
  if (filterOnly) {
    const lines = visibleGroup(activeKey)?.lines || [],
      first = page[0]?.lineNo || pageStart,
      last = page.at(-1)?.lineNo || pageStart;
    const index =
      direction > 0
        ? firstAt(lines, (n) => n > last)
        : firstAt(lines, (n) => n >= first) - 1;
    if (index < 0 || index >= lines.length) return;
    const target = lines[index];
    loadPage(direction > 0 ? target : Math.max(1, target - pageSize + 1));
  } else {
    const top = visibleLine(byId("reader"));
    loadPage(Math.max(1, top + direction * pageSize));
  }
}
// Extend within one reader viewport of the edge. Preserve the first visible DOM row when older rows are evicted or prepended.
async function extendReader(delta) {
  const box = byId("reader"),
    direction = Math.sign(delta);
  if (
    !direction ||
    !activeKey ||
    !page.length ||
    extending ||
    loadingPage ||
    readerPointerDown ||
    !getSelection().isCollapsed
  )
    return;
  const distance =
    direction > 0
      ? box.scrollHeight - box.clientHeight - box.scrollTop
      : box.scrollTop;
  if (distance > box.clientHeight) return;
  if (!filterOnly && (direction > 0 ? eof : pageStart <= 1)) return;
  if (filterOnly) {
    if (distance > 2) return;
    const hits = visibleGroup(activeKey)?.hits || [],
      line = direction > 0 ? page.at(-1).lineNo : page[0].lineNo;
    const index =
        direction > 0
          ? firstAt(hits, (h) => h.lineNo > line)
          : firstAt(hits, (h) => h.lineNo >= line) - 1,
      section = order.find((g) => g.key === activeKey);
    if (section && hits[index]) choose(section.start + index);
    return;
  }
  const version = readVersion,
    first = page[0].lineNo,
    last = page.at(-1).lineNo,
    start = direction > 0 ? last + 1 : Math.max(1, first - pageSize),
    count = direction > 0 ? pageSize : first - start;
  if (!count) return;
  extending = true;
  userNavigated = true;
  try {
    const result = await invoke("read_window", windowArgs(start, count, null));
    if (
      version !== readVersion ||
      filterOnly ||
      readerPointerDown ||
      !getSelection().isCollapsed
    )
      return;
    if (direction > 0) eof = result.eof || !result.rows.length;
    if (!result.rows.length) {
      updateButtons();
      return;
    }
    const top = box.getBoundingClientRect().top,
      anchor = Array.from(box.children).find(
        (row) => row.getBoundingClientRect().bottom > top,
      ),
      anchorY = anchor?.getBoundingClientRect().top;
    const frag = document.createDocumentFragment(),
      digits = String(Math.max(last, result.rows.at(-1).lineNo)).length;
    for (const row of result.rows) frag.append(logRow(row, readerFocus()));
    if (direction > 0) {
      page.push(...result.rows);
      box.append(frag);
    } else {
      page.unshift(...result.rows);
      box.prepend(frag);
    }
    while (page.length > 3 * pageSize) {
      const victim =
        direction > 0 ? box.firstElementChild : box.lastElementChild;
      if (victim === anchor) break;
      if (direction > 0) page.shift();
      else {
        page.pop();
        eof = false;
      }
      victim.remove();
    }
    pageStart = page[0].lineNo;
    box.style.setProperty("--gutter-digits", digits);
    if (anchor?.isConnected)
      box.scrollTop += anchor.getBoundingClientRect().top - anchorY;
    if (distance <= 1)
      box.scrollTop += Math.sign(delta) * Math.min(48, Math.abs(delta));
    updateButtons();
  } catch (error) {
    if (version === readVersion) failure(error);
  } finally {
    if (version === readVersion) extending = false;
  }
}
function resetResults() {
  resetSearchViews();
  readingPositions = new Map();
  readerReady = false;
  ++readVersion;
  loadingPage = false;
  extending = false;
  dirtyLines.clear();
  contextRows = [];
  groups.clear();
  appliedQuery = null;
  refreshFilterState();
  order = [];
  total = collectedTotal = collectedFiles = 0;
  activeHit = null;
  filterOnly = appliedFilters = false;
  hasSearch = matchedSources = false;
  userNavigated = false;
  filesErrored = truncatedFiles = 0;
  ++contextVersion;
  byId("context").replaceChildren();
  byId("hits").scrollTop = 0;
  scheduleHits();
  scheduleTree();
  updateButtons();
}
function clearSearch() {
  if (running) {
    stopSearch();
    return;
  }
  ++requestId;
  resetResults();
  byId("query").value = "";
  refreshFavorite();
  if (activeKey) loadPage(1);
  statusText("已清空检索结果");
}
async function stopSearch() {
  if (!running) return;
  try {
    await invoke("stop_search", { requestId });
    if (running) statusText("正在停止检索…");
  } catch (error) {
    failure(error);
  }
}
async function startSearch() {
  if (running || pendingSources) return;
  const query = draftQuery();
  const filters = Boolean(
    query.excludePatterns.length ||
      query.levels.length ||
      query.startTime ||
      query.endTime,
  );
  if (!query.patterns.length && !filters) {
    clearSearch();
    return;
  }
  if (!leaves.length) {
    statusText("请先添加日志文件或文件夹", "notice");
    return;
  }
  if (fileFind) closeFileFind(true, false);
  const previousViews = snapshotResultView();
  const id = ++requestId;
  const submittedText = byId("query").value.trim();
  rememberReader(null);
  const previousHitScroll = byId("hits").scrollTop;
  const oldPositions = readingPositions;
  const oldGroups = groups,
    oldState = {
      appliedQuery,
      resultId,
      activeHit,
      activeKey,
      selectedKey,
      userNavigated,
      filterOnly,
      appliedFilters,
      hasSearch,
      matchedSources,
      queryEncoding,
      filesErrored,
      truncatedFiles,
    };
  groups = new Map();
  resetResults();
  switchTab("results");
  running = true;
  hasSearch = true;
  matchedSources = preferMatchedSources;
  appliedFilters = filterOnly = filters;
  queryEncoding = query.encoding;
  appliedQuery = query;
  refreshFilterState();
  updateButtons();
  statusText(`正在检索 ${fmt(leaves.length)} 个文件…`);
  try {
    await invoke("start_search", { requestId: id, query });
    if (id !== requestId) return;
    resultId = id;
    refreshFilterState();
    const v = submittedText;
    if (v) {
      historyItems = [v, ...historyItems.filter((w) => w !== v)].slice(0, 20);
    }
    save();
  } catch (error) {
    if (id === requestId) {
      running = false;
      groups = oldGroups;
      readingPositions = oldPositions;
      ({
        appliedQuery,
        resultId,
        activeHit,
        activeKey,
        selectedKey,
        userNavigated,
        filterOnly,
        appliedFilters,
        hasSearch,
        matchedSources,
        queryEncoding,
        filesErrored,
        truncatedFiles,
      } = oldState);
      restoreResultView(previousViews);
      refreshFilterState();
      rebuildOrder();
      renderHits();
      byId("hits").scrollTop = previousHitScroll;
      scheduleTree();
      scheduleHits();
      if (activeKey) {
        const saved = readingPositions.get(activeKey);
        loadPage(
          saved?.start ??
            (activeHit ? Math.max(1, activeHit.lineNo - 50) : pageStart),
          activeHit,
          saved,
        );
      }
      updateButtons();
      failure(error);
      if (previousViews.filterBusy) queueResultFilter();
    }
  }
}
// Streaming batches only replace rows whose highlighting changed. An active text selection is left intact until the user releases it.
function scheduleReadPaint() {
  if (pendingReadPaint || !dirtyLines.size) return;
  pendingReadPaint = true;
  requestAnimationFrame(() => {
    pendingReadPaint = false;
    const selection = getSelection();
    if (readerPointerDown || (selection && !selection.isCollapsed) || fileFind) return;
    for (const [box, rows] of [
      [byId("reader"), page],
      [byId("context"), contextRows],
    ]) {
      for (const r of rows) {
        if (!dirtyLines.has(r.lineNo)) continue;
        const existing = box.querySelector(`.logrow[data-line="${r.lineNo}"]`);
        if (existing) existing.replaceWith(logRow(r, activeHit));
        else if (
          box === byId("reader") &&
          filterOnly &&
          hitsFor(r.lineNo).length
        ) {
          box.querySelector(".subtle")?.remove();
          const next = Array.from(box.children).find(
            (n) => Number(n.dataset.line) > r.lineNo,
          );
          box.insertBefore(logRow(r, activeHit), next || null);
        }
      }
    }
    dirtyLines.clear();
  });
}
function searchUpdate(e) {
  if (!e || e.requestId !== requestId || !hasSearch) return;
  resultId = e.requestId;
  if (e.kind === "hits" && nodes.has(e.key)) {
    const g = group(e.key),
      wasEmpty = g.hits.length === 0;
    const box = byId("hits");
    const oldTop = renderedHitTop();
    const selectedWasVisible = oldTop !== null && oldTop >= box.scrollTop &&
      oldTop + lineHeight <= box.scrollTop + box.clientHeight;
    for (const h of e.hits) {
      g.hits.push(h);
      if (g.lines.at(-1) !== h.lineNo) g.lines.push(h.lineNo);
    }
    rebuildOrder();
    if (selectedWasVisible) {
      const newTop = resultRowTop(hitIndex());
      if (newTop !== null && newTop !== oldTop) box.scrollTop += newTop - oldTop;
    }
    if (e.key === activeKey) {
      for (const h of e.hits) {
        if (
          (h.lineNo >= pageStart &&
            h.lineNo <= (page.at(-1)?.lineNo || pageStart)) ||
          (contextRows.length &&
            h.lineNo >= contextRows[0].lineNo &&
            h.lineNo <= contextRows.at(-1).lineNo)
        )
          dirtyLines.add(h.lineNo);
      }
      scheduleReadPaint();
    }
    if (!activeHit && !userNavigated && total) choose(0, false);
    scheduleHits();
    const source = treeButtons.get(e.key),
      badge = source?.querySelector(".count");
    if (badge) badge.textContent = fmt(g.hits.length);
    else if (source) source.append(el("span", "count", fmt(g.hits.length)));
    else if (matchedSources && wasEmpty) scheduleTree();
  }
  if (e.kind === "file") {
    const g = group(e.key);
    if (e.error) {
      filesErrored++;
      g.error = e.error;
      g.hits = [];
      g.lines = [];
      if (activeKey === e.key) {
        activeHit = null;
        ++readVersion;
        ++contextVersion;
        byId("context").replaceChildren();
        if (page.length) paintReader();
      }
    }
    if (e.truncated) truncatedFiles++;
    rebuildOrder();
    if (!activeHit && !userNavigated && total) choose(0, false);
    statusText(
      `已检索 ${fmt(e.filesDone)} / ${fmt(e.totalFiles)} 个文件 · ${fmt(total)} 个命中`,
    );
    scheduleHits();
    if (e.error) scheduleTree();
  }
  if (e.kind === "done") {
    running = false;
    // Workers may finish in any order. Leave an explicit reading choice intact.
    if (!e.cancelled && !userNavigated && total && hitIndex() !== 0)
      choose(0, false);
    const notes = [
      e.cancelled ? "已停止" : "检索完成",
      `${fmt(order.length)} / ${fmt(leaves.length)} 个文件命中`,
      (truncatedFiles || e.cancelled ? "已收集 " : "") + `${fmt(total)} 个命中`,
      `${(e.elapsedMs / 1000).toFixed(2)} 秒`,
    ];
    if (filesErrored) notes.push(`${filesErrored} 个文件读取失败`);
    if (truncatedFiles) notes.push(`${truncatedFiles} 个文件达到命中上限`);
    statusText(
      notes.join(" · "),
      e.cancelled || filesErrored || truncatedFiles ? "notice" : "ready",
    );
    if (activeKey && !activeHit && !userNavigated) loadPage(pageStart);
    updateButtons();
  }
}
async function exportHits() {
  if (!collectedTotal || running || pendingSources) return;
  try {
    const path = await invoke("export_hits", { requestId: resultId });
    if (path) statusText(`已导出至 ${path}`);
  } catch (error) {
    failure(error);
  }
}
async function copyHit() {
  const hit = readerFocus();
  if (!hit) return;
  try {
    await navigator.clipboard.writeText(
      `${nodes.get(activeKey).label}:${hit.lineNo}\n${hit.line}`,
    );
    statusText("已复制当前命中");
  } catch (error) {
    failure(error);
  }
}
function setup() {
  setupSearchViews();
  for (const c of [
    "auto",
    "utf-8",
    "gbk",
    "gb18030",
    "utf-16",
    "utf-16-le",
    "utf-16-be",
    "big5",
    "latin-1",
  ]) {
    const opt = el("option", null, c === "auto" ? "自动" : c);
    opt.value = c;
    byId("encoding").append(opt);
  }
  for (const level of ["TRACE", "DEBUG", "INFO", "WARN", "ERROR", "FATAL"]) {
    const label = el("label"),
      check = el("input");
    check.type = "checkbox";
    check.value = level;
    label.append(check, level);
    byId("levels").append(label);
  }
  const menu = el("div", "popup");
  menu.id = "sourceMenu";
  menu.setAttribute("role", "menu");
  menu.setAttribute("aria-label", "来源操作");
  menu.hidden = true;
  document.body.append(menu);
  byId("searchForm").onsubmit = (e) => {
    e.preventDefault();
    startSearch();
  };
  byId("files").onclick = () =>
    changeRoots("pick_sources", { directories: false });
  byId("folder").onclick = () =>
    changeRoots("pick_sources", { directories: true });
  byId("remove").onclick = () => {
    if (!byId("remove").disabled)
      changeRoots("remove_source", { key: selectedKey });
  };
  byId("tree").addEventListener("keydown", navigateTree);
  byId("tree").addEventListener("focusin", (e) => {
    if (!e.target.matches('[role="treeitem"]')) return;
    const old = byId("tree").querySelector('[tabindex="0"]');
    if (old && old !== e.target) old.tabIndex = -1;
    e.target.tabIndex = 0;
  });
  byId("reader").addEventListener("click", (e) => {
    const action = e.target.closest("[data-pick]");
    if (action) byId(action.dataset.pick).click();
  });
  for (const [id, state] of [
    ["sourcesToggle", "sources-folded"],
    ["contextToggle", "context-folded"],
  ]) {
    byId(id).onclick = () => {
      const folded = document.body.classList.toggle(state);
      byId(id).setAttribute("aria-expanded", String(!folded));
      scheduleHits();
    };
  }
  byId("clear").onclick = clearSearch;
  byId("apply").onclick = startSearch;
  const refreshDraft = () => {
    refreshFilterState();
    if (!appliedQuery) byId("filterState").textContent = "待应用";
  };
  for (const id of ["filters", "case", "regex"])
    byId(id).addEventListener("input", refreshDraft);
  byId("stop").onclick = stopSearch;
  byId("advanced").onclick = () => {
    toggleFilters(byId("filters").hidden);
    save();
  };
  byId("theme").onclick = () => {
    dark = !dark;
    refreshTheme();
    save();
  };
  byId("preferences").onclick = (e) =>
    togglePopup("prefsPanel", e.currentTarget);
  byId("history").onclick = (e) => {
    populateHistory();
    togglePopup("historyPanel", e.currentTarget);
  };
  byId("favorite").onclick = () => {
    const q = byId("query").value.trim();
    if (!q) return;
    favorites = favorites.includes(q)
      ? favorites.filter((v) => v !== q)
      : [q, ...favorites].slice(0, 20);
    refreshFavorite();
    save();
  };
  byId("query").oninput = () => {
    refreshFavorite();
    refreshFilterState();
  };
  byId("sourceView").onclick = () => {
    matchedSources = !matchedSources;
    preferMatchedSources = matchedSources;
    renderTree();
  };
  for (const id of [
    "wrap",
    "fontSize",
    "radius",
    "mode",
    "encoding",
    "regex",
    "case",
  ])
    byId(id).addEventListener("change", () => {
      if (id === "radius") {
        byId(id).value = bounded(id, 0, 50, 5);
        if (expandedLine !== null) showContext(hitsFor(expandedLine)[0]);
      }
      if (id === "fontSize") byId(id).value = bounded(id, 10, 32, 14);
      displayPrefs();
      save();
      if (id === "encoding" && !hasSearch && activeKey) loadPage(pageStart);
    });
  const reader = byId("reader");
  let scrollDirection = 0,
    intentUntil = 0;
  reader.addEventListener(
    "scroll",
    () => {
      if (!filterOnly && performance.now() < intentUntil && scrollDirection)
        extendReader(scrollDirection);
      if (page.length) updateButtons();
    },
    { passive: true },
  );
  reader.addEventListener(
    "wheel",
    (e) => {
      if (!e.ctrlKey && Math.abs(e.deltaY) > Math.abs(e.deltaX)) {
        userNavigated = true;
        scrollDirection = e.deltaY;
        intentUntil = performance.now() + 250;
        extendReader(e.deltaY);
      }
    },
    { passive: true },
  );
  reader.addEventListener("pointerdown", () => {
    readerPointerDown = true;
    userNavigated = true;
  });
  for (const name of ["pointerup", "pointercancel", "blur"])
    window.addEventListener(name, () => {
      readerPointerDown = false;
      scheduleReadPaint();
    });
  byId("hits").onscroll = scheduleHits;
  const keepReadingPosition = () => {
    if (running && activeHit) userNavigated = true;
  };
  for (const surface of [byId("hits"), byId("context")]) {
    surface.addEventListener("pointerdown", keepReadingPosition);
    surface.addEventListener("wheel", keepReadingPosition, { passive: true });
    surface.addEventListener("keydown", keepReadingPosition);
  }
  new ResizeObserver(scheduleHits).observe(byId("hits"));
  byId("prevHit").onclick = () => navigate(-1);
  byId("nextHit").onclick = () => navigate(1);
  byId("prevPage").onclick = () => pageStep(-1);
  byId("nextPage").onclick = () => pageStep(1);
  byId("copy").onclick = copyHit;
  byId("export").onclick = exportHits;
  byId("filterView").onclick = () => {
    showContext(null);
    filterOnly = !filterOnly;
    if (
      filterOnly &&
      !page.some((row) => hitsFor(row.lineNo).length) &&
      visibleGroup(activeKey)?.lines.length
    ) {
      loadPage(visibleGroup(activeKey).lines[0]);
    } else {
      paintReader(true);
      updateButtons();
    }
  };
  document.addEventListener("pointerdown", (e) => {
    if (!e.target.closest(".popup,#history,#preferences")) closePopups();
  });
  window.addEventListener("resize", closePopups);
  document.addEventListener("keydown", (e) => {
    if (e.isComposing) return;
    const key = e.key.toLowerCase(),
      ctrl = e.ctrlKey || e.metaKey;
    const popup = e.target.closest(".popup");
    if (
      popup &&
      ["historyPanel", "sourceMenu"].includes(popup.id) &&
      ["arrowup", "arrowdown", "home", "end"].includes(key)
    ) {
      const items = [...popup.querySelectorAll("button")];
      if (!items.length) return;
      const index = items.indexOf(document.activeElement);
      const next =
        key === "home"
          ? 0
          : key === "end"
            ? items.length - 1
            : (index + (key === "arrowdown" ? 1 : -1) + items.length) %
              items.length;
      e.preventDefault();
      items[next].focus();
      return;
    }
    if (key === "escape") {
      e.preventDefault();
      if (document.querySelector(".popup:not([hidden])")) closePopups(true);
      else if (fileFind) closeFileFind();
      else if (
        !byId("filters").hidden &&
        (byId("filters").contains(e.target) || e.target === byId("advanced"))
      ) {
        toggleFilters(false);
        byId("advanced").focus({ preventScroll: true });
        save();
      } else if (running) stopSearch();
      return;
    }
    if (ctrl && key === "f") {
      e.preventDefault();
      closePopups();
      if (!e.shiftKey && activeKey) openFileFind(selectedReaderText());
      else {
        if (fileFind) closeFileFind();
        byId("query").focus();
        byId("query").select();
      }
    } else if (ctrl && key === "o") {
      e.preventDefault();
      closePopups();
      byId(e.shiftKey ? "folder" : "files").click();
    } else if (ctrl && key === "e") {
      e.preventDefault();
      exportHits();
    } else if (key === "f3") {
      e.preventDefault();
      closePopups();
      if (fileFind) stepFileFind(e.shiftKey ? -1 : 1);
      else navigate(e.shiftKey ? -1 : 1);
    } else if (ctrl && key === "l") {
      e.preventDefault();
      closePopups();
      clearSearch();
    } else if (key === "enter" && byId("filters").contains(e.target)) {
      e.preventDefault();
      startSearch();
    } else if (
      e.target === byId("hits") &&
      ["arrowup", "arrowdown", "home", "end", "pageup", "pagedown"].includes(
        key,
      )
    ) {
      e.preventDefault();
      if (!total) return;
      if (key === "home" || key === "end")
        choose(key === "home" ? 0 : total - 1);
      else if (key === "pageup" || key === "pagedown") {
        const step = Math.max(
          1,
          Math.floor(e.target.clientHeight / lineHeight),
        );
        const current = Math.max(0, hitIndex());
        choose(
          Math.max(
            0,
            Math.min(total - 1, current + (key === "pageup" ? -step : step)),
          ),
        );
      } else navigate(key === "arrowup" ? -1 : 1);
    } else if (
      e.target === byId("reader") &&
      ["pageup", "pagedown", "arrowup", "arrowdown"].includes(key)
    ) {
      const reader = e.target,
        delta =
          (key === "pagedown" || key === "arrowdown" ? 1 : -1) *
          (key.startsWith("page") ? reader.clientHeight * 0.9 : 36);
      extendReader(delta);
    }
  });
  document.addEventListener("selectionchange", scheduleReadPaint);
  updateButtons();
  if (desktop) {
    desktop.event
      .listen("search-update", (e) => searchUpdate(e.payload))
      .catch(failure);
    desktop.webview
      .getCurrentWebview()
      .onDragDropEvent((e) => {
        const p = e.payload;
        byId("drop").hidden = !["enter", "over"].includes(p.type);
        if (p.type === "drop" && p.paths?.length)
          changeRoots("add_sources", { paths: p.paths });
      })
      .catch(failure);
  }
  restore().catch(failure);
}
setup();
