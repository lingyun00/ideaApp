// ===== Tauri IPC =====
const invoke = (...args) => window.__TAURI__.core.invoke(...args);
const getCurrentWindow = () => window.__TAURI__.webviewWindow.getCurrentWindow();

// ===== Window mode =====
// Capture and Browse are two separate windows loading this same file. The browse
// window is opened with url "index.html?view=browse", so location.search is a
// rock-solid signal (the webviewWindow.getCurrentWindow().label was unreliable
// here, returning undefined). Capture = the ⇧⌘Space overlay; Browse = the list.
const IS_BROWSE = location.search.includes('view=browse');
document.body.classList.add(IS_BROWSE ? 'mode-browse' : 'mode-capture');
if (IS_BROWSE) document.title = '想法池 · 浏览';

// Hide the current window. Browse is a normal window (native hide works); capture
// is a reclassed NSPanel where front-end hide() is unreliable, so go via backend.
function hideThisWindow() {
  if (IS_BROWSE) getCurrentWindow().hide();
  else invoke('hide_capture').catch(() => {});
}

// ===== State =====
let allIdeas = [];
let editingId = null;
let pendingImages = [];
let currentFilter = { status: 'all', tag: null, search: '' };
let darkMode = false;
let deleteUndoId = null;
let deleteUndoTimer = null;
let selectedCardIndex = -1;
let uiTags = [];
let allKnownTags = [];
let isTrashView = false;
let trashIdeas = [];

// ===== DOM =====
const $ = id => document.getElementById(id);
const input = $('input');
const saveBtn = $('saveBtn');
const cancelEditBtn = $('cancelEditBtn');
const previewRow = $('previewRow');
const ideasList = $('ideasList');
const searchInput = $('searchInput');
const tagChips = $('tagChips');
const darkModeBtn = $('darkModeBtn');
const clearDoneBtn = $('clearDoneBtn');
const tagPills = $('tagPills');
const tagInput = $('tagInput');
const tagSuggestions = $('tagSuggestions');
const trashBtn = $('trashBtn');
const trashBadge = $('trashBadge');
const pageCaptureEl = $('pageCaptureEl');
const pageBrowseEl = $('pageBrowseEl');

// ===== Init =====
document.addEventListener('DOMContentLoaded', async () => {
  darkMode = localStorage.getItem('darkMode') === 'true';
  if (darkMode) document.body.classList.add('dark-mode');
  if (IS_BROWSE) {
    pageBrowseEl.classList.add('active');
  } else {
    invoke('set_auto_hide', { enabled: localStorage.getItem('autoHideOnBlur') !== 'false' }).catch(() => {});
    pageCaptureEl.classList.add('active');
    autoResizeInput();
    input.focus();
  }
  await loadIdeas();
  setInterval(updateRelativeTimes, 30000);
  rebuildKnownTags();
});
window.addEventListener('focus', () => {
  // Refresh on focus so each window reflects ideas added/edited in the other.
  loadIdeas();
  if (!IS_BROWSE) input.focus();
});

// ===== Cross-window events =====
// Tray auto-hide checkbox — keep localStorage in sync for next launch.
window.__TAURI__.event.listen('tray:auto-hide-changed', e => {
  localStorage.setItem('autoHideOnBlur', e.payload ? 'true' : 'false');
});
// An idea was saved in the capture window — refresh the browse list live.
window.__TAURI__.event.listen('ideas-updated', () => { if (IS_BROWSE) loadIdeas(); });

// ===== Auto-resize =====
function autoResizeInput() { input.style.height = 'auto'; input.style.height = Math.min(input.scrollHeight, window.innerHeight * 0.55) + 'px'; }
input.addEventListener('input', autoResizeInput);

// ===== Keyboard =====
document.addEventListener('keydown', e => {
  if (e.key === 'w' && (e.metaKey || e.ctrlKey)) { e.preventDefault(); hideThisWindow(); return; }
  if (e.key === 'k' && (e.metaKey || e.ctrlKey)) { e.preventDefault(); if (IS_BROWSE) { searchInput.focus(); searchInput.select(); } else invoke('open_browse').catch(() => {}); return; }
  if (e.key === 'n' && (e.metaKey || e.ctrlKey)) { e.preventDefault(); if (IS_BROWSE) { invoke('show_capture').catch(() => {}); } else { if (editingId) cancelEdit(); input.focus(); } return; }
  if (e.key === 'Escape') {
    if (editingId) { cancelEdit(); return; }
    if (document.activeElement === tagInput) { tagInput.value = ''; tagInput.blur(); hideSuggestions(); input.focus(); return; }
    if (document.activeElement === searchInput) { searchInput.value = ''; searchInput.blur(); currentFilter.search = ''; renderFiltered(); return; }
    hideThisWindow();
    return;
  }
  if (IS_BROWSE && (e.key === 'ArrowDown' || e.key === 'ArrowUp') && document.activeElement !== searchInput) {
    const cards = ideasList.querySelectorAll('.card'); if (!cards.length) return;
    e.preventDefault();
    selectedCardIndex = e.key === 'ArrowDown' ? Math.min(selectedCardIndex + 1, cards.length - 1) : Math.max(selectedCardIndex - 1, 0);
    cards.forEach(c => c.classList.remove('selected'));
    cards[selectedCardIndex].classList.add('selected');
    cards[selectedCardIndex].scrollIntoView({ block: 'nearest', behavior: 'smooth' });
    return;
  }
  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey) && e.shiftKey && document.activeElement === input) { e.preventDefault(); saveIdea('done'); return; }
  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey) && !e.shiftKey && document.activeElement === input) { e.preventDefault(); saveIdea(); return; }
});

// ===== Search =====
searchInput.addEventListener('input', () => { currentFilter.search = searchInput.value.trim().toLowerCase(); selectedCardIndex = -1; renderFiltered(); });

// ===== Status Pills =====
document.querySelectorAll('.pill').forEach(p => p.addEventListener('click', () => {
  document.querySelector('.pill.active')?.classList.remove('active');
  p.classList.add('active');
  currentFilter.status = p.dataset.status;
  selectedCardIndex = -1;
  renderFiltered();
  updateClearDoneVisibility();
}));
function updateStatusCounts() {
  const c = { all: allIdeas.length, pending: 0, tracking: 0, done: 0 };
  allIdeas.forEach(i => { c[i.status] = (c[i.status] || 0) + 1; });
  document.querySelectorAll('.pill').forEach(p => {
    const s = p.dataset.status;
    p.textContent = { all: '全部', pending: '待处理', tracking: '跟进中', done: '已完成' }[s] + (c[s] ? ` ${c[s]}` : '');
  });
  updateClearDoneVisibility();
}
function updateClearDoneVisibility() { clearDoneBtn.hidden = !(currentFilter.status === 'done' && allIdeas.some(i => i.status === 'done')); }
clearDoneBtn.addEventListener('click', async () => { try { const n = await invoke('clear_done_ideas'); showToast(`已清除 ${n} 条`); await loadIdeas(); } catch (e) { showToast('失败'); } });

// ===== Dark Mode =====
darkModeBtn.addEventListener('click', () => { darkMode = !darkMode; document.body.classList.toggle('dark-mode', darkMode); localStorage.setItem('darkMode', darkMode); });

// ===== Trash =====
trashBtn.addEventListener('click', toggleTrashView);
function toggleTrashView() {
  isTrashView = !isTrashView; trashBtn.classList.toggle('active', isTrashView);
  if (isTrashView) { loadTrashView(); document.querySelector('.filters').style.display = 'none'; document.querySelector('.tag-bar').style.display = 'none'; }
  else { document.querySelector('.filters').style.display = ''; document.querySelector('.tag-bar').style.display = ''; loadIdeas(); }
}
async function loadTrashView() { try { trashIdeas = await invoke('load_trash'); renderTrashList(); } catch (e) { ideasList.innerHTML = '<div class="empty">加载失败</div>'; } }
function renderTrashList() {
  if (!trashIdeas.length) { ideasList.innerHTML = '<div class="empty">回收站为空</div>'; return; }
  ideasList.innerHTML = '<div class="trash-actions-bar"><button class="btn-empty-trash" id="emptyTrashBtn">清空回收站</button></div>' +
    trashIdeas.map(i => { let h; try { h = renderMarkdown(i.content); } catch (_) { h = escapeHtml(i.content); }
    return `<div class="card trash-card" data-id="${i.id}"><div class="card-head"><span class="trash-label">已删除 · ${i.deleted_at || ''}</span><div class="trash-btns"><button class="restore-btn" data-id="${i.id}">↩ 恢复</button><button class="perm-delete-btn" data-id="${i.id}">✕ 删除</button></div></div><div class="card-body">${h}</div>${i.tags?.length ? `<div class="card-tags">${i.tags.map(t => `<span class="card-tag">#${escapeHtml(t)}</span>`).join('')}</div>` : ''}</div>`; }).join('');
  ideasList.onclick = async e => {
    const r = e.target.closest('.restore-btn'); if (r) { e.stopPropagation(); try { await invoke('restore_idea', { id: r.dataset.id }); showToast('已恢复'); await loadTrashView(); updateTrashBadge(); } catch (er) { showToast('失败'); } return; }
    const d = e.target.closest('.perm-delete-btn'); if (d) { e.stopPropagation(); try { await invoke('permanently_delete_idea', { id: d.dataset.id }); showToast('已删除'); await loadTrashView(); updateTrashBadge(); } catch (er) { showToast('失败'); } return; }
    const eb = e.target.closest('#emptyTrashBtn'); if (eb) { e.stopPropagation(); if (!eb.dataset.c) { eb.dataset.c = '1'; eb.textContent = '⚠ 再次点击确认'; eb.classList.add('confirming'); setTimeout(() => { eb.dataset.c = ''; eb.textContent = '清空回收站'; eb.classList.remove('confirming'); }, 3000); return; } try { const n = await invoke('empty_trash'); showToast(`已删除 ${n} 条`); await loadTrashView(); updateTrashBadge(); } catch (er) { showToast('失败'); } }
  };
}
async function updateTrashBadge() { try { const n = await invoke('get_trash_count'); trashBadge.textContent = n; trashBadge.hidden = n === 0; } catch (_) { trashBadge.hidden = true; } }

// ===== Tag Input =====
let suggIdx = -1;
tagInput.addEventListener('keydown', e => {
  const items = tagSuggestions.querySelectorAll('.tag-suggestion');
  if (e.key === 'ArrowDown' && items.length) { e.preventDefault(); suggIdx = Math.min(suggIdx + 1, items.length - 1); items.forEach((el, i) => el.classList.toggle('selected', i === suggIdx)); return; }
  if (e.key === 'ArrowUp' && items.length) { e.preventDefault(); suggIdx = Math.max(suggIdx - 1, 0); items.forEach((el, i) => el.classList.toggle('selected', i === suggIdx)); return; }
  if (e.key === 'Enter' || e.key === ',') { e.preventDefault(); if (suggIdx >= 0 && items[suggIdx]) addUiTag(items[suggIdx].dataset.tag); else { const ps = tagInput.value.split(/[,，]/).map(s => s.trim()).filter(Boolean); ps.forEach(p => addUiTag(p)); } tagInput.value = ''; hideSuggestions(); return; }
  if (e.key === 'Escape') { hideSuggestions(); return; }
  if (e.key === 'Backspace' && !tagInput.value && uiTags.length) removeUiTag(uiTags.length - 1);
});
tagInput.addEventListener('input', () => tagInput.value.trim() ? showSuggestions(tagInput.value.trim()) : hideSuggestions());
tagInput.addEventListener('blur', () => setTimeout(hideSuggestions, 150));
function addUiTag(t) { t = t.trim().replace(/^#/, ''); if (!t || uiTags.includes(t)) return; uiTags.push(t); renderTagPills(); }
function removeUiTag(i) { uiTags.splice(i, 1); renderTagPills(); }
function renderTagPills() {
  tagPills.innerHTML = uiTags.map((t, i) => `<span class="tag-pill">#${escapeHtml(t)}<span class="tag-remove" data-i="${i}">&times;</span></span>`).join('');
  tagPills.querySelectorAll('.tag-remove').forEach(b => b.addEventListener('click', () => removeUiTag(+b.dataset.i)));
}
function showSuggestions(q) {
  q = q.toLowerCase().replace(/^#/, '');
  const m = allKnownTags.filter(([t]) => t.toLowerCase().includes(q) && !uiTags.includes(t)).slice(0, 8);
  if (!m.length) { hideSuggestions(); return; }
  suggIdx = -1;
  tagSuggestions.innerHTML = m.map(([t, c]) => `<div class="tag-suggestion" data-tag="${escapeHtml(t)}">#${escapeHtml(t)} <span class="tag-count">${c}</span></div>`).join('');
  const r = (tagInput.closest('.tag-input-area') || tagInput).getBoundingClientRect();
  tagSuggestions.style.top = (r.bottom + 2) + 'px'; tagSuggestions.style.left = r.left + 'px'; tagSuggestions.style.width = Math.max(r.width, 180) + 'px';
  tagSuggestions.classList.add('visible');
  tagSuggestions.querySelectorAll('.tag-suggestion').forEach(el => el.addEventListener('mousedown', ev => { ev.preventDefault(); addUiTag(el.dataset.tag); tagInput.value = ''; hideSuggestions(); }));
}
function hideSuggestions() { tagSuggestions.classList.remove('visible'); tagSuggestions.innerHTML = ''; suggIdx = -1; }
function rebuildKnownTags() { const m = {}; allIdeas.forEach(i => (i.tags || []).forEach(t => { m[t] = (m[t] || 0) + 1; })); allKnownTags = Object.entries(m).sort((a, b) => b[1] - a[1]); }

// ===== Paste & Drag =====
document.addEventListener('paste', e => { const items = e.clipboardData?.items; if (!items) return; for (const it of items) { if (it.type.startsWith('image/')) { e.preventDefault(); const f = it.getAsFile(); if (!f) continue; const r = new FileReader(); r.onload = ev => addPendingImage(ev.target.result.split(',')[1]); r.readAsDataURL(f); return; } } });
const captureBox = document.querySelector('.capture-box');
if (captureBox) {
  captureBox.addEventListener('dragover', e => { e.preventDefault(); captureBox.classList.add('drag-over'); });
  captureBox.addEventListener('dragleave', e => { e.preventDefault(); captureBox.classList.remove('drag-over'); });
  captureBox.addEventListener('drop', e => { e.preventDefault(); captureBox.classList.remove('drag-over'); const fs = e.dataTransfer?.files; if (!fs) return; for (const f of fs) { if (f.type.startsWith('image/')) { const r = new FileReader(); r.onload = ev => addPendingImage(ev.target.result.split(',')[1]); r.readAsDataURL(f); } } });
}

// ===== Save =====
saveBtn.addEventListener('click', () => saveIdea());
cancelEditBtn.addEventListener('click', () => cancelEdit());
async function saveIdea(status = null) {
  if (editingId) return;
  const content = input.value.trim();
  if (!content && !pendingImages.length) { showToast('请输入内容'); return; }
  const tags = [...new Set([...extractTags(content), ...uiTags])];
  const imageData = pendingImages[0] || null;
  let idea;
  try {
    idea = await invoke('save_idea', { content, imageData, tags, dueDate: null });
    for (let i = 1; i < pendingImages.length; i++) await invoke('add_image', { id: idea.id, imageData: pendingImages[i] });
    if (status) await invoke('update_status', { id: idea.id, status });
  } catch (e) { showToast('保存失败'); return; }
  // Saved OK — reset, refresh local tags, then collapse the overlay (use-and-dismiss).
  // The backend emits "ideas-updated" so the browse window refreshes live; nothing
  // here may throw, otherwise a successful save would look like a failure.
  resetInputArea();
  loadIdeas();
  hideThisWindow();
}
function resetInputArea() { input.value = ''; pendingImages = []; previewRow.innerHTML = ''; editingId = null; uiTags = []; cancelEditBtn.hidden = true; saveBtn.textContent = '保存'; renderTagPills(); autoResizeInput(); }
function cancelEdit() { resetInputArea(); input.focus(); }

// ===== Pending Images =====
function addPendingImage(b64) { pendingImages.push(b64); renderPendingImages(); }
function renderPendingImages() {
  previewRow.innerHTML = pendingImages.map((b, i) => `<div class="preview-item"><img src="data:image/png;base64,${b}"><button class="btn-remove" data-i="${i}">&times;</button></div>`).join('');
  previewRow.querySelectorAll('.btn-remove').forEach(b => b.addEventListener('click', () => { pendingImages.splice(+b.dataset.i, 1); renderPendingImages(); }));
}

// ===== Image cache =====
// get_image_base64 hits disk + base64-encodes on every call; cache by path so
// re-renders (live search re-renders per keystroke) don't re-fetch the same image.
const imageCache = new Map();
async function loadImageInto(el, path) {
  try {
    let b = imageCache.get(path);
    if (b === undefined) { b = await invoke('get_image_base64', { path }); imageCache.set(path, b); }
    el.src = 'data:image/png;base64,' + b;
  } catch (_) { el.style.display = 'none'; }
}

// ===== Load =====
async function loadIdeas() {
  try {
    allIdeas = await invoke('load_ideas');
    // Skip re-render while an inline edit is open — otherwise a focus / ideas-updated
    // refresh would wipe the editing card and leave editingId stuck.
    if (IS_BROWSE && !isTrashView && !editingId) { renderFiltered(); renderTagChips(); updateStatusCounts(); }
    updateTrashBadge(); rebuildKnownTags();
  } catch (e) { ideasList.innerHTML = '<div class="empty">加载失败</div>'; }
}

// ===== Filter & Render =====
function getFilteredIdeas() {
  let ideas = [...allIdeas];
  ideas.sort((a, b) => { if (a.pinned !== b.pinned) return b.pinned - a.pinned; return b.created_at.localeCompare(a.created_at); });
  if (currentFilter.status !== 'all') ideas = ideas.filter(i => i.status === currentFilter.status);
  if (currentFilter.tag) ideas = ideas.filter(i => i.tags.includes(currentFilter.tag));
  if (currentFilter.search) { const q = currentFilter.search; ideas = ideas.filter(i => i.content.toLowerCase().includes(q) || i.tags.some(t => t.toLowerCase().includes(q))); }
  return ideas;
}

function renderFiltered() {
  const ideas = getFilteredIdeas();
  if (!ideas.length) { ideasList.innerHTML = '<div class="empty">没有找到想法</div>'; selectedCardIndex = -1; return; }
  const sq = currentFilter.search;
  ideasList.innerHTML = ideas.map((idea, idx) => {
    const sl = { pending: '待处理', tracking: '跟进中', done: '已完成' };
    const ns = { pending: 'tracking', tracking: 'done', done: 'pending' };
    let ch; try { ch = highlightSearch(renderMarkdown(idea.content), sq); } catch (_) { ch = escapeHtml(idea.content); }
    return `<div class="card ${idea.pinned ? 'pinned' : ''} ${idea.status === 'done' ? 'done' : ''} status-${idea.status} ${idx === selectedCardIndex ? 'selected' : ''}" data-id="${idea.id}" data-idx="${idx}">
      <div class="card-body">${ch}</div>
      ${idea.images?.length ? `<div class="card-imgs">${idea.images.map(img => `<img class="card-img" data-img="${escapeHtml(img)}" loading="lazy">`).join('')}</div>` : ''}
      ${idea.tags?.length ? `<div class="card-tags">${idea.tags.map(t => `<span class="card-tag" data-tag="${escapeHtml(t)}">#${escapeHtml(t)}</span>`).join('')}</div>` : ''}
      <div class="card-foot">
        <div class="card-actions">
          <button class="card-act ${idea.pinned ? 'pin-active' : ''}" data-act="pin" data-id="${idea.id}">${idea.pinned ? '★' : '☆'}</button>
          <button class="card-act" data-act="edit" data-id="${idea.id}">✎</button>
          <button class="card-act act-del" data-act="del" data-id="${idea.id}">✕</button>
        </div>
        <div class="card-meta">
          <div class="dot ${idea.status}" title="切换为${sl[ns[idea.status]]}" data-next="${ns[idea.status]}" data-id="${idea.id}"></div>
          <span class="card-status st-${idea.status}">${sl[idea.status]}</span>
          <span class="card-sep">·</span>
          <span class="card-time" data-created="${escapeHtml(idea.created_at)}">${formatRelativeTime(idea.created_at)}</span>
        </div>
      </div>
    </div>`;
  }).join('');

  // Events
  ideasList.querySelectorAll('.card-img[data-img]').forEach(img => { loadImageInto(img, img.dataset.img); img.addEventListener('click', () => { if (img.src) openLightbox(img.src); }); });
  ideasList.querySelectorAll('.dot').forEach(d => d.addEventListener('click', async () => { try { await invoke('update_status', { id: d.dataset.id, status: d.dataset.next }); await loadIdeas(); } catch (_) { showToast('失败'); } }));
  ideasList.querySelectorAll('.card-act').forEach(b => {
    b.addEventListener('click', async e => {
      e.stopPropagation();
      const id = b.dataset.id, act = b.dataset.act;
      if (act === 'pin') { try { await invoke('toggle_pin', { id }); await loadIdeas(); } catch (_) {} }
      else if (act === 'edit') startEdit(id);
      else if (act === 'del') softDelete(id);
    });
  });
  ideasList.querySelectorAll('.card-tag').forEach(t => t.addEventListener('click', () => { const tg = t.dataset.tag; currentFilter.tag = currentFilter.tag === tg ? null : tg; selectedCardIndex = -1; renderFiltered(); renderTagChips(); }));
}

function updateRelativeTimes() { document.querySelectorAll('[data-created]').forEach(el => { el.textContent = formatRelativeTime(el.dataset.created); }); }

// ===== Tag Chips =====
function renderTagChips() {
  const m = {}; allIdeas.forEach(i => (i.tags || []).forEach(t => { m[t] = (m[t] || 0) + 1; }));
  const tags = Object.entries(m).sort((a, b) => b[1] - a[1]).slice(0, 15);
  if (!tags.length) { tagChips.innerHTML = ''; return; }
  tagChips.innerHTML = tags.map(([t, c]) => `<span class="chip ${currentFilter.tag === t ? 'active' : ''}" data-tag="${escapeHtml(t)}">#${escapeHtml(t)} ${c}</span>`).join('');
  tagChips.querySelectorAll('.chip').forEach(ch => {
    ch.addEventListener('click', () => { const t = ch.dataset.tag; currentFilter.tag = currentFilter.tag === t ? null : t; selectedCardIndex = -1; renderFiltered(); renderTagChips(); });
    ch.addEventListener('contextmenu', e => { e.preventDefault(); showTagMenu(e, ch.dataset.tag); });
  });
}
function showTagMenu(ev, tag) {
  document.querySelector('.ctx-menu')?.remove();
  const m = document.createElement('div'); m.className = 'ctx-menu';
  m.innerHTML = `<div class="ctx-item" data-a="rename">重命名</div><div class="ctx-item danger" data-a="delete">删除标签</div>`;
  m.style.top = ev.clientY + 'px'; m.style.left = ev.clientX + 'px';
  document.body.appendChild(m);
  m.querySelector('[data-a="rename"]').addEventListener('click', async () => { m.remove(); const n = prompt(`重命名 #${tag}：`, tag); if (!n || n.trim() === tag) return; try { await invoke('rename_tag', { oldName: tag, newName: n.trim() }); if (currentFilter.tag === tag) currentFilter.tag = n.trim(); await loadIdeas(); showToast('已重命名'); } catch (e) { showToast('失败'); } });
  m.querySelector('[data-a="delete"]').addEventListener('click', async () => { m.remove(); try { await invoke('delete_tag', { tagName: tag }); if (currentFilter.tag === tag) currentFilter.tag = null; await loadIdeas(); showToast('已删除'); } catch (e) { showToast('失败'); } });
  setTimeout(() => { const cl = ev2 => { if (!m.contains(ev2.target)) { m.remove(); document.removeEventListener('click', cl); } }; document.addEventListener('click', cl); }, 0);
}

// ===== Edit =====
function startEdit(id) {
  if (editingId) return;
  const idea = allIdeas.find(i => i.id === id); if (!idea) return;
  const card = ideasList.querySelector(`[data-id="${id}"]`); if (!card) return;
  pendingImages = []; previewRow.innerHTML = '';
  card.classList.add('editing'); editingId = id;
  uiTags = [...(idea.tags || [])]; renderTagPills();
  cancelEditBtn.hidden = false; saveBtn.textContent = '更新';
  const bd = card.querySelector('.card-body'), orig = idea.content;
  const ta = document.createElement('textarea'); ta.className = 'inline-edit'; ta.value = orig; ta.rows = Math.max(2, orig.split('\n').length);
  bd.replaceWith(ta);
  const resize = () => { ta.style.height = 'auto'; ta.style.height = ta.scrollHeight + 'px'; };
  ta.addEventListener('input', resize); resize(); ta.focus(); ta.setSelectionRange(ta.value.length, ta.value.length);
  const foot = card.querySelector('.card-foot'); if (foot) foot.style.display = 'none';
  const bar = document.createElement('div'); bar.className = 'inline-edit-bar';
  bar.innerHTML = `<span class="inline-hint">⌘↵ 保存 · Esc 取消</span><button class="btn-cancel">取消</button><button class="btn-save">保存</button>`;
  card.appendChild(bar);
  const delImgs = [], imgStrip = document.createElement('div'); imgStrip.className = 'edit-images';
  let curImgs = [...(idea.images || [])];
  function renderEI() {
    imgStrip.innerHTML = curImgs.map((img, i) => `<div class="edit-image-item"><img data-s="${escapeHtml(img)}"><button class="edit-image-delete" data-i="${i}">&times;</button></div>`).join('');
    imgStrip.querySelectorAll('img[data-s]').forEach(el => loadImageInto(el, el.dataset.s));
    imgStrip.querySelectorAll('.edit-image-delete').forEach(b => b.addEventListener('click', () => { delImgs.push(curImgs[+b.dataset.i]); curImgs.splice(+b.dataset.i, 1); renderEI(); }));
  }
  if (curImgs.length) { card.insertBefore(imgStrip, bar); renderEI(); }
  const doCancel = () => { card.classList.remove('editing'); bar.remove(); imgStrip.remove(); if (foot) foot.style.display = ''; const r = document.createElement('div'); r.className = 'card-body'; try { r.innerHTML = highlightSearch(renderMarkdown(orig), currentFilter.search); } catch (_) { r.textContent = orig; } ta.replaceWith(r); editingId = null; uiTags = []; renderTagPills(); pendingImages = []; previewRow.innerHTML = ''; cancelEditBtn.hidden = true; saveBtn.textContent = '保存'; };
  const doSave = async () => { const nc = ta.value.trim(); if (!nc) { showToast('内容不能为空'); return; } const tags = [...new Set([...extractTags(nc), ...uiTags])]; try { for (const im of delImgs) await invoke('remove_idea_image', { id, imageName: im }); await invoke('update_idea', { id, content: nc, imageData: pendingImages[0] || null, tags, dueDate: null }); for (let i = 1; i < pendingImages.length; i++) await invoke('add_image', { id, imageData: pendingImages[i] }); showToast('已更新'); resetInputArea(); await loadIdeas(); } catch (e) { showToast('更新失败'); } };
  ta.addEventListener('keydown', e => { if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) { e.preventDefault(); doSave(); } if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); doCancel(); } });
  bar.querySelector('.btn-cancel').addEventListener('click', doCancel);
  bar.querySelector('.btn-save').addEventListener('click', doSave);
}

// ===== Window Drag =====
document.querySelectorAll('.capture-center, .browse-bar').forEach(el => {
  el.addEventListener('mousedown', e => { if (e.button !== 0 || e.target.closest('input,button,textarea,a,.icon-btn,.capture-box')) return; e.preventDefault(); getCurrentWindow().startDragging().catch(() => {}); });
});

// ===== Soft Delete =====
function softDelete(id) { if (deleteUndoTimer) { clearTimeout(deleteUndoTimer); executeDelete(deleteUndoId); } deleteUndoId = id; const c = ideasList.querySelector(`[data-id="${id}"]`); if (c) c.classList.add('deleting'); showUndoToast(id); deleteUndoTimer = setTimeout(() => { executeDelete(id); deleteUndoId = null; deleteUndoTimer = null; }, 2500); }
function executeDelete(id) { invoke('delete_idea', { id }).then(() => loadIdeas()).catch(() => showToast('删除失败')); }
function showUndoToast(id) { let t = document.getElementById('toast'); if (!t) { t = document.createElement('div'); t.id = 'toast'; document.body.appendChild(t); } t.innerHTML = '已删除 <span class="undo-link">撤销</span>'; t.style.opacity = '1'; t.querySelector('.undo-link').addEventListener('click', () => { if (deleteUndoTimer) { clearTimeout(deleteUndoTimer); deleteUndoTimer = null; deleteUndoId = null; } const c = ideasList.querySelector(`[data-id="${id}"]`); if (c) c.classList.remove('deleting'); showToast('已撤销'); }); clearTimeout(t._timer); t._timer = setTimeout(() => { t.style.opacity = '0'; }, 3000); }

// ===== Lightbox =====
function openLightbox(src) {
  document.querySelector('.lightbox')?.remove();
  const lb = document.createElement('div'); lb.className = 'lightbox';
  let scale = 1, px = 0, py = 0, drag = false, sx, sy, spx, spy;
  const img = document.createElement('img'); img.src = src; img.style.transform = `scale(1)`; img.style.transition = 'transform .15s'; img.style.cursor = 'grab';
  const w = document.createElement('div'); w.className = 'lightbox-content'; w.appendChild(img);
  const ct = document.createElement('div'); ct.className = 'lightbox-controls';
  ct.innerHTML = `<button class="lb-btn" id="zo">-</button><span class="lb-scale" id="zs">100%</span><button class="lb-btn" id="zi">+</button><button class="lb-btn" id="zr">1:1</button>`;
  lb.appendChild(w); lb.appendChild(ct); document.body.appendChild(lb);
  const sl = ct.querySelector('#zs');
  const upd = () => { img.style.transform = `translate(${px}px,${py}px) scale(${scale})`; sl.textContent = Math.round(scale * 100) + '%'; };
  const zm = s => { scale = Math.max(.2, Math.min(5, s)); if (scale <= 1) { px = 0; py = 0; } upd(); };
  w.addEventListener('wheel', e => { e.preventDefault(); zm(scale + (e.deltaY > 0 ? -.15 : .15)); }, { passive: false });
  ct.querySelector('#zi').addEventListener('click', e => { e.stopPropagation(); zm(scale + .25); });
  ct.querySelector('#zo').addEventListener('click', e => { e.stopPropagation(); zm(scale - .25); });
  ct.querySelector('#zr').addEventListener('click', e => { e.stopPropagation(); scale = 1; px = 0; py = 0; upd(); });
  img.addEventListener('mousedown', e => { if (scale <= 1) return; e.preventDefault(); e.stopPropagation(); drag = true; sx = e.clientX; sy = e.clientY; spx = px; spy = py; img.style.cursor = 'grabbing'; img.style.transition = 'none'; });
  const mm = e => { if (!drag) return; px = spx + e.clientX - sx; py = spy + e.clientY - sy; upd(); };
  const mu = () => { if (drag) { drag = false; img.style.cursor = scale > 1 ? 'grab' : 'default'; img.style.transition = 'transform .15s'; } };
  document.addEventListener('mousemove', mm); document.addEventListener('mouseup', mu);
  img.addEventListener('dblclick', e => { e.stopPropagation(); if (scale > 1) { scale = 1; px = 0; py = 0; } else scale = 2; upd(); });
  const close = () => { document.removeEventListener('mousemove', mm); document.removeEventListener('mouseup', mu); document.removeEventListener('keydown', esc); lb.remove(); };
  lb.addEventListener('click', e => { if (e.target === lb || e.target === w) close(); });
  const esc = e => { if (e.key === 'Escape') close(); };
  document.addEventListener('keydown', esc);
}

// ===== Helpers =====
function extractTags(t) { const m = t.match(/#[\w\u4e00-\u9fff]+/g); return m ? m.map(x => x.slice(1)) : []; }
function renderMarkdown(text) {
  const cs = []; let raw = text.replace(/`([^`]+)`/g, (_, c) => { cs.push(escapeHtml(c)); return `\x00C${cs.length - 1}\x00`; });
  let h = raw.split(/(\x00C\d+\x00)/).map(p => /^\x00C\d+\x00$/.test(p) ? p : escapeHtml(p)).join('');
  h = h.split('\n').map(l => { let m; if ((m = l.match(/^(\s*)- \[([ xX])\] (.*)$/))) { const ck = m[2].toLowerCase() === 'x'; return `<div class="${ck ? 'md-task checked' : 'md-task'}">${ck ? '☑' : '☐'} ${m[3]}</div>`; } if ((m = l.match(/^(\s*)- (.+)$/))) return `<div class="md-list-item">• ${m[2]}</div>`; if ((m = l.match(/^(#{2,4}) (.+)$/))) return `<div class="md-heading md-h${m[1].length}">${m[2]}</div>`; return l; }).join('\n');
  h = h.replace(/(https?:\/\/[^\s<\x00]+)/g, m => { let u = m, t = ''; while (/[.;:!?,]$/.test(u)) { t = u.slice(-1) + t; u = u.slice(0, -1); } if (/\)$/.test(u) && !u.includes('(')) { t = ')' + t; u = u.slice(0, -1); } return `<a href="${u}" target="_blank" rel="noopener">${u}</a>${t}`; });
  h = h.replace(/\*\*(.+?)\*\*/g, '<strong>$1</strong>');
  h = h.replace(/(?<!\*)\*([^*]+?)\*(?!\*)/g, '<em>$1</em>');
  h = h.replace(/~~(.+?)~~/g, '<del>$1</del>');
  h = h.replace(/\n/g, '<br>');
  h = h.replace(/\x00C(\d+)\x00/g, (_, i) => `<code>${cs[+i]}</code>`);
  return h;
}
function highlightSearch(html, q) { if (!q) return html; try { let e = q.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'); const r = new RegExp(`(${e})`, 'gi'); return html.split(/(<[^>]*>)/).map(p => p.startsWith('<') ? p : p.replace(r, '<mark>$1</mark>')).join(''); } catch (_) { return html; } }
function showToast(msg) { let t = document.getElementById('toast'); if (!t) { t = document.createElement('div'); t.id = 'toast'; document.body.appendChild(t); } t.textContent = msg; t.style.opacity = '1'; clearTimeout(t._timer); t._timer = setTimeout(() => { t.style.opacity = '0'; }, 2000); }
function escapeHtml(t) { const d = document.createElement('div'); d.textContent = t; return d.innerHTML; }
function parseDate(s) { if (!s) return new Date(); const p = s.split(/[- :]/); const y = +p[0], m = +p[1] - 1; if (isNaN(y) || isNaN(m)) return new Date(); return new Date(y, m, +p[2] || 1, +p[3] || 0, +p[4] || 0, +p[5] || 0); }
function formatRelativeTime(s) { const n = new Date(), d = parseDate(s), ds = Math.floor((n - d) / 1000), dm = Math.floor(ds / 60), dh = Math.floor(dm / 60), dd = Math.floor(dh / 24); if (ds < 60) return '刚刚'; if (dm < 60) return dm + '分钟前'; if (dh < 24) return dh + '小时前'; if (dd < 7) return dd + '天前'; if (dd < 30) return Math.floor(dd / 7) + '周前'; if (dd < 365) return Math.floor(dd / 30) + '个月前'; return Math.floor(dd / 365) + '年前'; }
