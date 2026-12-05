"use strict";

// Global hits stay owned by the submitted search. A result filter selects the
// same hit objects, so two occurrences on the same line keep their identities.
const resultChunk = 4;
let collectedTotal = 0;
let collectedFiles = 0;
let subset = null;
let emptyFilterAnchor = null;
let openGroups = new Set();
let groupPages = new Map();
let geometryDirty = true;
let sidebarTab = "sources";
let expandedLine = null;
let filterGeneration = 0;
let filterTimer = 0;
let filterBusy = false;
let appliedFilterNeedle = "";
let filterError = "";
let fileGeneration = 0;
let fileTimer = 0;
let fileFind = null;
let lastLocalNeedle = "";

function visibleGroup(key) {
  return (subset || groups).get(key);
}
function readerFocus() {
  return fileFind ? fileFind.hits[fileFind.index] : activeHit;
}
function switchTab(tab) {
  sidebarTab = tab;
  for (const [name, button, panel] of [
    ["sources", "sourceTab", "sourcePane"], ["results", "resultsTab", "matchPane"],
  ]) {
    const active = tab === name;
    byId(button).setAttribute("aria-selected", String(active));
    byId(button).tabIndex = active ? 0 : -1;
    byId(panel).hidden = !active;
  }
  scheduleHits();
}
function sourceBreadcrumb(key) {
  const parts = [];
  for (let k = key; k; k = parents.get(k)) parts.unshift(nodes.get(k)?.label || "");
  return parts.join(" / ");
}
function resultGeometry() {
  if (!geometryDirty) return;
  geometryDirty = false;
  const style = getComputedStyle(document.documentElement);
  const head = parseFloat(style.getPropertyValue("--hit-group-height"));
  const footer = parseFloat(style.getPropertyValue("--hit-pager-height"));
  let top = 0;
  for (const section of order) {
    section.top = top;
    section.rowTop = top + head;
    section.offset = Math.min(groupPages.get(section.key) || 0,
      Math.floor((section.hits.length - 1) / resultChunk)) * resultChunk;
    section.shown = openGroups.has(section.key)
      ? Math.min(resultChunk, section.hits.length - section.offset) : 0;
    section.pagerTop = section.rowTop + section.shown * lineHeight;
    top = section.pagerTop + (section.shown && section.hits.length > resultChunk ? footer : 0);
    section.bottom = top;
  }
  byId("hitRows").style.height = top + "px";
}
function renderedHitTop() {
  const row = byId("hitRows").querySelector('.hitrow[aria-selected="true"]');
  return row ? parseFloat(row.style.top) : null;
}
function resultRowTop(index) {
  const section = order[firstAt(order, (s) => s.end > index)];
  if (!section || index < 0) return null;
  resultGeometry();
  const local = index - section.start - section.offset;
  return local >= 0 && local < section.shown ? section.rowTop + local * lineHeight : null;
}
function revealResult(index) {
  const section = order[firstAt(order, (s) => s.end > index)];
  if (!section || index < 0) return;
  const pageNumber = Math.floor((index - section.start) / resultChunk);
  if (!openGroups.has(section.key) || (groupPages.get(section.key) || 0) !== pageNumber)
    geometryDirty = true;
  openGroups.add(section.key);
  groupPages.set(section.key, pageNumber);
  const box = byId("hits");
  const top = resultRowTop(index);
  if (box.clientHeight && (top < box.scrollTop || top + lineHeight > box.scrollTop + box.clientHeight))
    box.scrollTop = Math.max(0, top - (box.clientHeight - lineHeight) / 2);
}
function renderResultRow(section, n) {
  const index = section.start + n;
  const hit = section.hits[n];
  const row = el("button", "hitrow");
  row.type = "button";
  row.tabIndex = -1;
  row.id = "hit-option-" + index;
  row.setAttribute("role", "option");
  row.setAttribute("aria-selected", String(hit === activeHit && section.key === activeKey));
  row.setAttribute("aria-posinset", index + 1);
  row.setAttribute("aria-setsize", total);
  row.style.top = (section.rowTop + (n - section.offset) * lineHeight) + "px";
  row.title = sourceBreadcrumb(section.key) + " · 第 " + hit.lineNo + " 行";
  const meta = el("span", "hitmeta"), message = el("span", "hittext");
  const clock = appendHitPreview(meta, message, hit);
  if (clock) meta.append(el("time", "hittime", clock));
  row.append(meta, el("span", "hitline", "L" + fmt(hit.lineNo)), message);
  row.onclick = () => {
    choose(index);
    byId("hits").focus({preventScroll: true});
  };
  return row;
}
function renderGroupedResults() {
  const box = byId("hits"), content = byId("hitRows");
  const focused = content.contains(document.activeElement) ? document.activeElement : null;
  resultGeometry();
  const frag = document.createDocumentFragment();
  const bottom = box.scrollTop + box.clientHeight + 2 * lineHeight;
  let i = firstAt(order, (s) => s.bottom > box.scrollTop - 2 * lineHeight);
  for (; i < order.length && order[i].top < bottom; i++) {
    const s = order[i];
    const name = nodes.get(s.key).label;
    const open = openGroups.has(s.key);
    const header = el("button", "hit-group");
    header.type = "button";
    header.dataset.group = s.key;
    header.title = sourceBreadcrumb(s.key);
    header.style.top = s.top + "px";
    header.setAttribute("aria-expanded", String(open));
    header.setAttribute("aria-label", header.title + "，" + s.hits.length + " 处");
    header.append(el("span", "group-caret", open ? "▾" : "▸"),
      el("span", "group-name", name), el("span", "count", fmt(s.hits.length)));
    header.onclick = () => {
      if (open) openGroups.delete(s.key);
      else openGroups.add(s.key);
      geometryDirty = true;
      renderHits();
    };
    frag.append(header);
    for (let j = s.offset; j < s.offset + s.shown; j++) frag.append(renderResultRow(s, j));
    if (s.shown && s.hits.length > resultChunk) {
      const pager = el("div", "hit-pager");
      pager.style.top = s.pagerTop + "px";
      const prev = el("button", "", "‹"), next = el("button", "", "›");
      for (const [button, delta, label] of [[prev, -1, "上一组"], [next, 1, "下一组"]]) {
        button.type = "button";
        button.ariaLabel = name + " " + label;
        button.dataset.groupPage = s.key;
        button.dataset.delta = delta;
        button.disabled = delta < 0 ? s.offset === 0 : s.offset + s.shown >= s.hits.length;
        button.onclick = () => {
          groupPages.set(s.key, Math.floor(s.offset / resultChunk) + delta);
          geometryDirty = true;
          renderHits();
        };
      }
      pager.append(prev, el("span", "", (s.offset + 1) + "–" + (s.offset + s.shown) + " / " + fmt(s.hits.length)), next);
      frag.append(pager);
    }
  }
  content.replaceChildren(frag);
  if (focused) {
    const controls = Array.from(content.querySelectorAll("button"));
    const {group, groupPage, delta} = focused.dataset;
    const replacement = group ? controls.find(b => b.dataset.group === group) :
      groupPage ? controls.find(b => b.dataset.groupPage === groupPage && b.dataset.delta === delta && !b.disabled) ||
        controls.find(b => b.dataset.groupPage === groupPage && !b.disabled) : null;
    (replacement || box).focus({preventScroll: true});
  }
  const selected = content.querySelector('.hitrow[aria-selected="true"]');
  if (selected) box.setAttribute("aria-activedescendant", selected.id);
  else box.removeAttribute("aria-activedescendant");
}

function refreshSearchViews() {
  const typed = byId("resultFilter").value.trim();
  byId("resultFilter").disabled = running || !hasSearch;
  byId("clearResultFilter").hidden = !typed;
  byId("resultFilter").setAttribute("aria-invalid", String(Boolean(filterError)));
  byId("resultFilterSummary").textContent = filterError || (filterBusy ? "正在筛选…" :
    subset !== null ? "显示 " + fmt(total) + " / " + fmt(collectedTotal) + " 处" :
    hasSearch && collectedFiles ? fmt(collectedFiles) + " 个命中文件" : "");
  byId("exportLabel").textContent = subset !== null ? "导出全部 " + fmt(collectedTotal) + " 处" : "导出命中";
  byId("openFileFind").disabled = !activeKey;
  byId("openFileFind").setAttribute("aria-expanded", String(!!fileFind));
  byId("fileFindBar").hidden = !fileFind;
  const find = fileFind;
  if (find) byId("closeFileFind").textContent = find.anchor.hit ? "返回原命中" : "返回原文";
  const focus = readerFocus();
  byId("copy").disabled = !focus;
  byId("contextLine").textContent = focus ? "第 " + fmt(focus.lineNo) + " 行" : "";
  byId("fileFindPrev").disabled = byId("fileFindNext").disabled = !find?.hits.length;
  byId("fileFindPosition").textContent = !find ? "" : find.error ? find.error :
    find.pending ? "查找中…" : !find.needle ? "" : !find.hits.length ? "0 处" :
    fmt(find.index + 1) + " / " + fmt(find.hits.length) + (find.truncated ? "（已达上限）" : "");
}
function stopAux(lane, generation) {
  if (generation && desktop) invoke("cancel_aux", { lane, generation }).catch(failure);
}
function resetSearchViews() {
  closeFileFind(false);
  clearTimeout(filterTimer);
  if (filterBusy) stopAux("filter", filterGeneration);
  ++filterGeneration;
  filterBusy = false;
  appliedFilterNeedle = filterError = "";
  subset = null;
  emptyFilterAnchor = null;
  byId("resultFilter").value = "";
  openGroups = new Set();
  groupPages = new Map();
  geometryDirty = true;
  expandedLine = null;
}
function snapshotResultView() {
  return { subset, emptyFilterAnchor, openGroups, groupPages, sidebarTab, appliedFilterNeedle, filterError, filterBusy, input: byId("resultFilter").value };
}
function restoreResultView(view) {
  subset = view.subset;
  emptyFilterAnchor = view.emptyFilterAnchor;
  openGroups = view.openGroups;
  groupPages = view.groupPages;
  appliedFilterNeedle = view.appliedFilterNeedle;
  filterError = view.filterError;
  byId("resultFilter").value = view.input;
  switchTab(view.sidebarTab);
}
function setSubset(next) {
  if (fileFind) closeFileFind(true, false);
  const oldKey = activeKey;
  const oldHit = activeHit || (emptyFilterAnchor?.key === oldKey ? emptyFilterAnchor.hit : null);
  subset = next;
  groupPages.clear();
  showContext(null);
  rebuildOrder();
  const same = hitIndex(oldKey, oldHit);
  if (same >= 0) {
    activeHit = oldHit;
    emptyFilterAnchor = null;
    revealResult(same);
    if (readerReady) paintReader();
  } else if (total) {
    emptyFilterAnchor = null;
    choose(order.find(section => section.key === oldKey)?.start ?? 0);
  } else {
    emptyFilterAnchor = oldHit && {key: oldKey, hit: oldHit};
    activeHit = null;
    if (readerReady) paintReader();
  }
  renderHits();
}
function queueResultFilter() {
  if (fileFind) closeFileFind(true, false);
  clearTimeout(filterTimer);
  if (filterBusy) stopAux("filter", filterGeneration);
  const generation = ++filterGeneration;
  const id = resultId;
  const needle = byId("resultFilter").value.trim();
  filterBusy = false;
  filterError = "";
  if (!needle) {
    appliedFilterNeedle = "";
    setSubset(null);
    return;
  }
  if (running || !hasSearch) return;
  filterBusy = true;
  refreshSearchViews();
  filterTimer = setTimeout(async () => {
    try {
      const result = await invoke("filter_results", { requestId: id, needle, generation });
      if (id !== resultId || generation !== filterGeneration || result.cancelled) return;
      const next = new Map();
      for (const {key, indices} of result.groups) {
        const source = groups.get(key);
        if (!source) continue;
        const hits = indices.map(index => source.hits[index]);
        next.set(key, { hits, lines: [...new Set(hits.map(h => h.lineNo))] });
      }
      appliedFilterNeedle = needle;
      setSubset(next);
    } catch (error) {
      if (generation === filterGeneration) {
        filterError = appliedFilterNeedle ? "筛选失败，仍显示「" + appliedFilterNeedle + "」的结果" : "筛选失败，仍显示全部命中";
        failure(error);
      }
    } finally {
      if (generation === filterGeneration) {
        filterBusy = false;
        refreshSearchViews();
      }
    }
  }, 110);
}
function markTraceLinks(parent, row, hits, focus) {
  const pattern = /\btrace(?:[_-]?id)?\s*[:=]\s*["']?([\w.-]+)/gi;
  let last = 0, column = row.offset;
  for (const match of row.text.matchAll(pattern)) {
    const end = match.index + match[0].length, start = end - match[1].length;
    const prefix = row.text.slice(last, start);
    markText(parent, prefix, column, hits, focus);
    column += Array.from(prefix).length;
    const button = el("button", "trace-link");
    button.type = "button";
    button.title = "在此文件中查找 " + match[1];
    button.dataset.trace = match[1];
    markText(button, match[1], column, hits, focus);
    button.onclick = () => openFileFind(match[1], button);
    parent.append(button);
    column += match[1].length;
    last = end;
  }
  markText(parent, row.text.slice(last), column, hits, focus);
}
function selectedReaderText() {
  const selection = window.getSelection();
  const reader = byId("reader");
  return selection?.rangeCount && !selection.isCollapsed &&
    reader.contains(selection.anchorNode) && reader.contains(selection.focusNode)
    ? selection.toString().trim() : "";
}
function captureFileAnchor(trigger) {
  const reader = byId("reader");
  const top = reader.getBoundingClientRect().top;
  const first = reader.children[firstAt(reader.children, n => n.getBoundingClientRect().bottom > top)];
  return {
    key: activeKey, hit: activeHit, filterOnly, expandedLine, contextRows, tab: sidebarTab,
    trigger, trace: trigger?.closest(".trace-link")?.dataset.trace,
    page: page.slice(), pageStart: readerReady ? pageStart : Math.max(1, (activeHit?.lineNo || pageStart) - (activeHit ? pageSize / 2 : 0)),
    eof, ready: readerReady, top: reader.scrollTop,
    left: reader.scrollLeft, line: Number(first?.dataset.line), offset: first?.getBoundingClientRect().top - top,
    width: reader.clientWidth, sideScroll: byId("hits").scrollTop,
  };
}
function openFileFind(text = "", trigger = document.activeElement) {
  if (!activeKey) return;
  if (!fileFind) {
    const anchor = captureFileAnchor(trigger);
    fileFind = {anchor, key: activeKey, hits: [], index: -1, needle: "", pending: false};
    userNavigated = true;
    filterOnly = false;
    showContext(null);
    byId("fileFindInput").value = text || lastLocalNeedle;
    updateButtons();
    if (readerReady) paintReader();
    queueFileFind();
  } else if (text) {
    byId("fileFindInput").value = text;
    queueFileFind();
  }
  byId("fileFindInput").focus({preventScroll:true});
  byId("fileFindInput").select();
}
function showFileOccurrence() {
  const hit = readerFocus();
  if (hit) loadPage(Math.max(1, hit.lineNo - Math.floor(pageSize / 2)), hit, null, true);
  refreshSearchViews();
}
function queueFileFind() {
  if (!fileFind) return;
  clearTimeout(fileTimer);
  if (fileFind.pending) stopAux("find", fileGeneration);
  const generation = ++fileGeneration;
  const find = fileFind;
  const needle = byId("fileFindInput").value;
  const hadQuery = Boolean(find.needle);
  find.hits = [];
  find.index = -1;
  find.error = null;
  find.needle = needle;
  find.pending = Boolean(needle.trim());
  if (hadQuery && find.anchor.ready) {
    ++readVersion;
    loadingPage = extending = false;
    paintFileAnchor(find.anchor);
  } else if (readerReady) paintReader();
  refreshSearchViews();
  if (!find.pending) return;
  lastLocalNeedle = needle;
  const encoding = hasSearch ? queryEncoding : byId("encoding").value;
  fileTimer = setTimeout(async () => {
    try {
      const result = await invoke("find_in_file", {key: find.key, needle, encoding, generation});
      if (fileFind !== find || generation !== fileGeneration || result.cancelled) return;
      if (result.error) throw new Error(result.error);
      find.hits = result.hits;
      find.truncated = result.truncated;
      const anchor = find.anchor;
      const origin = anchor.hit?.lineNo || anchor.line || anchor.pageStart;
      const following = firstAt(find.hits, hit => hit.lineNo >= origin);
      find.index = find.hits.length ? (following === find.hits.length ? 0 : following) : -1;
      if (readerReady) paintReader();
      showFileOccurrence();
    } catch (error) {
      if (fileFind === find && generation === fileGeneration) {
        find.error = String(error?.message || error);
      }
    } finally {
      if (fileFind === find && generation === fileGeneration) {
        find.pending = false;
        refreshSearchViews();
      }
    }
  }, 100);
}
function stepFileFind(delta) {
  if (!fileFind?.hits.length) return;
  const n = fileFind.hits.length;
  fileFind.index = (fileFind.index + n + delta) % n;
  showFileOccurrence();
}
function paintFileAnchor(anchor) {
  const reader = byId("reader");
  page = anchor.page.slice();
  pageKey = anchor.key;
  pageStart = anchor.pageStart;
  eof = anchor.eof;
  readerReady = true;
  paintReader();
  reader.scrollTop = anchor.top;
  reader.scrollLeft = anchor.left;
  if ((reader.clientWidth !== anchor.width || filterOnly !== anchor.filterOnly) && anchor.line) {
    const row = reader.querySelector('[data-line="' + anchor.line + '"]');
    if (row) reader.scrollTop += row.getBoundingClientRect().top - reader.getBoundingClientRect().top - anchor.offset;
  }
}
function closeFileFind(restore = true, returnFocus = true) {
  if (!fileFind) return;
  const {anchor, pending} = fileFind;
  clearTimeout(fileTimer);
  if (pending) stopAux("find", fileGeneration);
  ++fileGeneration;
  ++readVersion;
  ++contextVersion;
  fileFind = null;
  filterOnly = anchor.filterOnly;
  expandedLine = anchor.expandedLine;
  contextRows = anchor.contextRows;
  loadingPage = extending = false;
  byId("fileFindBar").hidden = true;
  if (!restore) return;
  const reader = byId("reader");
  if (returnFocus) switchTab(anchor.tab);
  updateButtons();
  if (anchor.ready) {
    paintFileAnchor(anchor);
  } else {
    loadPage(anchor.pageStart || 1, anchor.hit);
  }
  byId("hits").scrollTop = anchor.sideScroll;
  updateButtons();
  if (!returnFocus) return;
  const trace = anchor.trace && Array.from(reader.querySelectorAll(".trace-link")).find(b => b.dataset.trace === anchor.trace);
  const target = trace || (anchor.trigger?.isConnected && anchor.trigger !== document.body ? anchor.trigger :
    anchor.tab === "results" && anchor.hit ? byId("hits") : byId("openFileFind"));
  target.focus({preventScroll:true});
}
function setupSearchViews() {
  for (const [id, name] of [["sourceTab", "sources"], ["resultsTab", "results"]]) {
    byId(id).onclick = () => switchTab(name);
    byId(id).onkeydown = e => {
      if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(e.key)) return;
      e.preventDefault();
      const tab = e.key === "Home" ? "sources" : e.key === "End" ? "results" : name === "sources" ? "results" : "sources";
      switchTab(tab);
      byId(tab === "sources" ? "sourceTab" : "resultsTab").focus();
    };
  }
  byId("toggleSidebar").onclick = () => {
    const hidden = document.body.classList.toggle("sidebar-hidden");
    const button = byId("toggleSidebar");
    button.setAttribute("aria-expanded", String(!hidden));
    button.title = button.ariaLabel = hidden ? "展开侧栏" : "收起侧栏";
    scheduleHits();
  };
  byId("resultFilter").oninput = queueResultFilter;
  byId("clearResultFilter").onclick = () => {
    byId("resultFilter").value = "";
    queueResultFilter();
    byId("resultFilter").focus();
  };
  let selected = "";
  byId("openFileFind").onpointerdown = () => { selected = selectedReaderText(); };
  byId("openFileFind").onclick = e => {
    openFileFind(selected || selectedReaderText(), e.currentTarget);
    selected = "";
  };
  byId("fileFindInput").oninput = queueFileFind;
  byId("fileFindInput").onkeydown = e => {
    if (e.key === "Enter" && !e.isComposing) {
      e.preventDefault();
      stepFileFind(e.shiftKey ? -1 : 1);
    }
  };
  byId("fileFindPrev").onclick = () => stepFileFind(-1);
  byId("fileFindNext").onclick = () => stepFileFind(1);
  byId("closeFileFind").onclick = () => closeFileFind();
}
