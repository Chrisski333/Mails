'use strict';
/**
 * Mails renderer (user interface).
 *
 * Runs in a sandboxed browser context without Node.js. All mail operations go
 * through `window.mails`, the API published by bridge.js.
 * Translations come from `window.I18N` (src/shared/i18n.js), icons from
 * `window.icon` (icons.js).
 *
 * Security notes:
 *  - Every piece of text coming from a mail server is inserted with
 *    `textContent` or escaped with `esc()` - never as raw HTML.
 *  - HTML message bodies are sanitised with DOMPurify and rendered in an
 *    iframe without script permission and with a restrictive CSP that blocks
 *    remote content (tracking pixels) unless the user allows it.
 */

const api = window.mails;

/** Translation function; replaced in applyLanguage(). */
let t = window.I18N.translator('en');

/** Central UI state. */
const state = {
  info: null,          // app info incl. provider presets and system locale
  settings: null,
  accounts: [],
  folders: {},         // accountId -> folder list
  /**
   * Currently shown mailbox:
   *  { type: 'folder', accountId, folder, role, name }  or
   *  { type: 'unified', groupId, name, accountIds }  (inbox of a group / of all accounts)
   */
  current: null,
  messages: [],        // summaries, each tagged with accountId and folder
  total: 0,
  page: 0,
  query: '',
  selected: null,      // full message currently displayed (+ summary)
  rows: [],            // list rows: conversations or single messages
  sel: new Set(),      // keys of the selected rows (multi-selection)
  anchor: null,        // row index where a Shift selection starts
  dragMessages: null,  // messages being dragged onto a folder
  scheduled: [],       // "send later" and snoozed messages
  remoteAllowed: false,
  update: null,        // latest update status event from the core
  opening: null,       // promise of the message being opened (context menu)
  offline: new Set(),  // accounts currently without connection (cache in use)
  searchAll: false     // search all folders (local full-text index) instead of the current one
};

/* ------------------------------------------------------------------ */
/* Small helpers                                                       */
/* ------------------------------------------------------------------ */

const $ = (sel, root = document) => root.querySelector(sel);

/** Escape text for safe use inside HTML templates. */
function esc(s) {
  return String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

/** Format an address object as "Name <address>". */
const fmtAddr = (a) => (a?.name ? `${a.name} <${a.address}>` : a?.address || '');
const fmtAddrs = (list) => (list || []).map(fmtAddr).join(', ');

/** Short, locale-aware date: time for today, otherwise the date. */
function fmtDate(iso) {
  const d = new Date(iso);
  return d.toDateString() === new Date().toDateString()
    ? d.toLocaleTimeString(document.documentElement.lang, { hour: '2-digit', minute: '2-digit' })
    : d.toLocaleDateString(document.documentElement.lang);
}
const fmtLong = (iso) => new Date(iso).toLocaleString(document.documentElement.lang);

const fmtSize = (n) => (n > 1048576 ? `${(n / 1048576).toFixed(1)} MB` : `${Math.max(1, Math.round(n / 1024))} KB`);

/** Display name of an account: its own name, falling back to the address. */
const accountLabel = (acc) => acc?.label || acc?.email || '';
const accountById = (id) => state.accounts.find((a) => a.id === id);

/**
 * Colours an account can have (folder icons in the sidebar, account name
 * in unified inboxes). Mid tones that are readable on light and dark
 * backgrounds; '' is the default (accent colour).
 */
const ACCOUNT_COLORS = [
  ['', 'colorDefault'], ['#e5484d', 'colorRed'], ['#f76b15', 'colorOrange'], ['#c99a06', 'colorYellow'],
  ['#30a46c', 'colorGreen'], ['#12a594', 'colorTeal'], ['#0090ff', 'colorBlue'], ['#8e4ec6', 'colorPurple'],
  ['#d6409f', 'colorPink'], ['#8b8d98', 'colorGray']
];
/** Colour of an account, or '' (only values of the palette are used). */
/**
 * Messages per load, chosen per account (see backends/paging.js in the
 * core; 50 for accounts created before the setting existed).
 */
const PAGE_SIZES = [25, 50, 100, 200, 'all'];
const pageSizeOf = (acc) => (PAGE_SIZES.includes(acc?.pageSize) ? acc.pageSize : 50);
const accountColor = (acc) => (ACCOUNT_COLORS.some(([c]) => c && c === acc?.color) ? acc.color : '');

/** Show a short notification at the bottom of the window. */
let toastTimer;
/**
 * @param {string} msg
 * @param {boolean} [isError]
 * @param {{label:string, run:Function}} [action] a button in the note (e.g. "Undo")
 */
function toast(msg, isError = false, action = null) {
  const el = $('#toast');
  el.textContent = msg;
  el.className = isError ? 'error' : '';
  if (action) {
    const b = document.createElement('button');
    b.className = 'toast-action';
    b.textContent = action.label;
    b.onclick = () => { el.classList.add('hidden'); action.run(); };
    el.append(b);
  }
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.add('hidden'), isError ? 6000 : action ? 8000 : 3000);
}

/**
 * Error codes from the core that have a translated, more helpful
 * explanation (see explain() in src-tauri/src/mail.rs).
 */
/**
 * Text to show for an error: the translated explanation if there is one
 * (I18N.errorText in src/shared/i18n.js, shared with the message windows).
 */
const errorText = (err) => window.I18N.errorText(t, err);

/** Run an async action and report errors as toast. */
async function guard(fn) {
  try { return await fn(); } catch (err) { toast(errorText(err), true); return undefined; }
}

/** Generate a random id (used for unified inboxes). */
const uid = () => (crypto.randomUUID ? crypto.randomUUID() : String(Date.now() + Math.random()));

/* ------------------------------------------------------------------ */
/* Language                                                            */
/* ------------------------------------------------------------------ */

/** Activate the configured language and translate all static texts. */
/* --- Display (3.1.1): text size, compact list, reading pane ---------- */

const FONT_SIZES = ['small', 'normal', 'large', 'larger'];
const READING_PANES = ['right', 'bottom', 'off'];

/**
 * Apply the display settings to the window: classes on <body> that the
 * style sheet uses (text size as zoom of the three panes, one-line list
 * rows, reading pane beside or below the list, or none).
 */
function applyDisplay() {
  const s = state.settings;
  const b = document.body;
  FONT_SIZES.forEach((f) => b.classList.toggle(`fs-${f}`, (s.fontSize || 'normal') === f));
  READING_PANES.forEach((p) => b.classList.toggle(`pane-${p}`, (s.readingPane || 'right') === p));
  b.classList.toggle('compact-list', !!s.compactList);
  applyPaneSizes();
}

/* --- Resizable panes ---------------------------------------------------- */

/** Default sizes (as in styles.css) and limits of the dragged sizes. */
const PANE_DEFAULTS = { side: 264, list: 360, listHeight: null };
const PANE_MIN = { side: 150, list: 220, listHeight: 100, reader: 280, readerHeight: 120 };

/** Put the stored sizes into the CSS variables of the window grid. */
function applyPaneSizes() {
  const p = state.settings.paneSizes || {};
  const app = $('#app');
  if (!app) return;
  app.style.setProperty('--side-w', `${p.side || PANE_DEFAULTS.side}px`);
  app.style.setProperty('--list-w', `${p.list || PANE_DEFAULTS.list}px`);
  if (p.listHeight) app.style.setProperty('--list-h', `${p.listHeight}px`);
  else app.style.removeProperty('--list-h');
}

/**
 * The handles between sidebar, list and reading pane: drag with the mouse
 * (or a finger), arrow keys move in steps of 16 px (Shift: 64), a
 * double-click or Home restores the default size. The new size is stored
 * when the drag ends.
 */
function initSplitters() {
  const rows = () => document.body.classList.contains('pane-bottom');
  // Which size a handle changes, and its allowed range in this window.
  const target = (el) => {
    const sizes = state.settings.paneSizes || {};
    const side = $('#sidebar').getBoundingClientRect().width;
    if (el.id === 'split-side') {
      const rest = rows() || document.body.classList.contains('pane-off') ? PANE_MIN.reader : PANE_MIN.list + PANE_MIN.reader;
      return { key: 'side', min: PANE_MIN.side, max: Math.max(PANE_MIN.side, Math.min(600, window.innerWidth - rest)), now: side, sizes };
    }
    if (rows()) {
      return { key: 'listHeight', min: PANE_MIN.listHeight, max: Math.max(PANE_MIN.listHeight, window.innerHeight - PANE_MIN.readerHeight),
        now: $('#list-pane').getBoundingClientRect().height, sizes };
    }
    return { key: 'list', min: PANE_MIN.list, max: Math.max(PANE_MIN.list, window.innerWidth - side - PANE_MIN.reader),
      now: $('#list-pane').getBoundingClientRect().width, sizes };
  };
  const set = (key, value) => {
    state.settings.paneSizes = { ...(state.settings.paneSizes || {}) };
    if (value == null) delete state.settings.paneSizes[key];
    else state.settings.paneSizes[key] = Math.round(value);
    applyPaneSizes();
  };
  const save = () => guard(() => api.saveSettings({ paneSizes: state.settings.paneSizes }).then((s) => { state.settings = s; }));
  const clamp = (v, t) => Math.min(t.max, Math.max(t.min, v));
  for (const el of document.querySelectorAll('.splitter')) {
    el.addEventListener('pointerdown', (e) => {
      if (e.button !== 0) return;
      e.preventDefault();
      const t0 = target(el);
      const startPos = t0.key === 'listHeight' ? e.clientY : e.clientX;
      el.setPointerCapture(e.pointerId);
      el.classList.add('dragging');
      document.body.classList.add('resizing');
      document.body.classList.toggle('rows', t0.key === 'listHeight');
      const move = (ev) => {
        const pos = t0.key === 'listHeight' ? ev.clientY : ev.clientX;
        set(t0.key, clamp(t0.now + pos - startPos, t0));
      };
      const up = () => {
        el.removeEventListener('pointermove', move);
        el.removeEventListener('pointerup', up);
        el.removeEventListener('pointercancel', up);
        el.classList.remove('dragging');
        document.body.classList.remove('resizing', 'rows');
        save();
      };
      el.addEventListener('pointermove', move);
      el.addEventListener('pointerup', up);
      el.addEventListener('pointercancel', up);
    });
    el.addEventListener('dblclick', () => { set(target(el).key, null); save(); });
    el.addEventListener('keydown', (e) => {
      const t0 = target(el);
      const back = t0.key === 'listHeight' ? 'ArrowUp' : 'ArrowLeft';
      const forth = t0.key === 'listHeight' ? 'ArrowDown' : 'ArrowRight';
      if (e.key === 'Home') { e.preventDefault(); set(t0.key, null); save(); return; }
      if (e.key !== back && e.key !== forth) return;
      e.preventDefault();
      const step = (e.shiftKey ? 64 : 16) * (e.key === back ? -1 : 1);
      set(t0.key, clamp(t0.now + step, t0));
      save();
    });
  }
}

/** Change display settings (menu View or the settings) and keep them. */
async function setDisplay(change) {
  const listChanged = ('compactList' in change && change.compactList !== !!state.settings.compactList) ||
    ('listPhotos' in change && change.listPhotos !== (state.settings.listPhotos !== false));
  Object.assign(state.settings, change);
  applyDisplay();
  if (listChanged) renderList();
  state.settings = await guard(() => api.saveSettings(change)) || state.settings;
}

function applyLanguage() {
  applyDisplay();
  const lang = window.I18N.resolveLanguage(state.settings.language, state.info.locale);
  t = window.I18N.translator(lang);
  document.documentElement.lang = lang;
  document.querySelectorAll('[data-i18n]').forEach((el) => { el.textContent = t(el.dataset.i18n); });
  document.querySelectorAll('[data-i18n-title]').forEach((el) => { el.title = t(el.dataset.i18nTitle); });
  document.querySelectorAll('[data-i18n-ph]').forEach((el) => { el.placeholder = t(el.dataset.i18nPh); });
  if (state.current) $('#folder-title').textContent = state.current.name;
  // Labels of the toolbar of the reading pane are built by toolbar.js.
  ReaderToolbar.render();
}

/** Insert the icons into all elements marked with data-icon. */
function applyIcons() {
  document.querySelectorAll('[data-icon]').forEach((el) => { el.innerHTML = icon(el.dataset.icon); });
}

/** Translated display name of a folder: special folders use the UI language. */
const TRANSLATED_ROLES = { inbox: 'inbox', sent: 'sent', drafts: 'drafts', trash: 'trash', junk: 'junk', archive: 'archive', flagged: 'flagged', all: 'allMail', snoozed: 'snoozedFolder' };
const folderName = (f) => (TRANSLATED_ROLES[f.role] ? t(TRANSLATED_ROLES[f.role]) : f.name);

/** Translated label of an account type preset. */
function providerLabel(key, p) {
  return { imap: t('imapOther'), pop3: t('popOther'), jmap: t('jmapOther'), exchangeServer: t('exchangeServer') }[key] || p.label;
}

/* ------------------------------------------------------------------ */
/* Sidebar: group switcher, unified inbox, accounts and folders        */
/* ------------------------------------------------------------------ */

const ROLE_ICONS = { inbox: 'inbox', sent: 'sent', drafts: 'drafts', trash: 'trash', junk: 'junk', archive: 'archive', flagged: 'flag', all: 'all', snoozed: 'clock', folder: 'folder' };
const ROLE_ORDER = ['inbox', 'drafts', 'sent', 'snoozed', 'flagged', 'archive', 'junk', 'trash', 'all', 'folder'];

/**
 * Folders of an account in display order: special folders first, then the
 * user's folders as a tree (IMAP: sorted by path so subfolders follow their
 * parent; Graph and Gmail already deliver them in tree order).
 */
function sortedFolders(accountId) {
  return orderedFolderTree(accountId).map((x) => x.f);
}

/** The standard order (before the user's own order is applied). */
function standardFolders(accountId) {
  const list = (state.folders[accountId] || []).map((f, i) => ({ f, i }));
  const special = list.filter((x) => x.f.role !== 'folder')
    .sort((a, b) => ROLE_ORDER.indexOf(a.f.role) - ROLE_ORDER.indexOf(b.f.role) || a.i - b.i);
  const own = list.filter((x) => x.f.role === 'folder')
    .sort((a, b) => (a.f.delimiter && b.f.delimiter ? a.f.path.localeCompare(b.f.path) : a.i - b.i));
  return [...special, ...own].map((x) => x.f);
}

/**
 * Folders in the order the user chose by dragging (settings.folderOrder:
 * { accountId: [path, ...] }), each with `parent` (path of the parent
 * folder, '' at the top). Folders are only moved among their siblings:
 * subfolders always stay below their parent. Folders the stored order
 * does not know (new ones) keep their standard place after the known ones.
 * @returns {Array<{f: object, parent: string}>} in display order
 */
function orderedFolderTree(accountId) {
  const standard = standardFolders(accountId);
  // Parents from the standard order: the nearest own folder above with
  // one level less (special folders are always at the top level).
  const stack = [];
  const nodes = standard.map((f) => {
    const depth = f.role === 'folder' ? f.depth || 0 : 0;
    let parent = '';
    if (f.role === 'folder') {
      while (stack.length && stack[stack.length - 1].depth >= depth) stack.pop();
      parent = stack.length ? stack[stack.length - 1].f.path : '';
      stack.push({ f, depth });
    }
    return { f, parent, kids: [] };
  });
  const byPath = new Map(nodes.map((n) => [n.f.path, n]));
  const top = [];
  for (const n of nodes) (n.parent && byPath.has(n.parent) ? byPath.get(n.parent).kids : top).push(n);
  const order = state.settings.folderOrder?.[accountId] || [];
  const rank = (n, i) => { const at = order.indexOf(n.f.path); return at < 0 ? 100000 + i : at; };
  const out = [];
  const walk = (list) => {
    list.map((n, i) => ({ n, r: rank(n, i) })).sort((a, b) => a.r - b.r).forEach(({ n }) => {
      out.push({ f: n.f, parent: n.parent });
      walk(n.kids);
    });
  };
  walk(top);
  return out;
}

/**
 * Move a folder before or after a sibling and store the new order of the
 * account (all paths in display order).
 */
async function moveFolder(accountId, movedPath, targetPath, after) {
  const tree = orderedFolderTree(accountId);
  const parentOf = new Map(tree.map((x) => [x.f.path, x.parent]));
  if (parentOf.get(movedPath) !== parentOf.get(targetPath)) return;
  // New order of the siblings, then the whole list again with it.
  const siblings = tree.filter((x) => x.parent === parentOf.get(movedPath)).map((x) => x.f.path);
  const placed = placeKey(siblings, movedPath, targetPath, after);
  const folderOrder = { ...(state.settings.folderOrder || {}), [accountId]: siblingsFirst(tree, placed, parentOf.get(movedPath)) };
  state.settings.folderOrder = folderOrder;
  renderSidebar();
  state.settings = await guard(() => api.saveSettings({ folderOrder })) || state.settings;
}

/** All paths of a tree in display order, with one sibling group reordered. */
function siblingsFirst(tree, placedSiblings, parent) {
  const kids = new Map();
  for (const x of tree) {
    if (!kids.has(x.parent)) kids.set(x.parent, []);
    kids.get(x.parent).push(x.f.path);
  }
  kids.set(parent, placedSiblings);
  const out = [];
  const walk = (p) => (kids.get(p) || []).forEach((path) => { out.push(path); walk(path); });
  walk('');
  return out;
}

/** "Move up" / "Move down" for a folder (its context menu). */
function folderMoveItems(accountId, path) {
  const tree = orderedFolderTree(accountId);
  const parent = tree.find((x) => x.f.path === path)?.parent ?? '';
  const siblings = tree.filter((x) => x.parent === parent).map((x) => x.f.path);
  const i = siblings.indexOf(path);
  return [
    { icon: 'arrowUp', label: t('moveUp'), disabled: i <= 0, action: () => moveFolder(accountId, path, siblings[i - 1], false) },
    { icon: 'arrowDown', label: t('moveDown'), disabled: i < 0 || i >= siblings.length - 1, action: () => moveFolder(accountId, path, siblings[i + 1], true) }
  ];
}

/**
 * Fast start: fill the sidebar with the folder lists of the local cache
 * (the server is asked right afterwards). Returns false when nothing is
 * cached yet, e.g. on the first start.
 */
async function primeFromCache() {
  state.accounts = await api.listAccounts();
  let any = false;
  await Promise.all(state.accounts.map(async (a) => {
    const folders = needsSecret(a) ? null : await api.cachedFolders(a.id).catch(() => null);
    if (folders) any = true;
    state.folders[a.id] = folders || [];
  }));
  return any;
}

/** Load folders for all accounts and redraw the sidebar. */
async function loadSidebar() {
  state.accounts = await api.listAccounts();
  await Promise.all(state.accounts.map(async (a) => {
    // Accounts restored from a backup have no password/sign-in yet.
    if (needsSecret(a)) { state.folders[a.id] = []; return; }
    state.folders[a.id] = await api.folders(a.id).catch((e) => { toast(`${accountLabel(a)}: ${errorText(e)}`, true); return []; });
  }));
  renderGroupSwitch();
  renderSidebar();
  for (const a of state.accounts) if (a.offlineFolders?.length) loadOfflineStatus(a.id);
}

/* --- Folders kept offline (point 28) ---------------------------------- */

/** State of the offline folders: accountId -> { folder: { count, cached, bytes, state, done, total } }. */
const offlineStatus = {};

/** The small download mark behind the name of a folder kept offline. */
function offlinePin(accountId, path) {
  const el = document.createElement('span');
  el.className = 'offline-pin';
  el.dataset.acc = accountId;
  el.dataset.path = path;
  el.innerHTML = icon('download');
  updateOfflinePin(el);
  return el;
}

/** Tooltip and look of a mark: downloading, complete, waiting for a connection. */
function updateOfflinePin(el) {
  const st = offlineStatus[el.dataset.acc]?.[el.dataset.path];
  const running = st?.state === 'running';
  el.classList.toggle('busy', running);
  el.classList.toggle('warn', !!st && (st.state === 'error' || st.cacheOff));
  let text = t('offlineKept');
  if (st?.cacheOff) text = t('errCacheOff');
  else if (running) text = st.total ? t('offlineSyncing', { done: st.done, total: st.total }) : t('offlineListing');
  else if (st?.state === 'offline') text = t('offlineWaiting');
  else if (st?.state === 'error') text = t('offlineError');
  else if (st) text = t('offlineReady', { cached: st.cached, count: st.count, size: fmtSize(st.bytes || 0) });
  el.title = text;
  el.setAttribute('aria-label', text);
}

async function loadOfflineStatus(accountId) {
  offlineStatus[accountId] = await api.offlineStatus(accountId).catch(() => ({})) || {};
  document.querySelectorAll('.offline-pin').forEach(updateOfflinePin);
}

/** Progress from the background process. */
function onOfflineProgress(p) {
  const all = offlineStatus[p.accountId] || (offlineStatus[p.accountId] = {});
  all[p.folder] = { ...all[p.folder], ...p };
  if (p.state === 'running') document.querySelectorAll('.offline-pin').forEach(updateOfflinePin);
  else loadOfflineStatus(p.accountId);
}

/** Keep a folder completely available offline, or stop doing so. */
async function setOfflineFolder(acc, f, on) {
  const list = await guard(() => api.setOfflineFolder(acc.id, f.path, on));
  if (!list) return;
  acc.offlineFolders = list;
  const stored = state.accounts.find((a) => a.id === acc.id);
  if (stored) stored.offlineFolders = list;
  toast(t(on ? 'offlineOn' : 'offlineOff', { name: folderName(f) }));
  renderSidebar();
  loadOfflineStatus(acc.id);
}

/** Restored from a backup, still without password or sign-in. */
const needsSecret = (a) => !!a.restored && !a.hasSecret;

/* --- Groups ----------------------------------------------------------- */

/** All groups defined by the user, in their order. */
const groups = () => state.settings.groups || [];
const groupById = (id) => groups().find((g) => g.id === id);

/** Currently selected group id ('all' = all accounts). */
function activeGroup() {
  const id = state.settings.activeGroup;
  return id && id !== 'all' && groupById(id) ? id : 'all';
}

/** Accounts shown for a group ('all' = every account). */
function accountsOf(groupId) {
  return groupId === 'all' ? state.accounts : state.accounts.filter((a) => a.groupId === groupId);
}

/** Fill the group switcher at the top of the sidebar. */
function renderGroupSwitch() {
  const sel = $('#group-select');
  sel.innerHTML = `<option value="all">${esc(t('allAccounts'))}</option>` +
    groups().map((g) => `<option value="${esc(g.id)}">${esc(g.name)}</option>`).join('');
  sel.value = activeGroup();
}

/**
 * A unified inbox only makes sense when it combines at least two accounts:
 * for a group with a single account it would just repeat that account's
 * inbox, so it is not offered then (the same applies to "All accounts").
 */
const hasUnified = (groupId) => accountsOf(groupId).length >= 2;

/** Switch the sidebar to another group and show its start mailbox. */
async function switchGroup(groupId) {
  state.settings = await guard(() => api.saveSettings({ activeGroup: groupId })) || state.settings;
  renderGroupSwitch();
  await openGroupStart(activeGroup());
}

/**
 * Show the start mailbox of a group: its unified inbox if it has two or more
 * accounts, otherwise the inbox of its only account, or nothing for an empty
 * group.
 */
async function openGroupStart(groupId) {
  const members = accountsOf(groupId);
  if (hasUnified(groupId)) return openUnified(groupId);
  const inbox = members[0] && inboxOf(members[0].id);
  if (inbox) return openFolder(members[0].id, inbox);
  // Empty group (or an account whose folders could not be loaded)
  state.current = null;
  state.messages = [];
  state.total = 0;
  state.selected = null;
  $('#folder-title').textContent = groupId === 'all' ? t('welcome') : groupById(groupId)?.name || t('welcome');
  renderSidebar();
  renderList();
  renderMessage();
  return undefined;
}

/* --- Sidebar rendering ----------------------------------------------- */

/** The inbox folder of an account, if known. */
const inboxOf = (accountId) => state.folders[accountId]?.find((f) => f.role === 'inbox');

/** Create a section header with an optional action button. */
function sectionHead(text, actionIcon, actionTitle, onAction) {
  const head = document.createElement('div');
  head.className = 'section-name';
  head.innerHTML = `<span>${esc(text)}</span>`;
  if (actionIcon) {
    const b = document.createElement('button');
    b.className = 'section-action';
    b.title = actionTitle;
    b.innerHTML = icon(actionIcon);
    b.onclick = onAction;
    head.append(b);
  }
  return head;
}

/**
 * Create a clickable sidebar entry. `twisty` ('open' or 'closed') adds the
 * small arrow of a folder with subfolders; a click on it calls onToggle.
 */
function sidebarItem({ iconName, text, badge, active, depth, onClick, twisty, onToggle }) {
  const el = document.createElement('div');
  el.className = 'folder' + (active ? ' active' : '');
  if (depth) el.style.paddingLeft = `${12 + depth * 16}px`;
  // The arrow sits in the indentation, so folder names stay aligned.
  el.style.setProperty('--twisty-left', `${(depth || 0) * 16 - 2}px`);
  el.innerHTML = `<span class="folder-label">${twisty ? `<button class="twisty${twisty === 'open' ? ' open' : ''}" title="${esc(t(twisty === 'open' ? 'collapse' : 'expand'))}">${icon('chevron')}</button>` : ''}${icon(iconName)}<span>${esc(text)}</span></span>` +
    (badge ? `<span class="badge">${badge}</span>` : '');
  el.onclick = onClick;
  if (twisty) $('.twisty', el).onclick = (e) => { e.stopPropagation(); onToggle(); };
  return el;
}

/**
 * A section header that can be collapsed (mailboxes, tags): an arrow in
 * front, and a click on the name collapses or expands the section too.
 * `key` is stored in settings.collapsed. Returns { head, collapsed }.
 */
function collapsibleHead(text, key, actionIcon, actionTitle, onAction) {
  const collapsed = collapsedKeys().has(key);
  const head = sectionHead(text, actionIcon, actionTitle, onAction);
  head.classList.add('collapsible');
  head.classList.toggle('collapsed', collapsed);
  head.dataset.key = key;
  const twisty = document.createElement('button');
  twisty.className = 'twisty' + (collapsed ? '' : ' open');
  twisty.title = t(collapsed ? 'expand' : 'collapse');
  twisty.innerHTML = icon('chevron');
  twisty.onclick = (e) => { e.stopPropagation(); toggleCollapsed(key); };
  head.prepend(twisty);
  head.querySelector('span').onclick = () => toggleCollapsed(key);
  return { head, collapsed };
}

/* --- Collapsing accounts and folders (like Thunderbird) --------------- */

/** Keys of collapsed sidebar entries (stored in the settings). */
const collapsedKeys = () => new Set(state.settings.collapsed || []);
const accountKey = (accountId) => `a:${accountId}`;
const folderKey = (accountId, path) => `f:${accountId}:${path}`;

/** Collapse or expand an account or folder and remember it. */
async function toggleCollapsed(key) {
  const keys = collapsedKeys();
  if (keys.has(key)) keys.delete(key); else keys.add(key);
  state.settings.collapsed = [...keys];
  renderSidebar();
  state.settings = await guard(() => api.saveSettings({ collapsed: [...keys] })) || state.settings;
}

/**
 * Folders of an account as shown in the sidebar: each with `children`
 * (does it have subfolders?) and `hidden` (inside a collapsed folder).
 * Subfolders follow their parent with a greater depth (sortedFolders()).
 */
function folderTree(accountId) {
  const list = orderedFolderTree(accountId).map(({ f, parent }) => ({ f, parent, depth: f.role === 'folder' ? f.depth || 0 : 0 }));
  const keys = collapsedKeys();
  let hideBelow = Infinity;
  list.forEach((x, i) => {
    const next = list[i + 1];
    x.children = x.f.role === 'folder' && !!next && next.f.role === 'folder' && next.depth > x.depth;
    if (x.depth <= hideBelow) hideBelow = Infinity;
    x.hidden = x.depth > hideBelow;
    x.collapsed = x.children && keys.has(folderKey(accountId, x.f.path));
    if (!x.hidden && x.collapsed) hideBelow = x.depth;
    // A collapsed folder shows the unread messages of its subfolders too.
    x.unseen = x.f.unseen || 0;
    if (x.collapsed) {
      for (let j = i + 1; j < list.length && list[j].depth > x.depth; j++) x.unseen += list[j].f.unseen || 0;
    }
  });
  return list;
}

/* --- Configurable sidebar (3.1.0) ------------------------------------ */

/*
 * The sidebar is made of blocks: the section "Mailboxes", the section
 * "Tags" and one block per account. All of them can be dragged to another
 * place by their header, the entries of "Mailboxes" and the tags inside
 * their section. The orders are kept in the settings:
 *   sidebarOrder  ['mailboxes', 'tags', 'a:<accountId>', ...]
 *   mailboxOrder  ['unified', 'smart:unread', 'saved:<id>', 'scheduled', ...]
 * The accounts keep their own order (accounts:reorder) as well: it is used
 * by the unified inbox and the account lists, and the account places in
 * sidebarOrder are always filled in that order.
 */

/** What is being dragged in the sidebar: { kind: 'block'|'box'|'tag', key }. */
let sidebarDrag = null;

/** Remove all drop marks of the sidebar. */
function clearSidebarMarks() {
  $('#accounts').querySelectorAll('.drop-before, .drop-after, .dragging')
    .forEach((el) => el.classList.remove('drop-before', 'drop-after', 'dragging'));
}

/**
 * Order the sidebar blocks (keys) as stored. Keys the stored order does not
 * know are added: the sections in front, accounts at the end. The places of
 * the accounts are then filled with the accounts in their own order.
 * @param {string[]} keys the blocks shown now
 * @returns {string[]}
 */
function orderedBlocks(keys) {
  const shown = new Set(keys);
  const stored = (state.settings.sidebarOrder || []).filter((k) => shown.has(k));
  const missing = keys.filter((k) => !stored.includes(k));
  const order = [...missing.filter((k) => !k.startsWith('a:')), ...stored, ...missing.filter((k) => k.startsWith('a:'))];
  const accounts = keys.filter((k) => k.startsWith('a:')); // already in account order
  let next = 0;
  return order.map((k) => (k.startsWith('a:') ? accounts[next++] : k));
}

/**
 * Merge a new order of the shown keys into a stored order that may also
 * contain keys not shown now (accounts of other groups, a hidden section):
 * those keep their places.
 */
function mergeOrder(stored, shownOrder) {
  const shown = new Set(shownOrder);
  let next = 0;
  const merged = (stored || []).map((k) => (shown.has(k) ? shownOrder[next++] : k));
  return [...merged, ...shownOrder.slice(next)];
}

/** Put `moved` before or after `target` in a list of keys. */
function placeKey(list, moved, target, after) {
  const out = list.filter((k) => k !== moved);
  const at = out.indexOf(target);
  if (at < 0) return list;
  out.splice(after ? at + 1 : at, 0, moved);
  return out;
}

/**
 * Make an element a drop place for one kind of dragged thing: the
 * top part (the upper half, at most the header) means before, the rest after.
 * `onDrop(movedKey, targetKey, after)` stores the new order.
 */
function dropPlace(el, kind, key, onDrop) {
  el.addEventListener('dragover', (e) => {
    if (sidebarDrag?.kind !== kind || sidebarDrag.key === key) return;
    e.preventDefault();
    e.stopPropagation();
    e.dataTransfer.dropEffect = 'move';
    // Small entries: upper or lower half. Tall blocks (an account with its
    // folders): only the top (the header) means "before", everything
    // below "after" - the lower half may be out of view.
    const r = el.getBoundingClientRect();
    const after = e.clientY > r.top + Math.min(r.height / 2, 14);
    $('#accounts').querySelectorAll('.drop-before, .drop-after').forEach((x) => x.classList.remove('drop-before', 'drop-after'));
    el.classList.add(after ? 'drop-after' : 'drop-before');
  });
  el.addEventListener('dragleave', (e) => {
    if (!el.contains(e.relatedTarget)) el.classList.remove('drop-before', 'drop-after');
  });
  el.addEventListener('drop', async (e) => {
    if (sidebarDrag?.kind !== kind) return;
    e.preventDefault();
    e.stopPropagation();
    const after = el.classList.contains('drop-after');
    const moved = sidebarDrag.key;
    sidebarDrag = null;
    clearSidebarMarks();
    if (moved !== key) await onDrop(moved, key, after);
  });
}

/** Let an element be dragged as `kind`/`key` (its handle starts the drag). */
function dragSource(handle, el, kind, key, label) {
  handle.draggable = true;
  handle.classList.add('drag-handle');
  handle.addEventListener('dragstart', (e) => {
    e.stopPropagation();
    sidebarDrag = { kind, key };
    e.dataTransfer.effectAllowed = 'move';
    e.dataTransfer.setData('text/plain', label || key);
    el.classList.add('dragging');
  });
  handle.addEventListener('dragend', () => { sidebarDrag = null; clearSidebarMarks(); });
}

/** Move a sidebar block (section or account) before or after another one. */
async function moveBlock(movedKey, targetKey, after) {
  const shown = [...$('#accounts').querySelectorAll(':scope > .sidebar-block')].map((b) => b.dataset.key);
  const order = placeKey(shown, movedKey, targetKey, after);
  const sidebarOrder = mergeOrder(state.settings.sidebarOrder || [], order);
  state.settings.sidebarOrder = sidebarOrder;
  // An account changed its place among the accounts: their own order follows.
  const shownAccounts = order.filter((k) => k.startsWith('a:')).map((k) => k.slice(2));
  const before = shown.filter((k) => k.startsWith('a:')).map((k) => k.slice(2));
  let accountOrder = null;
  if (shownAccounts.join() !== before.join()) {
    accountOrder = mergeOrder(state.accounts.map((a) => a.id), shownAccounts);
    state.accounts.sort((a, b) => accountOrder.indexOf(a.id) - accountOrder.indexOf(b.id));
  }
  renderSidebar();
  state.settings = await guard(() => api.saveSettings({ sidebarOrder })) || state.settings;
  if (accountOrder) {
    await guard(() => api.reorderAccounts(accountOrder));
    // The unified inbox lists accounts in this order as well.
    if (state.current?.type === 'unified') state.current.accountIds = accountsOf(state.current.groupId).map((a) => a.id);
  }
}

/** "Move up" / "Move down" for a block, from its context menu. */
function blockMoveItems(key) {
  const shown = [...$('#accounts').querySelectorAll(':scope > .sidebar-block')].map((b) => b.dataset.key);
  const i = shown.indexOf(key);
  return [
    { icon: 'arrowUp', label: t('moveUp'), disabled: i <= 0, action: () => moveBlock(key, shown[i - 1], false) },
    { icon: 'arrowDown', label: t('moveDown'), disabled: i < 0 || i >= shown.length - 1, action: () => moveBlock(key, shown[i + 1], true) }
  ];
}

/** A block of the sidebar: a <div> with its key, to be filled by the caller. */
function sidebarBlock(key, className = '') {
  const block = document.createElement('div');
  block.className = `sidebar-block ${className}`.trim();
  block.dataset.key = key;
  dropPlace(block, 'block', key, moveBlock);
  return block;
}

/**
 * The section "Mailboxes": scheduled messages, the unified inbox, the
 * smart mailboxes and the saved searches, in the order the user chose.
 * Returns null when there is nothing to show.
 */
function mailboxesBlock(groupId, members) {
  const items = mailboxEntries(groupId, members);
  if (!items.length) return null;
  const block = sidebarBlock('mailboxes', 'section-block');
  const { head, collapsed } = collapsibleHead(t('mailboxes'), 'mailboxes');
  // Collapsed: the unread messages of the unified inbox next to the name.
  const unread = hasUnified(groupId) ? members.reduce((n, a) => n + (inboxOf(a.id)?.unseen || 0), 0) : 0;
  if (collapsed && unread) {
    const b = document.createElement('span');
    b.className = 'badge';
    b.textContent = unread;
    head.append(b);
  }
  head.title = t('dragToReorder');
  head.addEventListener('contextmenu', (e) => contextMenu(e, blockMoveItems('mailboxes')));
  dragSource(head, block, 'block', 'mailboxes', t('mailboxes'));
  block.append(head);
  if (collapsed) return block;
  const order = state.settings.mailboxOrder || [];
  const rank = (key, i) => { const at = order.indexOf(key); return at < 0 ? 10000 + i : at; };
  items.map((x, i) => ({ ...x, rank: rank(x.key, i) })).sort((a, b) => a.rank - b.rank).forEach((x, i, list) => {
    const el = x.el;
    el.dataset.key = x.key;
    el.classList.add('box-item');
    el.title = t('dragToReorder');
    dragSource(el, el, 'box', x.key, el.textContent.trim());
    dropPlace(el, 'box', x.key, moveMailbox);
    // Context menu: the entry's own commands, then moving it.
    el.addEventListener('contextmenu', (e) => contextMenu(e, [...x.menu, ...(x.menu.length ? ['-'] : []),
      { icon: 'arrowUp', label: t('moveUp'), disabled: i === 0, action: () => moveMailbox(x.key, list[i - 1].key, false) },
      { icon: 'arrowDown', label: t('moveDown'), disabled: i === list.length - 1, action: () => moveMailbox(x.key, list[i + 1].key, true) }]));
    block.append(el);
  });
  return block;
}

/**
 * The entries of "Mailboxes" in their standard order: { key, el, menu }.
 * `menu` holds the entry's own context menu items.
 */
function mailboxEntries(groupId, members) {
  const out = [];
  if (state.scheduled.length) {
    out.push({ key: 'scheduled', menu: [], el: sidebarItem({ iconName: 'clock', text: t('scheduled'), badge: state.scheduled.length, onClick: openScheduledDialog }) });
  }
  const inWindow = (view) => ({ icon: 'window', label: t('openInNewWindow'), action: () => guard(() => api.openMainWindow(view)) });
  if (hasUnified(groupId)) {
    out.push({
      key: 'unified',
      menu: [inWindow({ type: 'unified', groupId })],
      el: sidebarItem({
        iconName: 'unified',
        text: groupId === 'all' ? t('allInboxes') : t('unifiedInbox'),
        badge: members.reduce((n, a) => n + (inboxOf(a.id)?.unseen || 0), 0),
        active: state.current?.type === 'unified' && state.current.groupId === groupId,
        onClick: () => openUnified(groupId)
      })
    });
  }
  // Smart mailboxes and saved searches (over the accounts of the group).
  if (smartOn()) {
    for (const [kind, iconName, label] of SMART_BOXES) {
      out.push({
        key: `smart:${kind}`,
        menu: [inWindow({ type: 'smart', kind })],
        el: sidebarItem({ iconName, text: t(label), active: state.current?.type === 'smart' && state.current.kind === kind, onClick: () => openSmart(kind) })
      });
    }
    for (const s of state.settings.savedSearches || []) {
      out.push({
        key: `saved:${s.id}`,
        menu: [
          { icon: 'edit', label: t('rename'), action: () => renameSavedSearch(s) },
          { icon: 'trash', label: t('deleteSavedSearch'), danger: true, action: () => deleteSavedSearch(s) }
        ],
        el: sidebarItem({ iconName: 'savedSearch', text: s.name, active: state.current?.type === 'saved' && state.current.id === s.id, onClick: () => openSaved(s) })
      });
    }
  }
  return out;
}

/** Put an entry of "Mailboxes" before or after another one and store it. */
async function moveMailbox(movedKey, targetKey, after) {
  const shown = [...$('#accounts').querySelectorAll('.box-item')].map((el) => el.dataset.key);
  const mailboxOrder = mergeOrder(state.settings.mailboxOrder || [], placeKey(shown, movedKey, targetKey, after));
  state.settings.mailboxOrder = mailboxOrder;
  renderSidebar();
  state.settings = await guard(() => api.saveSettings({ mailboxOrder })) || state.settings;
}

/**
 * The section "Tags": every tag is a mailbox of the messages carrying it
 * (from the cache, like the smart mailboxes). The section can be collapsed
 * and moved as a whole; the tags inside can be put into another order by
 * dragging them (or "Move up"/"Move down" in their context menu). The
 * order is that of settings.tags, so the keys 1-9 follow it.
 */
function tagsBlock() {
  const tags = allTags();
  if (!tags.length) return null;
  const block = sidebarBlock('tags', 'section-block');
  const { head, collapsed } = collapsibleHead(t('tags'), 'tags', 'edit', t('manageTags'), openTagsDialog);
  head.title = t('dragToReorder');
  head.addEventListener('contextmenu', (e) => contextMenu(e, [...blockMoveItems('tags'), '-',
    { icon: 'edit', label: t('manageTags'), action: openTagsDialog }]));
  dragSource(head, block, 'block', 'tags', t('tags'));
  block.append(head);
  if (collapsed) return block;
  tags.forEach((tag, i) => {
    const item = sidebarItem({
      iconName: 'tag', text: tagName(tag),
      active: state.current?.type === 'smart' && state.current.kind === 'tag' && state.current.tagId === tag.id,
      onClick: () => openTagBox(tag)
    });
    item.classList.add('tag-item');
    item.dataset.id = tag.id;
    item.dataset.color = tag.color;
    item.style.setProperty('--tag-color', tag.color);
    item.title = t('dragToReorder');
    dragSource(item, item, 'tag', tag.id, tagName(tag));
    dropPlace(item, 'tag', tag.id, moveTag);
    item.addEventListener('contextmenu', (e) => contextMenu(e, [
      { icon: 'window', label: t('openInNewWindow'), action: () => guard(() => api.openMainWindow({ type: 'smart', kind: 'tag', tagId: tag.id })) },
      '-',
      { icon: 'arrowUp', label: t('moveUp'), disabled: i === 0, action: () => moveTag(tag.id, tags[i - 1].id, false) },
      { icon: 'arrowDown', label: t('moveDown'), disabled: i === tags.length - 1, action: () => moveTag(tag.id, tags[i + 1].id, true) },
      '-',
      { icon: 'edit', label: t('manageTags'), action: openTagsDialog }
    ]));
    block.append(item);
  });
  return block;
}

/** Put a tag before or after another one and store the new order. */
async function moveTag(movedId, targetId, after) {
  const list = [...(state.settings.tags || [])];
  const from = list.findIndex((x) => x.id === movedId);
  if (from < 0 || movedId === targetId) return;
  const [moved] = list.splice(from, 1);
  const to = list.findIndex((x) => x.id === targetId);
  if (to < 0) return;
  list.splice(after ? to + 1 : to, 0, moved);
  state.settings.tags = list;
  renderSidebar();
  refreshTagViews();
  state.settings = await guard(() => api.saveSettings({ tags: list })) || state.settings;
  nameDefaultTags();
}

/**
 * Let messages be dropped onto a folder entry (moves them there), and
 * files from the file manager (imports them into the folder).
 */
function makeDropTarget(el, accountId, folderPath) {
  el.addEventListener('dragover', (e) => {
    if (draggingFiles(e)) {
      e.preventDefault();
      e.stopPropagation();
      e.dataTransfer.dropEffect = 'copy';
      clearDropMarks();
      el.classList.add('drop-target');
      return;
    }
    if (!canDrop(accountId, folderPath)) return;
    e.preventDefault();
    e.stopPropagation();
    e.dataTransfer.dropEffect = 'move';
    clearDropMarks();
    el.classList.add('drop-target');
  });
  el.addEventListener('dragleave', () => el.classList.remove('drop-target'));
  el.addEventListener('drop', (e) => {
    if (draggingFiles(e)) {
      e.preventDefault();
      e.stopPropagation();
      clearDropMarks();
      importDroppedFiles(accountId, folderPath, [...e.dataTransfer.files]);
      return;
    }
    if (!canDrop(accountId, folderPath)) return;
    e.preventDefault();
    e.stopPropagation();
    const list = state.dragMessages;
    state.dragMessages = null;
    clearDropMarks();
    moveMessages(list, folderPath);
  });
}

function renderSidebar() {
  const nav = $('#accounts');
  nav.innerHTML = '';
  if (!state.accounts.length) {
    nav.innerHTML = `<p class="muted" style="padding:12px">${esc(t('noAccounts'))}</p>`;
    return;
  }
  const groupId = activeGroup();
  const members = accountsOf(groupId);

  if (!members.length) {
    const p = document.createElement('p');
    p.className = 'hint sidebar-hint';
    p.textContent = t('groupEmpty');
    nav.append(p);
    return;
  }
  // The blocks of the sidebar: the sections and the accounts with their
  // folders, in the order the user chose (see orderedBlocks()).
  const blocks = new Map();
  const boxes = mailboxesBlock(groupId, members);
  if (boxes) blocks.set('mailboxes', boxes);
  const tags = smartOn() ? tagsBlock() : null;
  if (tags) blocks.set('tags', tags);
  for (const acc of members) {
    const block = sidebarBlock(accountKey(acc.id), 'account-block');
    block.dataset.id = acc.id;
    blocks.set(accountKey(acc.id), block);
    // The account's colour for its folder icons (see styles.css).
    if (accountColor(acc)) block.style.setProperty('--account-color', accountColor(acc));
    const collapsed = collapsedKeys().has(accountKey(acc.id));
    const head = sectionHead(accountLabel(acc), 'edit', t('editAccount'), () => openAccountDialog(acc));
    head.classList.toggle('collapsed', collapsed);
    head.classList.toggle('offline', state.offline.has(acc.id));
    head.title = t('dragToReorder');
    dragSource(head, block, 'block', accountKey(acc.id), accountLabel(acc));
    // The arrow (and a click on the name) collapses the account's folder list.
    const twisty = document.createElement('button');
    twisty.className = 'twisty' + (collapsed ? '' : ' open');
    twisty.title = t(collapsed ? 'expand' : 'collapse');
    twisty.innerHTML = icon('chevron');
    twisty.onclick = (e) => { e.stopPropagation(); toggleCollapsed(accountKey(acc.id)); };
    head.prepend(twisty);
    head.querySelector('span').onclick = () => toggleCollapsed(accountKey(acc.id));
    if (state.offline.has(acc.id)) {
      const mark = document.createElement('span');
      mark.className = 'offline-mark';
      mark.title = t('offlineAccount');
      mark.innerHTML = icon('offline');
      head.querySelector('span').after(mark);
    }
    // Collapsed: the account's unread messages in the inbox next to its name.
    const unread = inboxOf(acc.id)?.unseen || 0;
    if (collapsed && unread) {
      const b = document.createElement('span');
      b.className = 'badge';
      b.textContent = unread;
      head.querySelector('.section-action').before(b);
    }
    head.addEventListener('contextmenu', (e) => accountMenu(e, acc));
    block.append(head);
    if (collapsed) continue;
    if (needsSecret(acc)) {
      block.append(sidebarItem({ iconName: 'key', text: t('completeAccount'), onClick: () => openAccountDialog(acc) }));
    }
    for (const x of folderTree(acc.id)) {
      if (x.hidden) continue;
      const f = x.f;
      const item = sidebarItem({
        iconName: ROLE_ICONS[f.role] || 'folder',
        text: folderName(f),
        badge: f.role === 'sent' || f.role === 'drafts' ? 0 : x.unseen,
        depth: x.depth,
        active: state.current?.type === 'folder' && state.current.accountId === acc.id && state.current.folder === f.path,
        onClick: () => openFolder(acc.id, f),
        twisty: x.children ? (x.collapsed ? 'closed' : 'open') : null,
        onToggle: () => toggleCollapsed(folderKey(acc.id, f.path))
      });
      if ((acc.offlineFolders || []).includes(f.path)) $('.folder-label', item).append(offlinePin(acc.id, f.path));
      item.addEventListener('contextmenu', (e) => folderMenu(e, acc, f));
      makeDropTarget(item, acc.id, f.path);
      // Folders can be dragged among their siblings (same parent folder).
      const kind = `folder:${acc.id}:${x.parent}`;
      item.dataset.path = f.path;
      item.classList.add('box-item');
      dragSource(item, item, kind, f.path, folderName(f));
      dropPlace(item, kind, f.path, (moved, target, after) => moveFolder(acc.id, moved, target, after));
      block.append(item);
    }
  }
  for (const key of orderedBlocks([...blocks.keys()])) nav.append(blocks.get(key));
}


/* ------------------------------------------------------------------ */
/* Message list                                                        */
/* ------------------------------------------------------------------ */

async function openFolder(accountId, folder) {
  state.current = { type: 'folder', accountId, folder: folder.path, role: folder.role, name: folderName(folder) };
  await openCurrent();
}

/** Smart mailboxes: kind, icon, translation key (see mail.smartList). */
const SMART_BOXES = [['unread', 'unread', 'smartUnread'], ['flagged', 'flag', 'smartFlagged'], ['today', 'today', 'smartToday'], ['attachments', 'attach', 'smartAttachments']];
const smartOn = () => state.settings.smartMailboxes !== false && state.accounts.length > 0;
/** Midnight of today in the local time zone (for "Today"). */
const startOfToday = () => { const d = new Date(); d.setHours(0, 0, 0, 0); return d.toISOString(); };

/** Open a smart mailbox over the accounts of the shown group. */
async function openSmart(kind) {
  const label = SMART_BOXES.find((b) => b[0] === kind)[2];
  state.current = { type: 'smart', kind, name: t(label), accountIds: accountsOf(activeGroup()).map((a) => a.id), role: '' };
  await openCurrent();
}

/**
 * Show the history of a contact in the message list: all cached messages
 * from and to their addresses in all accounts (see mail.contactHistory).
 */
async function openContactHistory(name, addresses) {
  state.current = { type: 'smart', kind: 'contact', addresses, name: t('historyWith', { name }), accountIds: state.accounts.map((a) => a.id), role: '' };
  await openCurrent();
}

/** Open the mailbox of a tag: its messages in all accounts of the group. */
async function openTagBox(tag) {
  state.current = { type: 'smart', kind: 'tag', tagId: tag.id, name: tagName(tag), accountIds: accountsOf(activeGroup()).map((a) => a.id), role: '' };
  await openCurrent();
}

/* --- Several main windows ---------------------------------------------- */

/**
 * What this window was opened for (File → New Window opens the start view,
 * "Open in new window" a folder, unified inbox or smart mailbox): given by
 * the core as ?view=<JSON>.
 */
const startView = (() => {
  try { return JSON.parse(new URLSearchParams(location.search).get('view') || 'null'); } catch { return null; }
})();

/** Show the start view of this window. */
async function openStart() {
  const v = startView;
  if (v?.type === 'folder') {
    const f = (state.folders[v.accountId] || []).find((x) => x.path === v.folder);
    if (f) return openFolder(v.accountId, f);
  }
  if (v?.type === 'unified' && (v.groupId === 'all' || groupById(v.groupId)) && hasUnified(v.groupId)) return openUnified(v.groupId);
  if (v?.type === 'smart') {
    const tag = v.kind === 'tag' ? allTags().find((x) => x.id === v.tagId) : null;
    if (tag) return openTagBox(tag);
    if (SMART_BOXES.some((b) => b[0] === v.kind)) return openSmart(v.kind);
  }
  return openGroupStart(activeGroup());
}

/** Context menu "Open in new window" for a view of the sidebar. */
function newWindowMenu(e, view) {
  contextMenu(e, [{ icon: 'window', label: t('openInNewWindow'), action: () => guard(() => api.openMainWindow(view)) }]);
}

/**
 * Another main window saved settings, accounts, groups or folders. The
 * shown group stays this window's own choice; everything else is read
 * again, and a folder or account that no longer exists is left.
 */
async function onStateChanged() {
  const group = state.settings.activeGroup;
  const lang = state.settings.language;
  state.settings = await api.getSettings();
  state.settings.activeGroup = group;
  if (state.settings.language !== lang) applyLanguage();
  applyDisplay();
  // The toolbar and the quick filter bar may have been changed in another window.
  ReaderToolbar.render();
  QuickFilter.render();
  await loadSidebar();
  const cur = state.current;
  const gone = cur?.type === 'folder' && !(state.folders[cur.accountId] || []).some((f) => f.path === cur.folder);
  if (state.accounts.length && (!cur || gone)) await openGroupStart(activeGroup());
  else if (cur) { renderList(); scheduleChecks(); }
  // Notes may have been hidden or switched off in another window.
  try { updateNotes(); } catch (err) { console.error(err); }
}

/** Open a saved search (full-text search over all folders of the group). */
async function openSaved(s) {
  state.current = { type: 'saved', id: s.id, query: s.query, name: s.name, accountIds: accountsOf(activeGroup()).map((a) => a.id), role: '' };
  await openCurrent();
}

/** Save the current search as a smart mailbox. */
async function saveSearch() {
  const query = state.query;
  if (!query) return;
  const name = await askText(t('saveSearch'), query);
  if (!name) return;
  const savedSearches = [...(state.settings.savedSearches || []), { id: uid(), name, query }];
  state.settings = await guard(() => api.saveSettings({ savedSearches })) || state.settings;
  renderSidebar();
  toast(t('searchSaved'));
}

async function renameSavedSearch(s) {
  const name = await askText(t('rename'), s.name);
  if (!name) return;
  const savedSearches = (state.settings.savedSearches || []).map((x) => (x.id === s.id ? { ...x, name } : x));
  state.settings = await guard(() => api.saveSettings({ savedSearches })) || state.settings;
  if (state.current?.type === 'saved' && state.current.id === s.id) { state.current.name = name; $('#folder-title').textContent = name; }
  renderSidebar();
}

async function deleteSavedSearch(s) {
  const savedSearches = (state.settings.savedSearches || []).filter((x) => x.id !== s.id);
  state.settings = await guard(() => api.saveSettings({ savedSearches })) || state.settings;
  if (state.current?.type === 'saved' && state.current.id === s.id) await openGroupStart(activeGroup());
  else renderSidebar();
}

/** Open the unified inbox of a group ('all' = inboxes of all accounts). */
async function openUnified(groupId) {
  const name = groupId === 'all' ? t('allInboxes') : groupById(groupId).name;
  state.current = { type: 'unified', groupId, name, accountIds: accountsOf(groupId).map((a) => a.id), role: 'inbox' };
  await openCurrent();
}

/* ------------------------------------------------------------------ */
/* Search                                                              */
/* ------------------------------------------------------------------ */

/** Search for a text (the search field and the search dialog). */
function runSearch(text) {
  state.query = String(text || '').trim();
  $('#search').value = state.query;
  $('#btn-save-search').classList.toggle('hidden', !state.query || state.current?.type === 'saved');
  // The dialog button is highlighted while the search uses operators.
  $('#btn-adv-search').classList.toggle('active', !!state.query && SearchQuery.hasOperators(SearchQuery.parse(state.query)));
  loadMessages();
}

/** Search the current folder only, or all folders (local index). */
function setSearchAll(on) {
  state.searchAll = !!on;
  $('#search-scope').classList.toggle('active', state.searchAll);
  $('#search-scope').title = t(state.searchAll ? 'searchAllFolders' : 'searchThisFolder');
}

/** "YYYY-MM-DD" of the day after / before a "YYYY-MM-DD" day. */
function shiftDay(day, n) {
  const [y, m, d] = day.split('-').map(Number);
  const date = new Date(y, m - 1, d + n);
  return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, '0')}-${String(date.getDate()).padStart(2, '0')}`;
}

/**
 * Search dialog ("advanced search"): fields for sender, recipient,
 * subject, text, dates, state, attachments and size. It writes the search
 * operators into the search field (see shared/search-query.js), so the
 * search can be changed there, saved as a smart mailbox and repeated
 * later; the field understands the same text when typed by hand.
 */
function openSearchDialog() {
  const q = SearchQuery.parse($('#search').value);
  const dlg = $('#modal');
  const mb = (n) => (n ? String(Math.round((n / 1048576) * 10) / 10) : '');
  const opt = (value, label, on) => `<option value="${value}" ${on ? 'selected' : ''}>${esc(label)}</option>`;
  dlg.innerHTML = `<form method="dialog" id="adv-form">
    <div class="modal-head">${esc(t('advancedSearch'))}</div>
    <div class="modal-body">
      <div class="adv-search">
        <label for="as-text">${esc(t('searchWords'))}</label><input id="as-text" name="text" value="${esc(q.text.map((w) => (/\s/.test(w) ? `"${w}"` : w)).join(' '))}">
        <label for="as-from">${esc(t('from'))}</label><input id="as-from" name="from" value="${esc(q.from.join(' '))}">
        <label for="as-to">${esc(t('to'))}</label><input id="as-to" name="to" value="${esc(q.to.join(' '))}">
        <label for="as-subject">${esc(t('subject'))}</label><input id="as-subject" name="subject" value="${esc(q.subject.join(' '))}">
        <label for="as-body">${esc(t('searchBody'))}</label><input id="as-body" name="body" value="${esc(q.body.join(' '))}">
        <label>${esc(t('searchReceived'))}</label>
        <div class="row"><input type="date" name="after" value="${esc(q.after)}" aria-label="${esc(t('searchReceivedFrom'))}">
          <span>–</span><input type="date" name="until" value="${esc(q.before ? shiftDay(q.before, -1) : '')}" aria-label="${esc(t('searchReceivedUntil'))}"></div>
        <label for="as-seen">${esc(t('searchState'))}</label>
        <div class="row"><select id="as-seen" name="seen">${opt('', t('searchAny'), q.is.seen == null)}${opt('unread', t('searchUnread'), q.is.seen === false)}${opt('read', t('searchRead'), q.is.seen === true)}</select>
          <select name="flagged" aria-label="${esc(t('flagged'))}">${opt('', t('searchAnyFlag'), q.is.flagged == null)}${opt('flagged', t('flagged'), q.is.flagged === true)}${opt('unflagged', t('searchUnflagged'), q.is.flagged === false)}</select>
          <label class="check"><input type="checkbox" name="attachment" ${q.attachment ? 'checked' : ''}> ${esc(t('searchWithAttachment'))}</label></div>
        <label>${esc(t('searchSize'))}</label>
        <div class="row"><span>${esc(t('searchLarger'))}</span><input type="number" min="0" step="0.1" name="larger" value="${mb(q.larger)}" style="width:80px"><span>MB</span>
          <span>${esc(t('searchSmaller'))}</span><input type="number" min="0" step="0.1" name="smaller" value="${mb(q.smaller)}" style="width:80px"><span>MB</span></div>
        <label>${esc(t('searchWhere'))}</label>
        <div class="row"><label class="check"><input type="radio" name="scope" value="folder" ${state.searchAll ? '' : 'checked'}> ${esc(t('searchScopeFolder'))}</label>
          <label class="check"><input type="radio" name="scope" value="all" ${state.searchAll ? 'checked' : ''}> ${esc(t('searchScopeAll'))}</label></div>
        <p class="hint wide">${esc(t('searchOperatorsHint'))}<br><code>from: to: subject: body: has:attachment is:unread is:flagged after:2026-01-31 before:7d larger:2M</code></p>
      </div>
    </div>
    <div class="modal-foot"><button type="button" id="as-reset">${esc(t('searchReset'))}</button><span class="spacer"></span>
      <button type="button" id="as-cancel">${esc(t('cancel'))}</button>
      <button class="primary" value="ok">${icon('search')}<span>${esc(t('search'))}</span></button></div></form>`;
  const f = (n) => dlg.querySelector(`[name="${n}"]`);
  $('#as-cancel', dlg).onclick = () => dlg.close();
  $('#as-reset', dlg).onclick = () => {
    dlg.querySelectorAll('input:not([type="radio"]):not([type="checkbox"])').forEach((i) => { i.value = ''; });
    dlg.querySelectorAll('select').forEach((s) => { s.value = ''; });
    f('attachment').checked = false;
  };
  $('#adv-form', dlg).onsubmit = () => {
    // The free fields may contain several words or "quoted phrases": they
    // are parsed like typed text and then put under their operator.
    const words = (name) => SearchQuery.parse(f(name).value).text;
    const bytes = (name) => Math.round(Math.max(0, Number(f(name).value) || 0) * 1048576);
    const query = {
      text: words('text'), from: words('from'), to: words('to'), subject: words('subject'), body: words('body'),
      attachment: f('attachment').checked, is: {},
      after: f('after').value || '', before: f('until').value ? shiftDay(f('until').value, 1) : '',
      larger: bytes('larger'), smaller: bytes('smaller')
    };
    if (f('seen').value) query.is.seen = f('seen').value === 'read';
    if (f('flagged').value) query.is.flagged = f('flagged').value === 'flagged';
    setSearchAll(dlg.querySelector('[name="scope"]:checked')?.value === 'all');
    runSearch(SearchQuery.format(query));
  };
  dlg.showModal();
  $('#as-text', dlg).focus();
}

async function openCurrent() {
  // Phones: the list of the mailbox takes the screen (mobile.js).
  Mobile.showList();
  state.page = 0;
  state.query = $('#search').value = '';
  // The quick filters belong to the mailbox that was open.
  QuickFilter.clear();
  $('#btn-save-search').classList.add('hidden');
  $('#btn-adv-search').classList.remove('active');
  state.selected = null;
  state.sel.clear();
  renderSidebar();
  renderMessage();
  // The window title names the mailbox, which tells several windows apart.
  document.title = state.current?.name ? `${state.current.name} – AUTEVICO Bureau Mails` : 'AUTEVICO Bureau Mails';
  await loadMessages();
}

/**
 * Fetch one page of the current mailbox. For a unified inbox the same page
 * is requested from the inbox of every member account and merged by date.
 */
/**
 * The search of the list: the typed text and the search filters of the
 * quick filter bar (is:unread, is:flagged, has:attachment).
 */
const listQuery = () => [state.query, QuickFilter.ops()].filter(Boolean).join(' ');

async function fetchPage(page) {
  const cur = state.current;
  const query = listQuery();
  // Smart mailboxes and saved searches: one page from the local cache.
  if (cur.type === 'smart' || cur.type === 'saved') {
    if (page > 0) return { total: state.total, messages: [] };
    const ids = cur.accountIds;
    // smartList returns a plain list, searchAll a page ({total, messages}).
    const tag = cur.kind === 'tag' ? allTags().find((x) => x.id === cur.tagId) : null;
    if (cur.kind === 'tag' && !tag) return { total: 0, messages: [] };
    const found = cur.kind === 'contact' ? (await api.contactHistory(ids, cur.addresses)).messages || []
      : cur.type === 'smart' ? await api.smartList(ids, cur.kind, startOfToday(), tag ? tagRef(tag) : undefined)
      : (await api.searchAll(ids, query ? `${cur.query} ${query}` : cur.query)).messages || [];
    // Smart mailboxes are filtered here; the search may use operators
    // (from:, is:unread, after:, …; see shared/search-query.js).
    const sq = query && cur.type === 'smart' ? SearchQuery.parse(query) : null;
    const messages = sq ? found.filter((m) => SearchQuery.matches(m, sq)) : found;
    return { total: messages.length, messages };
  }
  // Search in all folders: answered by the local full-text index.
  if (query && state.searchAll) {
    if (page > 0) return { total: state.total, messages: [] };
    return api.searchAll(cur.type === 'folder' ? [cur.accountId] : cur.accountIds, query);
  }
  if (cur.type === 'folder') {
    const res = await api.list(cur.accountId, cur.folder, page, query);
    res.messages.forEach((m) => { m.accountId = cur.accountId; m.folder = cur.folder; });
    return res;
  }
  const parts = await Promise.all(cur.accountIds.map(async (id) => {
    const inbox = inboxOf(id);
    if (!inbox) return { total: 0, messages: [] };
    const res = await api.list(id, inbox.path, page, query)
      .catch((e) => { toast(`${accountLabel(accountById(id))}: ${errorText(e)}`, true); return { total: 0, messages: [] }; });
    res.messages.forEach((m) => { m.accountId = id; m.folder = inbox.path; });
    return res;
  }));
  return {
    total: parts.reduce((n, p) => n + p.total, 0),
    messages: parts.flatMap((p) => p.messages).sort((a, b) => b.date.localeCompare(a.date))
  };
}

/**
 * First page of the current mailbox as stored in the local cache (null if
 * nothing is cached). Shown at once while the server is asked.
 */
async function cachedPage() {
  const cur = state.current;
  if (cur.type === 'smart' || cur.type === 'saved') return null;
  const ids = cur.type === 'folder' ? [cur.accountId] : cur.accountIds;
  const parts = await Promise.all(ids.map(async (id) => {
    const folder = cur.type === 'folder' ? cur.folder : inboxOf(id)?.path;
    if (folder == null) return null;
    const res = await api.cachedList(id, folder).catch(() => null);
    res?.messages.forEach((m) => { m.accountId = id; m.folder = folder; });
    return res;
  }));
  if (parts.every((p) => !p)) return null;
  const ok = parts.filter(Boolean);
  return {
    total: ok.reduce((n, p) => n + p.total, 0),
    messages: ok.flatMap((p) => p.messages).sort((a, b) => b.date.localeCompare(a.date))
  };
}

/** Show a page of messages (see loadMessages). */
function showPage(res, append, requestedAt = -Infinity) {
  // Messages removed after this list was requested stay removed (see
  // removedKeys); the others exist on the server, whatever happened before.
  const fresh = res.messages.filter((m) => !wasRemoved(m, requestedAt));
  const gone = res.messages.length - fresh.length;
  for (const m of fresh) removedKeys.delete(msgKey(m));
  // Search results of the local index may repeat on later server pages.
  const known = append ? new Set(state.messages.map(msgKey)) : null;
  state.messages = append ? state.messages.concat(fresh.filter((m) => !known.has(msgKey(m)))) : fresh;
  state.total = Math.max(0, res.total - gone);
  // The open message may have disappeared (moved, deleted or sent elsewhere).
  if (!append && state.selected && !state.messages.some((m) => sameMsg(m, state.selected.summary))) {
    state.selected = null;
    renderMessage();
  }
  renderList();
}

/**
 * (Re-)load the current mailbox; `append` loads the next page. `quiet`
 * keeps the list on screen while loading (automatic refresh). Otherwise the
 * cached copy of the mailbox is shown at once while the server is asked.
 */
async function loadMessages(append = false, quiet = false) {
  if (!state.current) return;
  const current = state.current;
  $('#folder-title').textContent = current.name;
  renderOfflineNote();
  if (!append) {
    state.page = 0;
    const cachedAt = Date.now();
    const early = !quiet && !listQuery() ? await cachedPage() : null;
    if (early && state.current === current) showPage(early, false, cachedAt);
    else if (!quiet) $('#message-list').innerHTML = `<li class="muted">${esc(t('loading'))}</li>`;
  }
  const requestedAt = Date.now();
  const res = await guard(() => fetchPage(state.page));
  // The user may have opened another mailbox in the meantime.
  if (state.current !== current) return;
  if (!res) { if (!quiet && !state.messages.length) $('#message-list').innerHTML = ''; return; }
  showPage(res, append, requestedAt);
  if (append) return;
  // POP3 accounts download new mail while listing; refresh their (local,
  // therefore cheap) folder counts so the sidebar badges are up to date.
  const ids = current.accountIds || [current.accountId];
  const pop = ids.filter((id) => accountById(id)?.protocol === 'pop3');
  if (pop.length) {
    await Promise.all(pop.map(async (id) => { state.folders[id] = await api.folders(id).catch(() => state.folders[id]); }));
    renderSidebar();
  }
}

/** Note above the list while the shown accounts have no connection. */
function renderOfflineNote() {
  const cur = state.current;
  const ids = !cur ? [] : cur.type === 'folder' ? [cur.accountId] : cur.accountIds;
  $('#offline-note').classList.toggle('hidden', !ids.some((id) => state.offline.has(id)));
}

/** Identity of a message across accounts. */
const msgKey = (m) => `${m.accountId}|${m.folder}|${m.uid}`;

/**
 * Messages deleted or moved away in this window, with the time the server
 * had carried out the change. A list that was requested BEFORE that time
 * (the automatic refresh, push, a slow page) may still contain them - with
 * their old identity, which no longer exists on the server (Outlook gives
 * a moved message a new id). Such answers must not bring them back.
 * A list requested afterwards shows the server's real state and is taken
 * as it is - also when a message came back under the same identity (e.g.
 * "Not spam" in a POP3 account, whose messages keep their number).
 */
const removedKeys = new Map();
const REMOVED_MAX = 2000;
function rememberRemoved(list) {
  const now = Date.now();
  for (const m of list) { removedKeys.delete(msgKey(m)); removedKeys.set(msgKey(m), now); }
  // Oldest entries first (insertion order): keep the map small.
  for (const k of removedKeys.keys()) { if (removedKeys.size <= REMOVED_MAX) break; removedKeys.delete(k); }
}
/** Was the message removed after `since` (time a list was requested)? Without `since`: removed at all. */
const wasRemoved = (m, since = -Infinity) => (removedKeys.get(msgKey(m)) ?? -Infinity) > since;
const sameMsg = (a, b) => a && b && msgKey(a) === msgKey(b);

/** Is the conversation view switched on? */
const threadsOn = () => state.settings.conversationView !== false;

/**
 * Rows of the list: one per conversation (conversation view) or one per
 * message. Each row has a key and its messages, newest first.
 */
function buildRows() {
  // Filters of the quick filter bar that are checked here (contacts, tag).
  const messages = QuickFilter.apply(state.messages);
  const rows = threadsOn() ? Threads.groupThreads(messages, msgKey)
    : messages.map((m) => ({ key: msgKey(m), messages: [m], latest: m, unread: m.seen ? 0 : 1, flagged: m.flagged }));
  return sortRows(rows);
}

/* --- Sorting and grouping the list (3.1.0) ---------------------------- */

/** Fields the list can be sorted by. */
const SORT_FIELDS = ['date', 'from', 'subject', 'size'];

/** The chosen order: { field, dir: 'desc'|'asc', groups: boolean }. */
function listSort() {
  const s = state.settings.listSort || {};
  return {
    field: SORT_FIELDS.includes(s.field) ? s.field : 'date',
    dir: s.dir === 'asc' ? 'asc' : 'desc',
    groups: !!s.groups
  };
}

/** Does the list show recipients instead of senders (Sent, Drafts)? */
const listShowsRecipients = () => ['sent', 'drafts'].includes(state.current?.role);

/** Subject without "Re:", "Fwd:" and the like, for sorting and grouping. */
const baseSubject = (subject) => String(subject || '').replace(/^\s*((re|aw|sv|vs|r|antw|ynt|fwd?|wg|tr|i)\s*(\[\d+\])?\s*:\s*)+/i, '').trim();

/** Name of the sender (or of the first recipient in Sent and Drafts). */
function personOf(m) {
  const a = listShowsRecipients() ? (m.to || [])[0] || {} : m.from || {};
  return a.name || a.address || '';
}

/** The value a row is sorted by. */
function sortValue(row, field) {
  const m = row.latest;
  if (field === 'from') return personOf(m).toLocaleLowerCase();
  if (field === 'subject') return baseSubject(m.subject).toLocaleLowerCase();
  if (field === 'size') return row.messages.reduce((n, x) => n + (x.size || 0), 0);
  return new Date(m.date).getTime() || 0;
}

/**
 * Sort the rows of the list. Equal values keep the newest first. Only the
 * loaded messages are sorted: "Load more" adds older ones from the server.
 */
function sortRows(rows) {
  const { field, dir } = listSort();
  if (field === 'date' && dir === 'desc') return rows; // the order of the server and of the conversations
  const sign = dir === 'asc' ? 1 : -1;
  const collator = new Intl.Collator(document.documentElement.lang || undefined, { sensitivity: 'base', numeric: true });
  const date = (r) => new Date(r.latest.date).getTime() || 0;
  return rows.map((r) => ({ r, v: sortValue(r, field) })).sort((a, b) => {
    const c = typeof a.v === 'string' ? collator.compare(a.v, b.v) : a.v - b.v;
    return c ? c * sign : date(b.r) - date(a.r);
  }).map((x) => x.r);
}

/** Start of a day (local time). */
const dayStart = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();

/**
 * Heading of the group a row belongs to: dates in sections like "Today",
 * "Yesterday", "Last week", then months and years; senders and subjects
 * by name; sizes in four steps.
 */
function groupLabel(row, field) {
  const m = row.latest;
  const lang = document.documentElement.lang || undefined;
  if (field === 'from') return personOf(m) || t('unknownSender');
  if (field === 'subject') return baseSubject(m.subject) || t('noSubject');
  if (field === 'size') {
    const n = row.messages.reduce((x, y) => x + (y.size || 0), 0);
    if (n < 100 * 1024) return t('sizeSmall');
    if (n < 1024 * 1024) return t('sizeMedium');
    if (n < 10 * 1024 * 1024) return t('sizeLarge');
    return t('sizeHuge');
  }
  const d = new Date(m.date);
  const now = new Date();
  const today = dayStart(now);
  const day = dayStart(d);
  const DAY = 86400000;
  // The week starts on Monday.
  const weekStart = today - ((now.getDay() + 6) % 7) * DAY;
  if (day >= today) return t('groupToday');
  if (day >= today - DAY) return t('groupYesterday');
  if (day >= weekStart) return t('groupThisWeek');
  if (day >= weekStart - 7 * DAY) return t('groupLastWeek');
  if (d.getFullYear() === now.getFullYear() && d.getMonth() === now.getMonth()) return t('groupThisMonth');
  if (d.getFullYear() === now.getFullYear()) return d.toLocaleDateString(lang, { month: 'long' });
  if (d.getFullYear() === now.getFullYear() - 1) return d.toLocaleDateString(lang, { month: 'long', year: 'numeric' });
  return String(d.getFullYear());
}

/** Store a new order of the list and show it. */
async function setListSort(change) {
  const listSortValue = { ...listSort(), ...change };
  state.settings.listSort = listSortValue;
  renderList();
  state.settings = await guard(() => api.saveSettings({ listSort: listSortValue })) || state.settings;
}

/** The menu of the sort button above the list. */
function sortMenu(btn) {
  const cur = listSort();
  const r = btn.getBoundingClientRect();
  const fieldLabel = { date: 'sortDate', from: listShowsRecipients() ? 'sortTo' : 'sortFrom', subject: 'sortSubject', size: 'sortSize' };
  const numeric = cur.field === 'date' || cur.field === 'size';
  contextMenu({ preventDefault() {}, clientX: r.left, clientY: r.bottom + 4, target: btn }, [
    ...SORT_FIELDS.map((f) => ({ label: t(fieldLabel[f]), icon: 'sort', checked: cur.field === f, action: () => setListSort({ field: f }) })),
    '-',
    { label: t(cur.field === 'date' ? 'sortNewest' : numeric ? 'sortLargest' : 'sortZA'), icon: 'arrowDown', checked: cur.dir === 'desc', action: () => setListSort({ dir: 'desc' }) },
    { label: t(cur.field === 'date' ? 'sortOldest' : numeric ? 'sortSmallest' : 'sortAZ'), icon: 'arrowUp', checked: cur.dir === 'asc', action: () => setListSort({ dir: 'asc' }) },
    '-',
    { label: t('showGroups'), icon: 'folders', checked: cur.groups, action: () => setListSort({ groups: !cur.groups }) }
  ]);
}

/** Row that contains a message. */
const rowOf = (m) => state.rows.find((r) => r.messages.some((x) => sameMsg(x, m)));

/** Messages the toolbar actions apply to: the selected rows, else the open message. */
function selectedMessages() {
  if (state.sel.size) return state.rows.filter((r) => state.sel.has(r.key)).flatMap((r) => r.messages);
  return state.selected ? [state.selected.summary] : [];
}

function renderList() {
  const ul = $('#message-list');
  ul.innerHTML = '';
  state.rows = buildRows();
  // Forget selected rows that no longer exist.
  const keys = new Set(state.rows.map((r) => r.key));
  for (const k of [...state.sel]) if (!keys.has(k)) state.sel.delete(k);
  const showRecipient = ['sent', 'drafts'].includes(state.current?.role);
  const showAccount = state.current?.type === 'unified';
  // Results of "search all folders" and smart mailboxes: account and folder of each message.
  const showFolder = !!(listQuery() && state.searchAll) || ['smart', 'saved'].includes(state.current?.type);
  const sort = listSort();
  let lastGroup = null;
  state.rows.forEach((row, index) => {
    const m = row.latest;
    // Headings between the groups (not part of the rows: no data-key).
    if (sort.groups) {
      const label = groupLabel(row, sort.field);
      if (label !== lastGroup) {
        const head = document.createElement('li');
        head.className = 'list-group';
        head.textContent = label;
        ul.append(head);
        lastGroup = label;
      }
    }
    const li = document.createElement('li');
    li.className = (row.unread ? 'unread' : '') + (row.flagged ? ' flagged' : '') + (state.settings.compactList ? ' compact' : '');
    li.dataset.key = row.key;
    if (state.sel.has(row.key)) li.classList.add('selected');
    const who = showRecipient ? fmtAddrs(m.to)
      : [...new Set(row.messages.map((x) => x.from.name || x.from.address))].slice(0, 3).join(', ');
    const count = row.messages.length > 1 ? `<span class="thread-count">${row.messages.length}</span>` : '';
    // Marks after the subject: priority, paper clip (files attached), flag.
    const prio = row.messages.some((x) => x.priority === 'high') ? 'high' : m.priority === 'low' ? 'low' : '';
    const marks = (prio ? `<span class="prio-mark ${prio}" title="${esc(t(prio === 'high' ? 'priorityHigh' : 'priorityLow'))}">${icon(prio === 'high' ? 'priorityHigh' : 'priorityLow')}</span>` : '') +
      (row.messages.some((x) => x.hasAttachments) ? `<span class="att-mark" title="${esc(t('hasAttachments'))}">${icon('attach')}</span>` : '') +
      (row.flagged ? icon('flag', 'flag-mark') : '') +
      tagDotsHtml(row.messages);
    // Photo or initials of the sender (of the recipient in sent mail), in
    // the normal list only (the compact list keeps one line per message).
    const withPhoto = state.settings.listPhotos !== false && !state.settings.compactList;
    li.innerHTML = state.settings.compactList
      // Compact list: one line - sender, subject, marks, date.
      ? `<div class="row1 one-line"><span class="sender">${esc(who)}</span>${count}<span class="subject">${esc(m.subject || t('noSubject'))}</span>${marks}<span class="date">${esc(fmtDate(m.date))}</span></div>
      ${showAccount || showFolder ? `<div class="account-tag">${esc(locationOf(m, showFolder))}</div>` : ''}`
      : `<div class="row1"><span class="sender">${esc(who)}</span>${count}<span class="date">${esc(fmtDate(m.date))}</span></div>
      <div class="row2"><span class="subject">${esc(m.subject || t('noSubject'))}</span>${marks}</div>
      ${showAccount || showFolder ? `<div class="account-tag">${esc(locationOf(m, showFolder))}</div>` : ''}`;
    // Account name in the account's colour (set through the DOM: the CSP
    // allows no inline style attributes).
    applyTagColors(li);
    if (withPhoto) {
      li.classList.add('with-avatar');
      li.prepend(avatarEl(showRecipient ? (m.to?.[0] || {}) : m.from));
    }
    const tag = $('.account-tag', li);
    if (tag && accountColor(accountById(m.accountId))) tag.style.color = accountColor(accountById(m.accountId));
    li.onclick = (e) => clickRow(row, index, e);
    li.ondblclick = () => openMessageWindow(row.latest);
    li.addEventListener('contextmenu', (e) => rowMenu(e, row, index));
    // Drag messages: onto a folder in the sidebar (moves them there), or
    // out of the window onto the desktop, into a folder of the file
    // manager or into another program (each becomes an .eml file).
    li.draggable = true;
    li.addEventListener('dragstart', (e) => startMessageDrag(e, row, index));
    ul.append(li);
  });
  $('#folder-count').textContent = state.total ? ` ${state.total}` : '';
  // "Load more" is the last entry of the list: it only comes into view
  // when the list has been scrolled to its end (or is shorter than the pane).
  if (state.messages.length < state.total) {
    const more = document.createElement('li');
    more.id = 'list-more';
    const btn = document.createElement('button');
    btn.id = 'btn-more';
    btn.textContent = t('loadMore');
    btn.onclick = () => { btn.disabled = true; state.page++; loadMessages(true); };
    more.append(btn);
    ul.append(more);
  }
}

/**
 * Leave the newsletter or mailing list of the shown message (point 12 of
 * the feature list). The one-click way and a message to the list's address
 * need no further step; a web page is opened in the browser after asking.
 */
async function unsubscribeSelected() {
  const m = state.selected;
  if (!m?.unsubscribe) return;
  const { accountId, folder } = m.summary;
  const how = m.unsubscribe === 'mailto' ? t('unsubscribeByMail') : m.unsubscribe === 'oneClick' ? t('unsubscribeOneClick') : t('unsubscribeByWeb');
  if (!confirm(`${t('unsubscribeConfirm', { from: fmtAddrs(m.from) })}\n\n${how}`)) return;
  const btn = $('#btn-unsubscribe');
  btn.disabled = true;
  try {
    const result = await guard(() => api.unsubscribe(accountId, folder, m.uid));
    if (!result) return;
    if (result.done) {
      m.unsubscribed = true;
      toast(t('unsubscribed', { host: result.host }));
    } else if (result.url && confirm(t('unsubscribeOpen', { host: result.host }))) {
      m.unsubscribed = true;
      await guard(() => api.openExternal(result.url));
    }
    if (state.selected === m) renderMessage();
  } finally {
    btn.disabled = false;
  }
}

/**
 * Overview of the attachments in the shown list (folder, unified inbox,
 * smart mailbox or search): name, size, sender, subject and date, with
 * preview, saving (single, chosen or all) and a jump to the message.
 * Only the loaded messages are read ("Load more" brings older ones).
 */
async function openFolderAttachments() {
  if (!state.current) return;
  const msgs = state.messages.filter((m) => m.hasAttachments);
  const more = state.messages.length < state.total;
  const dlg = $('#picker');
  dlg.classList.add('attachments');
  dlg.innerHTML = `<div class="modal-head">${icon('attach')} ${esc(t('folderAttachmentsOf', { name: $('#folder-title').textContent }))}</div>
    <div class="modal-body"><p class="hint">${esc(t('readingAttachments'))}</p></div>
    <div class="modal-foot"><span class="spacer"></span><button id="fa-close">${esc(t('close'))}</button></div>`;
  dlg.onclose = () => { dlg.onclose = null; dlg.classList.remove('attachments'); };
  $('#fa-close', dlg).onclick = () => dlg.close();
  dlg.showModal();
  const list = await guard(() => api.attachmentList(msgs.map((m) => ({ accountId: m.accountId, folder: m.folder, uid: m.uid })))) || [];
  if (!dlg.open) return;
  let sortKey = 'date';
  let sortDir = -1;
  let filter = '';
  const chosen = new Set();
  const keyOf = (a) => `${a.accountId}|${a.folder}|${a.uid}|${a.index}`;
  const lang = document.documentElement.lang || undefined;
  const value = (a) => (sortKey === 'size' ? a.size : sortKey === 'date' ? a.date
    : sortKey === 'from' ? (a.from.name || a.from.address || '').toLowerCase() : String(a[sortKey] || '').toLowerCase());
  const visible = () => list
    .filter((a) => !filter || `${a.filename} ${a.subject} ${a.from.name || ''} ${a.from.address || ''}`.toLowerCase().includes(filter))
    .sort((a, b) => (value(a) < value(b) ? -1 : value(a) > value(b) ? 1 : 0) * sortDir);
  const total = list.reduce((n, a) => n + (a.size || 0), 0);
  const body = $('.modal-body', dlg);
  body.innerHTML = list.length ? `
    <div class="att-tools"><input type="search" id="fa-filter" placeholder="${esc(t('filterAttachments'))}">
      <span class="muted">${esc(t('nAttachments', { n: list.length, size: fmtSize(total) }))}</span></div>
    <div class="att-scroll"><table class="att-table"><thead><tr><th class="pick"><input type="checkbox" id="fa-all" aria-label="${esc(t('selectAll'))}"></th>
      ${[['filename', 'attachmentName'], ['size', 'sortSize'], ['from', 'sortFrom'], ['subject', 'sortSubject'], ['date', 'sortDate']]
        .map(([k, l]) => `<th data-sort="${k}">${esc(t(l))}</th>`).join('')}<th></th></tr></thead><tbody></tbody></table></div>
    ${more ? `<p class="hint">${esc(t('attachmentsLoadedOnly'))}</p>` : ''}`
    : `<p class="hint">${esc(t(more ? 'noAttachmentsLoaded' : 'noAttachments'))}</p>`;
  const foot = $('.modal-foot', dlg);
  foot.innerHTML = list.length ? `<button id="fa-save-chosen" disabled>${icon('download')}<span>${esc(t('saveChosen'))}</span></button>
    <button id="fa-save-all">${icon('download')}<span>${esc(t('saveAllAttachments'))}</span></button>
    <span class="spacer"></span><button id="fa-close" class="primary">${esc(t('close'))}</button>`
    : `<span class="spacer"></span><button id="fa-close" class="primary">${esc(t('close'))}</button>`;
  $('#fa-close', dlg).onclick = () => dlg.close();
  if (!list.length) return;
  const saveItems = async (items) => {
    if (!(await confirmRisky(items))) return;
    const res = await guard(() => api.saveAttachmentsTo(items.map((a) => ({ accountId: a.accountId, folder: a.folder, uid: a.uid, index: a.index }))));
    if (res) toast(t('attachmentsSaved', { n: res.count, folder: res.folder }));
  };
  const render = () => {
    const rows = visible();
    $('tbody', body).innerHTML = rows.map((a) => {
      const kind = previewKind(a);
      return `<tr data-key="${esc(keyOf(a))}"><td class="pick"><input type="checkbox" ${chosen.has(keyOf(a)) ? 'checked' : ''}></td>
        <td class="name${a.risk ? ` risky ${esc(a.risk.level)}` : ''}" title="${esc(a.risk ? riskText(a) : a.filename)}">${a.risk ? icon('warning') : ''}${esc(a.filename)}</td><td class="size">${esc(fmtSize(a.size))}</td>
        <td class="from" title="${esc(a.from.address || '')}">${esc(a.from.name || a.from.address || '')}</td>
        <td class="subject" title="${esc(a.subject)}">${esc(a.subject || t('noSubject'))}</td>
        <td class="date">${esc(new Date(a.date).toLocaleDateString(lang))}</td>
        <td class="acts">${kind ? `<button class="icon-btn" data-act="preview" title="${esc(t('preview'))}">${icon(ATTACHMENT_ICONS[kind])}</button>` : ''}
          <button class="icon-btn" data-act="save" title="${esc(t('saveAttachment'))}">${icon('download')}</button>
          <button class="icon-btn" data-act="show" title="${esc(t('showMessage'))}">${icon('read')}</button></td></tr>`;
    }).join('');
    body.querySelectorAll('tbody tr').forEach((tr) => {
      const a = list.find((x) => keyOf(x) === tr.dataset.key);
      const ref = { accountId: a.accountId, folder: a.folder, uid: a.uid };
      $('input', tr).onchange = (e) => { if (e.target.checked) chosen.add(tr.dataset.key); else chosen.delete(tr.dataset.key); update(); };
      tr.querySelector('[data-act="preview"]')?.addEventListener('click', () => showAttachmentPreview(ref, a));
      tr.querySelector('[data-act="save"]').onclick = () => saveOneAttachment(ref, a);
      tr.querySelector('[data-act="show"]').onclick = () => {
        const m = state.messages.find((x) => x.accountId === a.accountId && x.folder === a.folder && x.uid === a.uid);
        dlg.close();
        if (!m) return;
        const row = rowOf(m);
        if (row) { state.sel = new Set([row.key]); markSelection(); }
        openMessage(m);
        $(`#message-list li[data-key="${CSS.escape(row?.key || '')}"]`)?.scrollIntoView({ block: 'nearest' });
      };
    });
    body.querySelectorAll('th[data-sort]').forEach((th) => th.classList.toggle('sorted', th.dataset.sort === sortKey));
    update();
  };
  const update = () => {
    $('#fa-save-chosen', dlg).disabled = !chosen.size;
    $('#fa-all', body).checked = chosen.size > 0 && chosen.size === list.length;
  };
  $('#fa-filter', body).oninput = (e) => { filter = e.target.value.trim().toLowerCase(); render(); };
  $('#fa-all', body).onchange = (e) => { chosen.clear(); if (e.target.checked) list.forEach((a) => chosen.add(keyOf(a))); render(); };
  body.querySelectorAll('th[data-sort]').forEach((th) => {
    th.onclick = () => {
      if (sortKey === th.dataset.sort) sortDir = -sortDir; else { sortKey = th.dataset.sort; sortDir = sortKey === 'date' || sortKey === 'size' ? -1 : 1; }
      render();
    };
  });
  $('#fa-save-chosen', dlg).onclick = () => saveItems(list.filter((a) => chosen.has(keyOf(a))));
  $('#fa-save-all', dlg).onclick = () => saveItems(visible());
  render();
}

/** "Account" or "Account · Folder" for the tag below a list row. */
function locationOf(m, withFolder) {
  const parts = [];
  if (state.accounts.length > 1 || !withFolder) parts.push(accountLabel(accountById(m.accountId)));
  if (withFolder) {
    const f = state.folders[m.accountId]?.find((x) => x.path === m.folder);
    parts.push(f ? folderName(f) : m.folder);
  }
  return parts.join(' · ');
}

/** Update the "selected" marks without rebuilding the list. */
function markSelection() {
  $('#message-list').querySelectorAll('li[data-key]').forEach((li) => li.classList.toggle('selected', state.sel.has(li.dataset.key)));
}

/**
 * Click on a row: plain click opens it, Ctrl/Cmd adds or removes it from
 * the selection, Shift selects a range (like Finder, Explorer, Thunderbird).
 */
function clickRow(row, index, e) {
  if (e.shiftKey && state.anchor != null) {
    const [a, b] = [Math.min(state.anchor, index), Math.max(state.anchor, index)];
    state.sel = new Set(state.rows.slice(a, b + 1).map((r) => r.key));
  } else if (e.ctrlKey || e.metaKey) {
    if (state.sel.has(row.key)) state.sel.delete(row.key); else state.sel.add(row.key);
    state.anchor = index;
  } else {
    state.sel = new Set([row.key]);
    state.anchor = index;
    markSelection();
    openMessage(row.latest);
    return;
  }
  markSelection();
  if (state.sel.size === 1) {
    const only = state.rows.find((r) => state.sel.has(r.key));
    openMessage(only.latest);
  } else {
    renderMessage();
  }
}

/** Select the row at a list position (keyboard navigation). */
function selectRowAt(index, extend = false) {
  const row = state.rows[index];
  if (!row) return;
  if (extend && state.anchor != null) {
    const [a, b] = [Math.min(state.anchor, index), Math.max(state.anchor, index)];
    state.sel = new Set(state.rows.slice(a, b + 1).map((r) => r.key));
    markSelection();
    renderMessage();
  } else {
    state.sel = new Set([row.key]);
    state.anchor = index;
    markSelection();
    openMessage(row.latest);
  }
  $(`#message-list li[data-key="${CSS.escape(row.key)}"]`)?.scrollIntoView({ block: 'nearest' });
}

/** Index of the row that is currently open (or -1). */
const currentRowIndex = () => (state.selected ? state.rows.findIndex((r) => r.messages.some((x) => sameMsg(x, state.selected.summary))) : -1);

/* ------------------------------------------------------------------ */
/* Moving messages by drag and drop                                    */
/* ------------------------------------------------------------------ */

function clearDropMarks() {
  document.querySelectorAll('.drop-target').forEach((el) => el.classList.remove('drop-target'));
}

/**
 * Start dragging the selected messages. The browser's own drag is
 * replaced by the system's (main.js dragOut): it carries the messages as
 * .eml files, so they can leave the window. Inside the window the folders
 * of the sidebar still take them as a move: they recognise the drag by
 * state.dragMessages, not by its files.
 */
function startMessageDrag(e, row, index) {
  if (!state.sel.has(row.key)) { state.sel = new Set([row.key]); state.anchor = index; markSelection(); }
  const list = selectedMessages();
  if (!list.length) return;
  e.preventDefault();
  state.dragMessages = list;
  api.dragMessages(list.map((m) => ({ accountId: m.accountId, folder: m.folder, uid: m.uid, subject: m.subject || '' })));
  // The system's drag ends without an event here when it is dropped
  // outside the window: the next mouse movement without a pressed button
  // (or a click) ends it for the window.
  const end = (ev) => {
    if (ev.type === 'mousemove' && ev.buttons) return;
    document.removeEventListener('mousemove', end, true);
    document.removeEventListener('mousedown', end, true);
    state.dragMessages = null;
    clearDropMarks();
  };
  setTimeout(() => {
    document.addEventListener('mousemove', end, true);
    document.addEventListener('mousedown', end, true);
  }, 300);
}

/** Are files from outside (the file manager) being dragged? (not own messages) */
const draggingFiles = (e) => !state.dragMessages && [...(e.dataTransfer?.types || [])].includes('Files');

/**
 * Import files dropped from the file manager (.eml, .emlx, mbox, Apple
 * Mail export folders) into a folder.
 */
async function importDroppedFiles(accountId, folder, files) {
  if (!files?.length) return;
  const n = await guard(() => api.importDropped(accountId, folder, files));
  if (n == null) return;
  toast(n ? t('importedN', { n }) : t('noMessagesInFiles'), !n);
  await refreshCounts([{ accountId }]);
  if (state.current?.accountId === accountId && state.current.folder === folder) loadMessages(false, true);
}

/** Can the dragged messages be dropped onto this folder? (same account only) */
function canDrop(accountId, folderPath) {
  const list = state.dragMessages;
  return !!list?.length && list.every((m) => m.accountId === accountId) && list.some((m) => m.folder !== folderPath);
}

/**
 * Is deleting this message permanent? Yes when it already is in the trash
 * of its account, or the account has no trash folder at all (the main
 * process deletes it for good then, see mail.deleteMessage). While the
 * folder list is not known yet, the message goes to the trash.
 */
function deletesForever(m) {
  if (!state.folders[m.accountId]) return false;
  const trash = folderWithRole(m.accountId, 'trash');
  return !trash || trash.path === m.folder;
}

/**
 * Warning before messages go to the trash ('trash') or are deleted for good
 * ('delete'), unless it was switched off (settings, or "Don't ask again" in
 * the warning). Resolves to true when the messages may go.
 */
function askRemoval(kind, list) {
  const one = list.length === 1;
  const subject = one ? (list[0].subject || t('noSubject')) : '';
  const text = kind === 'trash'
    ? (one ? t('confirmTrashOne', { subject }) : t('confirmTrashN', { n: list.length }))
    : (one ? t('confirmDeleteOne', { subject }) : t('confirmDeleteN', { n: list.length }));
  return Notices.confirmRemoval(kind, { settings: state.settings, text, onSettings: (s) => { state.settings = s; } });
}

/** "Empty trash" (context menu of a trash folder): everything in it, for good. */
async function emptyTrashOf(acc, f) {
  const ok = await Notices.confirmRemoval('delete', {
    settings: state.settings,
    text: t('confirmEmptyTrash', { account: accountLabel(acc) }),
    okLabel: t('emptyTrash'),
    onSettings: (s) => { state.settings = s; }
  });
  if (!ok) return;
  const n = await guard(() => api.emptyTrash(acc.id, f.path));
  if (n === undefined) return;
  toast(t('trashEmptied', { n }));
  f.unseen = 0;
  renderSidebar();
  updateBadge();
  if (state.current?.type === 'folder' && state.current.accountId === acc.id && state.current.folder === f.path) {
    await loadMessages(false, true);
  }
  refreshCounts([{ accountId: acc.id }]);
}

/** Move messages to a folder of their account. */
async function moveMessages(list, target) {
  // Moving into the trash (drag and drop, "Move to…") asks first, like
  // deleting does.
  const leaving = list.filter((m) => m.folder !== target);
  if (leaving.length && folderWithRole(leaving[0].accountId, 'trash')?.path === target && !(await askRemoval('trash', leaving))) return;
  const moved = [];
  const undo = [];
  for (const m of list) {
    if (m.folder === target) continue;
    const newUid = await guard(() => api.move(m.accountId, m.folder, m.uid, target).then((u) => ({ u })));
    if (!newUid) continue;
    moved.push(m);
    undo.push({ accountId: m.accountId, back: m.folder, folder: target, uid: newUid.u ?? null, messageId: m.messageId || '' });
  }
  if (moved.length) {
    removeMessages(moved);
    offerUndo(t('movedN', { n: moved.length }), undo);
    refreshCounts(moved);
  }
}

/* --- Undo (move, delete, archive, spam) -------------------------------- */

/**
 * Actions that can be undone, newest last. Each entry lists where messages
 * are now ({folder, uid}) and where they came from (`back`); undoing moves
 * them back (the core finds a message by its Message-ID when the
 * server did not report the new uid). Deleting permanently cannot be undone.
 */
const undoStack = [];
const UNDO_MAX = 20;

/** Remember an action and show the note with an "Undo" button. */
function offerUndo(message, items) {
  const valid = items.filter((x) => x && x.folder && x.back && x.folder !== x.back);
  if (!valid.length) { toast(message); return; }
  undoStack.push(valid);
  if (undoStack.length > UNDO_MAX) undoStack.shift();
  toast(message, false, { label: t('menuUndo'), run: undoLast });
}

/** Undo the latest action (Ctrl+Z / Cmd+Z, Edit menu, button in the note). */
async function undoLast() {
  const items = undoStack.pop();
  if (!items) { toast(t('nothingToUndo')); return; }
  let done = 0;
  for (const x of items) {
    if (await guard(() => api.undoMove(x.accountId, x.folder, x.uid, x.back, x.messageId).then(() => true))) done++;
  }
  if (done) toast(t('undoneN', { n: done }));
  refreshCounts(items);
  await loadMessages(false, true);
}

/**
 * Undo/Redo from the menu or the keyboard: in a text field the text is
 * meant; elsewhere the last action on messages.
 */
function editCommand(cmd) {
  const el = document.activeElement;
  const typing = el && (['INPUT', 'TEXTAREA'].includes(el.tagName) || el.isContentEditable);
  if (typing) { document.execCommand(cmd); return; }
  if (cmd === 'undo' && !$('#modal').open && !$('#picker').open) undoLast();
}

/** Reload the folder lists of the accounts concerned (unread badges). */
async function refreshCounts(list) {
  const ids = [...new Set(list.map((m) => m.accountId))];
  await Promise.all(ids.map(async (id) => { state.folders[id] = await api.folders(id).catch(() => state.folders[id]); }));
  renderSidebar();
  updateBadge();
}

/* ------------------------------------------------------------------ */
/* Reading pane                                                        */
/* ------------------------------------------------------------------ */

/** Number of the latest request to open a message (older answers are ignored). */
let openTicket = 0;

/** Is the reading pane switched off (View → Reading pane → Off)? */
const paneOff = () => state.settings.readingPane === 'off';

function openMessage(summary) {
  // Phones: the message takes the screen (mobile.js).
  Mobile.showReader();
  state.opening = loadAndShow(summary, ++openTicket);
  return state.opening;
}

/**
 * Load the open message again (after a key was marked as verified, the
 * signature line changes).
 */
function reopenCurrentMessage() {
  const summary = state.selected?.summary;
  if (summary) loadAndShow(summary, openTicket);
}

async function loadAndShow(summary, ticket) {
  let msg;
  try {
    // Without reading pane a message is only selected, not read: it stays
    // unread until it is opened in its own window (Enter, double-click).
    msg = await api.get(summary.accountId, summary.folder, summary.uid, paneOff() ? { markSeen: false } : undefined);
  } catch (err) {
    if (ticket !== openTicket) return;
    // The message no longer exists on the server (deleted or moved in
    // another program or window): take it out of the list instead of
    // leaving an entry that can never be opened.
    if (err?.code === 'NOT_FOUND') {
      toast(t('messageGone'), true);
      removeMessages([summary]);
      return;
    }
    toast(errorText(err), true);
    return;
  }
  // Another message was chosen meanwhile, or this one was deleted: an
  // answer that arrives late must not replace what is shown now.
  if (ticket !== openTicket || !msg) return;
  if (wasRemoved(summary)) return;
  if (!summary.seen && !paneOff()) {
    summary.seen = true;
    // The unread badge is cosmetic: a problem there must never keep the
    // message from being shown.
    try { changeUnread(summary.accountId, summary.folder, -1); } catch (err) { console.error(err); }
  }
  state.selected = { ...msg, summary };
  // External content: allowed for all messages, or for this sender.
  state.remoteAllowed = Notices.remoteAllowedFor(msg, state.settings);
  // Keep the selection in step with the open message.
  const row = rowOf(summary);
  if (row && !state.sel.has(row.key)) { state.sel = new Set([row.key]); }
  // The message is shown even if the list cannot be redrawn, and an error
  // while showing it is reported instead of leaving the pane silently empty.
  try { renderList(); } catch (err) { console.error(err); }
  try {
    renderMessage();
  } catch (err) {
    console.error(err);
    toast(`${t('displayError')} (${err?.message || err})`, true);
  }
}

/** Adjust an unread badge locally without reloading all folders. */
function changeUnread(accountId, folderPath, delta) {
  const f = state.folders[accountId]?.find((x) => x.path === folderPath);
  if (f) { f.unseen = Math.max(0, (f.unseen || 0) + delta); renderSidebar(); updateBadge(); }
}

/**
 * Show or hide the notes above the open message: external content blocked
 * (not when it is loaded or the note was closed for this message) and
 * newsletter (see Notices.newsletterShown).
 */
function updateNotes() {
  const m = state.selected;
  if (!m) return;
  const ref = m.summary;
  const key = Notices.messageKey(m, ref);
  $('#remote-banner').classList.toggle('hidden', !state.hasRemote || state.remoteAllowed || Notices.isHidden('remote', key));
  $('#unsub-banner').classList.toggle('hidden', !Notices.newsletterShown(m, ref, state.settings));
}

/** "Always load external content from this sender" (arrow of "Load images"). */
async function trustSender() {
  const m = state.selected;
  const from = Notices.senderOf(m);
  if (!from) return;
  const list = [...new Set([...(state.settings.remoteSenders || []), from])];
  const saved = await guard(() => api.saveSettings({ remoteSenders: list }));
  if (!saved) return;
  state.settings = saved;
  state.remoteAllowed = true;
  toast(t('remoteSenderSaved', { who: from }));
  renderMessage();
}

/** "Hide for this newsletter": the note no longer appears for its messages. */
async function hideNewsletter() {
  const m = state.selected;
  if (!m?.listKey) return;
  const list = [...new Set([...(state.settings.hiddenLists || []), m.listKey])];
  const saved = await guard(() => api.saveSettings({ hiddenLists: list }));
  if (!saved) return;
  state.settings = saved;
  toast(t('newsletterHidden'));
  updateNotes();
}

function renderMessage() {
  const multi = state.sel.size > 1;
  const m = multi ? null : state.selected;
  // The link under the mouse belonged to the previous message: the frame only
  // reports leaving a link, not the link disappearing with its page.
  MailRender.showLinkStatus($('#link-status'), '', t);
  $('#reader-empty').classList.toggle('hidden', !!m || multi);
  $('#reader-multi').classList.toggle('hidden', !multi);
  $('#reader-content').classList.toggle('hidden', !m);
  // Editing the toolbar needs the open message's toolbar.
  if (!m) ReaderToolbar.stop();
  if (multi) return renderMulti();
  if (!m) return undefined;
  const { accountId, folder } = m.summary;
  $('#msg-subject').textContent = m.subject || t('noSubject');
  $('#msg-from').textContent = fmtAddrs(m.from);
  $('#msg-avatar').replaceChildren(avatarEl(m.from?.[0] || {}, '', 'avatar-lg'));
  $('#msg-to').textContent = `${t('to')}: ${fmtAddrs(m.to)}` + (m.cc.length ? `   ${t('cc')}: ${fmtAddrs(m.cc)}` : '');
  $('#msg-date').textContent = fmtLong(m.date);
  // Body first: sanitised HTML or plain text, inside the sandboxed iframe,
  // with tracking pixels and link trackers removed and suspicious links
  // marked (render.js).
  const body = MailRender.body(m, { remoteAllowed: state.remoteAllowed, protect: protectOn() });
  const remote = state.remoteAllowed;
  MailRender.showInFrame($('#msg-body'), body.html, (html) => api.viewBody(html, remote));
  // Does the body use external content? (for the note, see updateNotes)
  state.hasRemote = body.hasRemote;
  updateNotes();

  // Additions around the message. Each one on its own: a problem in one of
  // them must not keep the message from being shown (it is reported in the
  // developer console).
  const extra = (fn) => { try { fn(); } catch (err) { console.error(err); } };
  // Drafts can be opened in the composer.
  extra(() => {
    const isDraft = state.folders[accountId]?.find((f) => f.path === folder)?.role === 'drafts';
    $('#btn-edit-draft').classList.toggle('hidden', !isDraft);
  });
  // "Spam" or, in the spam folder, "Not spam".
  extra(() => ReaderToolbar.update());
  extra(() => renderThreadPanel(m));
  extra(() => renderSenderCheck(m));
  // Encrypted / signed: the line below the sender (keys.js).
  extra(() => renderSecurity(m, { accountId, folder, uid: m.uid }));
  extra(() => renderPrivacyNote(body));
  extra(() => renderPriority(m));
  extra(() => renderMessageTags(m.summary));
  extra(() => renderReceipt(m));

  // Attachments: previews and saving (attachments.js).
  renderAttachmentBox($('#msg-attachments'), { accountId, folder, uid: m.uid }, m.attachments);
  return undefined;
}

/** "High importance" / "Low importance" below the header. */
function renderPriority(m) {
  const el = $('#msg-prio');
  el.classList.toggle('hidden', !m.priority);
  el.classList.toggle('high', m.priority === 'high');
  el.innerHTML = m.priority ? `${icon(m.priority === 'high' ? 'priorityHigh' : 'priorityLow')}<span>${esc(t(m.priority === 'high' ? 'priorityHigh' : 'priorityLow'))}</span>` : '';
}

/**
 * Read receipt requested by the sender (RFC 8098). Depending on the setting
 * Mails asks (banner), sends it or refuses it silently. A receipt is
 * never sent without the user's consent: "always" is a choice in the settings.
 */
function renderReceipt(m) {
  const banner = $('#mdn-banner');
  banner.classList.add('hidden');
  if (!m.mdnTo) return;
  const { accountId, folder } = m.summary;
  const texts = { text: t('receiptText', { subject: m.subject || t('noSubject'), date: fmtLong(m.date) }), subjectPrefix: t('receiptSubject') };
  const answer = async (send, quiet) => {
    m.mdnTo = '';
    banner.classList.add('hidden');
    const ok = await (quiet ? api.answerReceipt(accountId, folder, m.uid, send, texts).catch(() => false)
      : guard(() => api.answerReceipt(accountId, folder, m.uid, send, texts)));
    if (ok && send && !quiet) toast(t('receiptSent'));
  };
  const policy = state.settings.mdnPolicy || 'ask';
  if (policy === 'never') { answer(false, true); return; }
  if (policy === 'always') { answer(true, true); return; }
  $('#mdn-text').textContent = t('receiptAsked', { who: m.mdnTo });
  $('#btn-mdn-send').onclick = () => answer(true, false);
  $('#btn-mdn-ignore').onclick = () => answer(false, false);
  banner.classList.remove('hidden');
}

/** Is tracking protection switched on (default: yes)? */
const protectOn = () => state.settings.trackingProtection !== false;

/**
 * Sender verification next to the sender (SPF/DKIM/DMARC as found by the
 * user's provider) and a warning when the display name contains another
 * address than the real sender.
 */
function renderSenderCheck(m) {
  const info = MailRender.senderInfo(m, t);
  const badge = $('#msg-check');
  badge.className = `sender-check ${info.badge}` + (info.badge ? '' : ' hidden');
  badge.innerHTML = info.badge ? `${icon(info.badge === 'pass' ? 'verified' : 'warning')}<span>${esc(info.badgeText)}</span>` : '';
  badge.title = info.badgeTitle;
  renderSenderWarnings(m, info);
}

/**
 * Warnings below the sender: a display name with another address, and a
 * first contact from a domain that looks like a known one (point 20) with
 * a button "I know this sender" (adds the sender to the address book, so
 * the warning does not come back).
 */
function renderSenderWarnings(m, info) {
  const box = $('#msg-spoof');
  const lines = [];
  if (info.spoof) lines.push(`<div class="spoof-line">${icon('warning')}<span>${esc(t('senderSpoof'))}</span></div>`);
  if (info.lookalike) {
    lines.push(`<div class="spoof-line lookalike">${icon('warning')}<span>${esc(info.lookalike)}</span>
      <button type="button" class="link" id="btn-known-sender">${esc(t('lookalikeKnown'))}</button></div>`);
  }
  box.classList.toggle('hidden', !lines.length);
  box.innerHTML = lines.join('');
  const known = $('#btn-known-sender');
  if (known) {
    known.onclick = async () => {
      const from = (m.from || [])[0] || {};
      if (!from.address) return;
      if (!(await guard(() => api.addContacts([{ name: from.name || '', address: from.address }]).then(() => true)))) return;
      m.lookalike = null;
      known.closest('.spoof-line').remove();
      box.classList.toggle('hidden', !box.children.length);
      toast(t('lookalikeAdded', { address: from.address }));
    };
  }
}

/** One line about removed trackers, cleaned and suspicious links. */
function renderPrivacyNote(body) {
  const parts = [];
  if (body.warnings) parts.push(t('suspiciousLinks', { n: body.warnings }));
  if (body.trackers) parts.push(t('trackersBlocked', { n: body.trackers }));
  if (body.cleaned) parts.push(t('linksCleaned', { n: body.cleaned }));
  const note = $('#msg-privacy');
  note.classList.toggle('hidden', !parts.length);
  note.classList.toggle('warn', !!body.warnings);
  note.innerHTML = parts.length ? `${icon(body.warnings ? 'warning' : 'shield')}<span>${esc(parts.join(' · '))}</span>` : '';
}

/** Fill a "Move to …" selector with the folders of an account. */
function fillMoveSelect(sel, accountId, exclude) {
  sel.innerHTML = `<option value="">${esc(t('moveTo'))}</option>`;
  for (const f of sortedFolders(accountId)) {
    if (f.path === exclude) continue;
    const o = document.createElement('option');
    o.value = f.path;
    o.textContent = ' '.repeat((f.depth || 0) * 3) + folderName(f);
    sel.append(o);
  }
}

/**
 * Conversation panel above the message: all messages of the conversation,
 * the open one highlighted; a click opens another one.
 */
function renderThreadPanel(m) {
  const panel = $('#thread-panel');
  const row = threadsOn() ? rowOf(m.summary) : null;
  if (!row || row.messages.length < 2) { panel.classList.add('hidden'); panel.innerHTML = ''; return; }
  panel.classList.remove('hidden');
  panel.innerHTML = `<div class="thread-title">${esc(t('conversationN', { n: row.messages.length }))}</div>`;
  for (const x of row.messages) {
    const item = document.createElement('button');
    item.className = 'thread-item' + (sameMsg(x, m.summary) ? ' current' : '') + (x.seen ? '' : ' unread');
    item.innerHTML = `<span class="sender">${esc(x.from.name || x.from.address)}</span><span class="muted">${esc(fmtDate(x.date))}</span>`;
    item.onclick = () => openMessage(x);
    panel.append(item);
  }
}

/** Is a message in the spam folder of its account? */
const inJunk = (m) => folderWithRole(m.accountId, 'junk')?.path === m.folder;

/** Show either the "Spam" or the "Not spam" button of a toolbar. */
function showSpamButtons(bar, list) {
  const junk = list.length > 0 && list.every(inJunk);
  // The reading pane's toolbar may have no spam button (toolbar.js).
  $('[data-act="junk"]', bar)?.classList.toggle('hidden', junk);
  $('[data-act="notJunk"]', bar)?.classList.toggle('hidden', !junk);
}

/** Reading pane while several conversations/messages are selected. */
function renderMulti() {
  const list = selectedMessages();
  showSpamButtons($('#reader-multi'), list);
  $('#multi-count').textContent = t('nMessages', { n: list.length });
  const accounts = new Set(list.map((m) => m.accountId));
  const sel = $('#multi-move');
  if (accounts.size === 1) {
    sel.disabled = false;
    fillMoveSelect(sel, list[0].accountId, list.every((x) => x.folder === list[0].folder) ? list[0].folder : null);
  } else {
    sel.disabled = true;
    sel.innerHTML = `<option>${esc(t('moveTo'))}</option>`;
  }
}


/* ------------------------------------------------------------------ */
/* Actions                                                             */
/* ------------------------------------------------------------------ */

/** Folder with a role in an account ('archive', 'junk', ...). */
const folderWithRole = (accountId, role) => state.folders[accountId]?.find((f) => f.role === role);

/** Handle toolbar / menu / keyboard actions. */
async function messageAction(act) {
  switch (act) {
    case 'compose': return openCompose();
    case 'refresh': return refreshAll();
    case 'settings': return openSettings();
    case 'addAccount': return openAccountDialog();
    case 'groups': return openGroupsDialog();
    case 'scheduled': return openScheduledDialog();
    case 'shortcuts': return openShortcuts();
    case 'help': return openHelp();
    case 'importThunderbird': return importThunderbird();
    case 'importPst': return importPst();
    case 'encryption': return openEncryptionDialog();
    case 'importMessages': return state.current?.type === 'folder' ? importMessagesInto(state.current.accountId, state.current.folder) : toast(t('chooseFolderFirst'), true);
    case 'exportFolder': return state.current?.type === 'folder' ? exportFolder(state.current.accountId, state.current.folder, state.current.name) : toast(t('chooseFolderFirst'), true);
    case 'exportAccount': {
      const acc = state.accounts.find((a) => a.id === state.current?.accountId) || state.accounts.find((a) => a.protocol !== 'smtp');
      return acc ? exportFolder(acc.id, null, accountLabel(acc)) : toast(t('noAccounts'), true);
    }
    case 'backup': return backupSettings();
    case 'restore': return restoreSettings();
    case 'undo':
    case 'redo': return editCommand(act);
    case 'addressBook': return openAddressBook();
    case 'importContacts': return importContactsFile();
    case 'exportContacts': return exportContactsFile();
    case 'rules': return openRulesDialog();
    case 'manageTags': return openTagsDialog();
    case 'saveSearch': return saveSearch();
    case 'templates': return openTemplatesDialog();
    // Not over another dialog (e.g. the composer).
    case 'advancedSearch': return document.querySelector('dialog[open]') ? null : openSearchDialog();
    case 'folderAttachments': return openFolderAttachments();
    case 'paneRight': return setDisplay({ readingPane: 'right' });
    case 'paneBottom': return setDisplay({ readingPane: 'bottom' });
    case 'paneOff': return setDisplay({ readingPane: 'off' });
    case 'toggleCompact': return setDisplay({ compactList: !state.settings.compactList });
    case 'toggleQuickFilter': return QuickFilter.setVisible(state.settings.quickFilterBar === false);
    case 'toggleListPhotos': return setDisplay({ listPhotos: state.settings.listPhotos === false });
    case 'fontSmall': return setDisplay({ fontSize: 'small' });
    case 'fontNormal': return setDisplay({ fontSize: 'normal' });
    case 'fontLarge': return setDisplay({ fontSize: 'large' });
    case 'fontLarger': return setDisplay({ fontSize: 'larger' });
    case 'toggleThreads':
      state.settings = await guard(() => api.saveSettings({ conversationView: !threadsOn() })) || state.settings;
      toast(threadsOn() ? t('conversationOn') : t('conversationOff'));
      return renderList();
    default: break;
  }
  // A message opened from the context menu may still be loading.
  // (Waits at most a few seconds, so a slow server never blocks the actions.)
  if (state.opening) await Promise.race([state.opening.catch(() => {}), new Promise((r) => setTimeout(r, 4000))]);
  const list = selectedMessages();
  const m = state.selected;
  if (!list.length) return undefined;
  switch (act) {
    case 'reply': return m && openCompose(replyDraft(m, false, await bodySelection()));
    case 'replyAll': return m && openCompose(replyDraft(m, true, await bodySelection()));
    case 'forward': return m && openCompose(forwardDraft(m));
    case 'editDraft': return m && editDraft(m);
    case 'print': return m && printMessage(m, 'print');
    case 'savePdf': return m && printMessage(m, 'pdf');
    case 'openWindow': return m && openMessageWindow(m.summary);
    case 'tag': return tagMenuFromToolbar();
    case 'clearTags': return clearTags(list);
    case 'flag': {
      const value = !list.every((x) => x.flagged);
      for (const x of list) { x.flagged = value; await guard(() => api.setFlags(x.accountId, x.folder, x.uid, { flagged: value })); }
      return renderList();
    }
    case 'unread':
    case 'read':
    case 'toggleRead': {
      const seen = act === 'read' || (act === 'toggleRead' && list.some((x) => !x.seen));
      for (const x of list) {
        if (x.seen === seen) continue;
        x.seen = seen;
        await guard(() => api.setFlags(x.accountId, x.folder, x.uid, { seen }));
        changeUnread(x.accountId, x.folder, seen ? -1 : 1);
      }
      return renderList();
    }
    case 'delete': {
      // Warnings first: one for the messages that go to the trash, one for
      // those deleted for good (already in the trash). Each can be
      // switched off separately.
      const forever = list.filter(deletesForever);
      const toTrash = list.filter((x) => !deletesForever(x));
      if (toTrash.length && !(await askRemoval('trash', toTrash))) return undefined;
      if (forever.length && !(await askRemoval('delete', forever))) return undefined;
      const done = [];
      const undo = [];
      for (const x of list) {
        const res = await guard(() => api.remove(x.accountId, x.folder, x.uid).then((r) => r || {}));
        if (!res) continue;
        done.push(x);
        if (!res.permanent && res.folder) undo.push({ accountId: x.accountId, back: x.folder, folder: res.folder, uid: res.uid ?? null, messageId: x.messageId || '' });
      }
      if (done.length) {
        removeMessages(done);
        if (undo.length) offerUndo(t('deletedN', { n: done.length }), undo);
        refreshCounts(done);
      }
      return undefined;
    }
    case 'junk': return markSpam(list.filter((x) => !inJunk(x)));
    case 'notJunk': return markNotSpam(list.filter(inJunk));
    case 'move': {
      if (new Set(list.map((x) => x.accountId)).size > 1) return toast(t('moveOneAccount'), true);
      const target = await chooseFolder(list[0].accountId, list.every((x) => x.folder === list[0].folder) ? list[0].folder : null);
      return target && moveMessages(list, target);
    }
    case 'archive': {
      // Every message goes to the archive folder of its own account.
      const byAccount = new Map();
      for (const x of list) {
        const target = folderWithRole(x.accountId, act);
        if (!target) { toast(t('noArchive'), true); return undefined; }
        if (!byAccount.has(target.path + '|' + x.accountId)) byAccount.set(target.path + '|' + x.accountId, { target: target.path, list: [] });
        byAccount.get(target.path + '|' + x.accountId).list.push(x);
      }
      for (const { target, list: part } of byAccount.values()) await moveMessages(part, target);
      return undefined;
    }
    case 'snooze': return snoozeMessages(list);
    case 'block': return blockSenders(list);
    case 'addSender': return addSendersToContacts(list);
    default: return undefined;
  }
}

/**
 * Print a message or save it as PDF. The page is built here (header and
 * sanitised body, see render.js) and rendered by the core.
 * @param {'print'|'pdf'} mode
 */
async function printMessage(m, mode) {
  const html = MailRender.printDocument(m, {
    remoteAllowed: state.remoteAllowed, protect: protectOn(), t, fmtAddrs, fmtDate: fmtLong, lang: document.documentElement.lang
  });
  const done = await guard(() => api.printMessage(html, mode, m.subject || t('noSubject')));
  if (done && mode === 'pdf') toast(t('pdfSaved'));
}

/**
 * Mark messages as spam: each goes to the spam folder of its account (the
 * core remembers where it came from, see "Not spam").
 */
async function markSpam(list) {
  if (!list.length) return;
  const done = [];
  const undo = [];
  for (const x of list) {
    let messageId = x.messageId;
    if (!messageId && state.selected && sameMsg(state.selected.summary, x)) messageId = state.selected.messageId;
    const res = await guard(() => api.markSpam(x.accountId, x.folder, x.uid, { messageId }).then((r) => r || {}));
    if (!res) continue;
    done.push(x);
    undo.push({ accountId: x.accountId, back: x.folder, folder: res.folder, uid: res.uid ?? null, messageId: messageId || '' });
  }
  if (done.length) {
    removeMessages(done);
    offerUndo(t('markedSpam', { n: done.length }), undo);
    refreshCounts(done);
  }
}

/** "Not spam": move messages from the spam folder back to where they came from. */
async function markNotSpam(list) {
  if (!list.length) return;
  const done = [];
  const undo = [];
  for (const x of list) {
    let messageId = x.messageId;
    if (!messageId && state.selected && sameMsg(state.selected.summary, x)) messageId = state.selected.messageId;
    const res = await guard(() => api.notSpam(x.accountId, x.folder, x.uid, { messageId }).then((r) => r || {}));
    if (!res) continue;
    done.push(x);
    undo.push({ accountId: x.accountId, back: x.folder, folder: res.folder, uid: res.uid ?? null, messageId: messageId || '' });
  }
  if (done.length) {
    removeMessages(done);
    offerUndo(t('notSpamDone', { n: done.length }), undo);
    refreshCounts(done);
  }
}

/** Ask for a folder of an account ("Move to…"); resolves to its path or null. */
function chooseFolder(accountId, exclude) {
  return new Promise((resolve) => {
    const dlg = $('#picker');
    dlg.innerHTML = `<div class="modal-head">${esc(t('moveToFolder'))}</div>
      <div class="modal-body"><select id="cf-folder" size="12" class="folder-pick"></select></div>
      <div class="modal-foot"><button id="cf-cancel">${esc(t('cancel'))}</button>
        <button id="cf-ok" class="primary">${esc(t('move'))}</button></div>`;
    const sel = $('#cf-folder', dlg);
    fillMoveSelect(sel, accountId, exclude);
    sel.querySelector('option[value=""]')?.remove();
    sel.selectedIndex = 0;
    const finish = (value) => { dlg.close(); resolve(value || null); };
    $('#cf-cancel', dlg).onclick = () => finish(null);
    $('#cf-ok', dlg).onclick = () => finish(sel.value);
    sel.ondblclick = () => finish(sel.value);
    sel.onkeydown = (e) => { if (e.key === 'Enter') finish(sel.value); };
    dlg.oncancel = () => resolve(null);
    dlg.showModal();
    sel.focus();
  });
}

/**
 * Context menu of a row in the message list: the actions of the reading
 * pane's toolbar (and of its "more" menu). A row that is not selected
 * becomes the selection first, as in Thunderbird and Apple Mail.
 */
function rowMenu(e, row, index) {
  e.preventDefault();
  if (!state.sel.has(row.key)) {
    state.sel = new Set([row.key]);
    state.anchor = index;
    markSelection();
    openMessage(row.latest);
  }
  const list = selectedMessages();
  const single = state.sel.size === 1;
  const m = row.latest;
  const act = (name) => () => messageAction(name);
  const isDraft = single && state.folders[m.accountId]?.find((f) => f.path === m.folder)?.role === 'drafts';
  const junk = list.every(inJunk);
  const oneAccount = new Set(list.map((x) => x.accountId)).size === 1;
  const items = [];
  if (single) {
    if (isDraft) items.push({ icon: 'edit', label: t('editDraft'), action: act('editDraft') });
    items.push(
      { icon: 'reply', label: t('reply'), action: act('reply') },
      { icon: 'replyAll', label: t('replyAll'), action: act('replyAll') },
      { icon: 'forward', label: t('forward'), action: act('forward') },
      { icon: 'window', label: t('openInWindow'), action: () => openMessageWindow(m) },
      '-'
    );
  }
  items.push(
    list.some((x) => !x.seen)
      ? { icon: 'read', label: t('markRead'), action: act('read') }
      : { icon: 'unread', label: t('markUnread'), action: act('unread') },
    { icon: 'flag', label: t('toggleFlag'), action: act('flag') },
    // Tags: a second menu at the same place (see tags.js).
    { icon: 'tag', label: `${t('tags')}…`, action: () => tagMenu({ preventDefault() {}, clientX: e.clientX, clientY: e.clientY }, list) },
    { icon: 'clock', label: `${t('snooze')}…`, action: act('snooze') },
    { icon: 'archive', label: t('archive'), action: act('archive') },
    junk ? { icon: 'notJunk', label: t('notSpam'), action: act('notJunk') } : { icon: 'junk', label: t('markSpam'), action: act('junk') }
  );
  if (oneAccount) items.push({ icon: 'move', label: `${t('moveToFolder')}…`, action: act('move') });
  if (single) {
    items.push('-',
      { icon: 'print', label: t('print'), action: act('print') },
      { icon: 'pdf', label: t('savePdf'), action: act('savePdf') });
  }
  items.push('-',
    { icon: 'personAdd', label: t('addToContacts'), action: act('addSender') },
    { icon: 'block', label: t('blockSender'), action: act('block') });
  items.push('-', { icon: 'trash', label: t('delete'), danger: true, action: act('delete') });
  contextMenu(e, items);
}

/** Open a message in a window of its own (double-click, Enter). */
function openMessageWindow(summary) {
  guard(() => api.openMessageWindow(summary.accountId, summary.folder, summary.uid));
}

/**
 * Reply/forward requested by a message window: the composer lives in this
 * window, so the message is fetched again here.
 */
async function composeFor({ kind, accountId, folder, uid, selection }) {
  const msg = await guard(() => api.get(accountId, folder, uid, { markSeen: false }));
  if (!msg) return;
  const m = { ...msg, summary: { accountId, folder, uid } };
  if (kind === 'forward') openCompose(forwardDraft(m));
  else openCompose(replyDraft(m, kind === 'replyAll', selection));
}

/**
 * The text marked in the message shown in the reading pane ({html, text}),
 * or null. A reply then quotes only that passage (like Apple Mail and
 * Thunderbird).
 */
async function bodySelection() {
  const url = $('#msg-body')?.getAttribute('src') || '';
  return url ? api.bodySelection(url).catch(() => null) : null;
}

/** Save settings, accounts and groups to a file (no passwords). */
async function backupSettings() {
  if (await guard(() => api.backup())) toast(t('backupSaved'));
}

/** Restore a backup; restored accounts need their password / sign-in. */
async function restoreSettings() {
  const res = await guard(() => api.restore());
  if (!res) return;
  state.settings = await api.getSettings();
  applyLanguage();
  await loadSidebar();
  renderGroupSwitch();
  toast(t('backupRestored', { n: res.accounts }));
  if (state.accounts.length && !state.current) await openGroupStart(activeGroup());
}

/** Remove messages from the list and open the next one. */
function removeMessages(list) {
  rememberRemoved(list);
  const keys = new Set(list.map(msgKey));
  const index = Math.max(0, currentRowIndex());
  state.messages = state.messages.filter((x) => !keys.has(msgKey(x)));
  state.total = Math.max(0, state.total - list.length);
  state.sel.clear();
  const wasOpen = state.selected && keys.has(msgKey(state.selected.summary));
  if (wasOpen) state.selected = null;
  renderList();
  renderMessage();
  if (wasOpen || !state.selected) {
    const next = state.rows[index] || state.rows[index - 1];
    if (next) selectRowAt(state.rows.indexOf(next));
  }
}

/** "Remind me": move messages into the snooze folder until the chosen time. */
async function snoozeMessages(list) {
  const at = await chooseTime(t('snooze'));
  if (!at) return;
  const done = [];
  for (const x of list) {
    let messageId = x.messageId;
    if (!messageId && state.selected && sameMsg(state.selected.summary, x)) messageId = state.selected.messageId;
    const ok = await guard(() => api.snooze(x.accountId, x.folder, x.uid, at, { messageId, subject: x.subject }).then(() => true));
    if (ok) done.push(x);
  }
  if (done.length) {
    removeMessages(done);
    toast(t('snoozedUntil', { time: fmtLong(new Date(at).toISOString()) }));
    loadScheduled();
    refreshCounts(done);
  }
}

/* ------------------------------------------------------------------ */
/* Account setup                                                       */
/* ------------------------------------------------------------------ */

/** Choices for emptying trash / junk automatically (days; 0 = never). */
const CLEANUP_DAYS = [0, 7, 14, 30, 60, 90, 180, 365];

/** Show the account dialog for a new or an existing account. */
function openAccountDialog(existing) {
  const P = state.info.providers;
  const acc = existing ? structuredClone(existing) : { provider: 'imap' };
  const dlg = $('#modal');
  dlg.innerHTML = `
    <div class="modal-head">${esc(existing ? t('editAccount') : t('addAccount'))}</div>
    <div class="modal-body">
      <label class="field">${esc(t('accountType'))} <select name="provider" ${existing ? 'disabled' : ''}>
        ${Object.entries(P).map(([k, p]) => `<option value="${k}">${esc(providerLabel(k, p))}</option>`).join('')}</select></label>
      <label class="field">${esc(t('email'))} <input name="email" type="email" placeholder="name@example.com"></label>
      <!-- Result of the automatic setup (autoconfig / autodiscover) -->
      <p class="hint auto-status hidden" id="auto-status" role="status"></p>
      <label class="field">${esc(t('accountName'))} <input name="label" placeholder="${esc(t('accountNamePh'))}"></label>
      <label class="field">${esc(t('senderName'))} <input name="name" placeholder="${esc(t('senderNamePh'))}"></label>
      <div class="field"><span>${esc(t('accountColor'))}</span><div class="swatches" role="radiogroup" aria-label="${esc(t('accountColor'))}">
        ${ACCOUNT_COLORS.map(([c, name]) => `<label class="swatch${c ? '' : ' default'}" title="${esc(t(name))}">
          <input type="radio" name="color" value="${c}" aria-label="${esc(t(name))}"><span></span></label>`).join('')}</div></div>
      <label class="field">${esc(t('pageSize'))} <select name="pageSize">
        ${PAGE_SIZES.map((n) => `<option value="${n}">${n === 'all' ? esc(t('pageSizeAll')) : n}</option>`).join('')}</select></label>
      <label class="field">${esc(t('group'))} <select name="groupId">
        <option value="">${esc(t('noGroup'))}</option>
        ${groups().map((g) => `<option value="${esc(g.id)}">${esc(g.name)}</option>`).join('')}</select></label>
      <label class="field" id="api-row">${esc(t('connection'))} <select name="api"></select></label>
      <label class="field">${esc(t('signIn'))} <select name="authType"></select></label>
      <label class="field" id="pw-row"><span id="pw-label">${esc(t('password'))}</span> <input name="password" type="password" placeholder="${existing ? esc(t('unchanged')) : ''}"></label>
      <p class="hint" id="auth-hint"></p>
      <!-- Shown when browser sign-in is chosen but no client ID is configured -->
      <div id="client-id-box" class="notice hidden">
        <p class="hint">${esc(t('needClientId'))}</p>
        <label class="field"><span id="client-id-label">Client ID</span> <input name="clientId" autocomplete="off" spellcheck="false"></label>
        <label class="field hidden" id="client-secret-row">Client Secret <input name="clientSecret" type="password" autocomplete="off"></label>
        <button type="button" id="a-guide" class="link">${esc(t('setupGuide'))}</button>
      </div>
      <details id="identity-box">
        <summary>${esc(t('signaturesAndAddresses'))}</summary>
        <label class="field">${esc(t('signature'))} <textarea name="signature" rows="3"></textarea></label>
        <fieldset><legend>${esc(t('moreAddresses'))}</legend>
          <p class="hint">${esc(t('aliasHint'))}</p>
          <div id="id-list" class="stack"></div>
          <button type="button" id="id-add" class="ab-more">${icon('add')}<span>${esc(t('addAddress'))}</span></button>
        </fieldset>
      </details>
      <details id="cleanup-box">
        <summary>${esc(t('cleanupAndStorage'))}</summary>
        <label class="field">${esc(t('emptyTrashAfter'))} <select name="cleanTrash">${CLEANUP_DAYS.map((d) => `<option value="${d}">${esc(d ? t('nDays', { n: d }) : t('never'))}</option>`).join('')}</select></label>
        <label class="field">${esc(t('emptyJunkAfter'))} <select name="cleanJunk">${CLEANUP_DAYS.map((d) => `<option value="${d}">${esc(d ? t('nDays', { n: d }) : t('never'))}</option>`).join('')}</select></label>
        ${existing ? `<div class="row"><span id="a-quota" class="hint"></span><span class="spacer"></span>
          <button type="button" id="a-cleanup">${icon('cleanup')}<span>${esc(t('cleanupNow'))}</span></button></div>` : ''}
      </details>
      <details id="advanced">
        <summary>${esc(t('serverSettings'))}</summary>
        <fieldset><legend>${esc(t('incoming'))} (<span id="proto"></span>)</legend>
          <div class="grid3"><input name="inHost" placeholder="${esc(t('host'))}"><input name="inPort" type="number" placeholder="${esc(t('port'))}">
          <select name="inSecure"><option value="1">SSL/TLS</option><option value="0">STARTTLS</option></select></div>
          <label class="field">${esc(t('username'))} <input name="username" placeholder="${esc(t('sameAsEmail'))}"></label>
          <label id="pop-del" class="hint"><input type="checkbox" name="deleteFromServer"> ${esc(t('deleteFromServer'))}</label>
        </fieldset>
        ${existing ? '' : `<button type="button" id="a-discover" class="link">${icon('search')}<span>${esc(t('autoDetect'))}</span></button>`}
        <!-- JMAP accounts send through JMAP itself: no SMTP server -->
        <fieldset id="smtp-box"><legend>${esc(t('outgoing'))} (SMTP)</legend>
          <div class="grid3"><input name="smtpHost" placeholder="${esc(t('host'))}"><input name="smtpPort" type="number" placeholder="${esc(t('port'))}">
          <select name="smtpSecure"><option value="1">SSL/TLS</option><option value="0">STARTTLS</option></select></div>
        </fieldset>
      </details>
    </div>
    <div class="modal-foot">
      ${existing ? `<button id="a-delete" class="danger">${icon('trash')}<span>${esc(t('removeAccount'))}</span></button>` : ''}
      ${existing ? `<button id="a-reauth" class="hidden">${icon('key')}<span>${esc(t('signInAgain'))}</span></button>` : ''}<span class="spacer"></span>
      <button id="a-cancel">${esc(t('cancel'))}</button><button id="a-save" class="primary">${esc(existing ? t('save') : t('add'))}</button>
    </div>`;

  const f = (n) => $(`[name="${n}"]`, dlg);
  /** OAuth client ID currently configured for an identity provider. */
  // Release builds contain built-in ids (state.info.builtIn), so users
  // normally never see the client-ID box.
  const clientIdOf = (prov) => state.info.builtIn?.[prov] ||
    (prov === 'google' ? state.settings.oauth.googleClientId : state.settings.oauth.microsoftClientId);
  const updateAuth = () => {
    const key = f('provider').value;
    const p = P[key];
    // The Graph / Gmail API work with browser sign-in only and need no servers.
    const viaApi = !!f('api').value;
    if (viaApi) f('authType').value = 'oauth2';
    f('authType').disabled = viaApi;
    $('#advanced', dlg).classList.toggle('hidden', viaApi);
    const oauthSel = f('authType').value === 'oauth2';
    $('#pw-row', dlg).classList.toggle('hidden', oauthSel);
    // JMAP: the password field takes an API token when that is chosen.
    $('#pw-label', dlg).textContent = f('authType').value === 'token' ? t('apiToken') : t('password');
    // Microsoft hints: Exchange Online accepts only browser sign-in; for
    // Outlook.com password sign-in is switched off and app passwords may
    // no longer work, so browser sign-in is recommended.
    let hint;
    if (key === 'exchange') hint = `${t('exchangeOAuthOnly')} ${t('oauthHint')}`;
    else if (key === 'outlook') hint = (oauthSel ? t('oauthHint') : t('outlookPwHint')) + ' ' + (viaApi ? t('graphHint') : t('outlookImapHint'));
    else if (key === 'fastmail') hint = t('fastmailHint');
    else if (p.protocol === 'jmap') hint = t('jmapHint');
    else if (oauthSel) hint = t('oauthHint');
    else hint = key === 'icloud' || key === 'gmail' ? t('appPwHint') : (p.custom ? t('customHint') : '');
    $('#auth-hint', dlg).textContent = hint;
    // Ask for the client ID right here instead of failing later.
    const needId = oauthSel && !clientIdOf(p.oauthProvider);
    $('#client-id-box', dlg).classList.toggle('hidden', !needId);
    $('#client-id-label', dlg).textContent = `${p.oauthProvider === 'google' ? 'Google' : 'Microsoft'} Client ID`;
    $('#client-secret-row', dlg).classList.toggle('hidden', p.oauthProvider !== 'google');
    $('#a-reauth', dlg)?.classList.toggle('hidden', !(existing && oauthSel && existing.authType === 'oauth2'));
  };
  const fill = (key, keepServers) => {
    const p = P[key];
    const authLabel = { oauth2: t('oauth'), token: t('apiToken'), password: t('passwordAuth') };
    f('authType').innerHTML = p.auth.map((a) => `<option value="${a}">${esc(authLabel[a] || a)}</option>`).join('');
    // Connection type: IMAP/SMTP or the provider's own web API.
    const apiName = p.oauthProvider === 'microsoft' ? 'graph' : p.oauthProvider === 'google' ? 'gmail' : '';
    f('api').innerHTML = `<option value="">IMAP / SMTP</option>` +
      (apiName ? `<option value="${apiName}">${esc(apiName === 'graph' ? t('viaGraph') : t('viaGmailApi'))}</option>` : '');
    $('#api-row', dlg).classList.toggle('hidden', !apiName);
    $('#proto', dlg).textContent = p.protocol.toUpperCase();
    $('#pop-del', dlg).classList.toggle('hidden', p.protocol !== 'pop3');
    // JMAP: server name or URL of the session resource; no SMTP server.
    const jmap = p.protocol === 'jmap';
    $('#smtp-box', dlg).classList.toggle('hidden', jmap);
    f('inHost').placeholder = jmap ? t('jmapHostPh') : t('host');
    if (!keepServers) {
      f('inHost').value = p.incoming.host; f('inPort').value = p.incoming.port; f('inSecure').value = p.incoming.secure ? '1' : '0';
      f('smtpHost').value = p.smtp.host; f('smtpPort').value = p.smtp.port; f('smtpSecure').value = p.smtp.secure ? '1' : '0';
    }
    $('#advanced', dlg).open = !!p.custom;
    updateAuth();
  };
  f('provider').onchange = () => fill(f('provider').value);
  f('authType').onchange = updateAuth;
  f('api').onchange = updateAuth;
  $('#a-guide', dlg).onclick = () => api.openExternal(GUIDE_URL);
  /*
   * Automatic setup: a known provider gets its preset at once; for other
   * domains the settings are looked up (autoconfig.js: the provider's
   * configuration file, Thunderbird's provider database, the domain's mail
   * servers, Autodiscover, DNS SRV records, common server names). The
   * result fills the dialog and can still be changed.
   */
  let discovery = 0;
  let serversTouched = false;
  // The account type was set by the detection (not by the user): a changed
  // address may look it up again and replace it.
  let autoChosen = false;
  ['inHost', 'inPort', 'inSecure', 'smtpHost', 'smtpPort', 'smtpSecure', 'username'].forEach((n) => f(n).addEventListener('input', () => { serversTouched = true; }));
  f('provider').addEventListener('change', () => { serversTouched = false; autoChosen = false; });
  const autoStatus = (text, kind = '') => {
    const el = $('#auto-status', dlg);
    el.textContent = text;
    el.className = `hint auto-status ${kind}`.trim();
    el.classList.toggle('hidden', !text);
  };
  const SOURCES = { autoconfig: 'srcAutoconfig', ispdb: 'srcIspdb', mx: 'srcMx', autodiscover: 'srcAutodiscover', srv: 'srcSrv', guess: 'srcGuess' };
  const applyDiscovery = (r) => {
    const email = f('email').value.trim();
    const preset = r.provider && P[r.provider] ? r.provider : r.protocol === 'pop3' ? 'pop3' : r.protocol === 'jmap' ? 'jmap' : 'imap';
    f('provider').value = preset;
    fill(preset);
    if (r.incoming) {
      f('inHost').value = r.incoming.host; f('inPort').value = r.incoming.port; f('inSecure').value = r.incoming.secure ? '1' : '0';
    }
    if (r.smtp?.host) {
      f('smtpHost').value = r.smtp.host; f('smtpPort').value = r.smtp.port; f('smtpSecure').value = r.smtp.secure ? '1' : '0';
    }
    f('username').value = r.username && r.username.toLowerCase() !== email.toLowerCase() ? r.username : '';
    serversTouched = false;
    autoChosen = true;
    const what = r.incoming ? `${r.incoming.host}${r.smtp?.host ? ` / ${r.smtp.host}` : ''}` : providerLabel(preset, P[preset]);
    autoStatus(t('autoFound', { what, source: t(SOURCES[r.source] || 'srcAutoconfig') }), 'ok');
  };
  const discover = async (force) => {
    const email = f('email').value.trim();
    const my = ++discovery;
    if (existing || !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) { autoStatus(''); return; }
    const guess = await api.guessProvider(email);
    if (my !== discovery) return;
    if (guess) {
      if (guess !== f('provider').value) { f('provider').value = guess; fill(guess); }
      autoChosen = true;
      autoStatus('');
      return;
    }
    // A provider chosen by hand with its own servers (not a custom one) is kept.
    if (!force && ((!P[f('provider').value]?.custom && !autoChosen) || serversTouched)) return;
    autoStatus(t('autoSearching'), 'busy');
    const r = await api.discoverAccount(email).catch(() => null);
    if (my !== discovery || f('email').value.trim() !== email) return;
    if (!r) {
      // An earlier detection's provider does not fit this address.
      if (autoChosen && !P[f('provider').value]?.custom) { f('provider').value = 'imap'; fill('imap'); }
      autoChosen = false;
      autoStatus(t('autoNotFound'), 'warn');
      $('#advanced', dlg).open = true;
      return;
    }
    if (!force && serversTouched) { autoStatus(''); return; }
    applyDiscovery(r);
  };
  f('email').onchange = () => discover(false);
  $('#a-discover', dlg)?.addEventListener('click', () => discover(true));

  // Populate (new accounts join the group currently shown in the sidebar)
  if (!existing && activeGroup() !== 'all') f('groupId').value = activeGroup();
  f('provider').value = acc.provider;
  fill(acc.provider, !!existing);
  // Colour swatches: each shows its colour (set through the DOM, see above).
  dlg.querySelectorAll('.swatch input').forEach((r) => { if (r.value) r.nextElementSibling.style.background = r.value; });
  (dlg.querySelector(`.swatch input[value="${accountColor(acc)}"]`) || dlg.querySelector('.swatch input')).checked = true;
  f('pageSize').value = String(pageSizeOf(acc));
  if (existing) {
    f('label').value = acc.label || '';
    f('groupId').value = acc.groupId || '';
    f('name').value = acc.name || ''; f('email').value = acc.email || ''; f('username').value = acc.username || '';
    f('api').value = acc.api || '';
    f('authType').value = acc.authType;
    f('inHost').value = acc.incoming.host; f('inPort').value = acc.incoming.port; f('inSecure').value = acc.incoming.secure ? '1' : '0';
    f('smtpHost').value = acc.smtp.host; f('smtpPort').value = acc.smtp.port; f('smtpSecure').value = acc.smtp.secure ? '1' : '0';
    f('deleteFromServer').checked = !!acc.deleteFromServer;
    updateAuth();
  }

  /* --- Signature, further addresses (aliases), cleaning up --- */
  f('signature').value = acc.signature || '';
  const identities = structuredClone(acc.identities || []);
  const renderIdentities = () => {
    const box = $('#id-list', dlg);
    box.innerHTML = '';
    identities.forEach((x, i) => {
      const row = document.createElement('div');
      row.className = 'identity-row';
      row.innerHTML = `<div class="row"><input data-k="name" placeholder="${esc(t('senderName'))}">
          <input data-k="email" type="email" placeholder="alias@example.com">
          <button type="button" class="icon-btn danger" title="${esc(t('remove'))}">${icon('trash')}</button></div>
        <textarea data-k="signature" rows="2" placeholder="${esc(t('signature'))}"></textarea>`;
      row.querySelectorAll('[data-k]').forEach((el) => { el.value = x[el.dataset.k] || ''; el.oninput = () => { x[el.dataset.k] = el.value; }; });
      $('button', row).onclick = () => { identities.splice(i, 1); renderIdentities(); };
      box.append(row);
    });
  };
  $('#id-add', dlg).onclick = () => { identities.push({ id: uid(), name: f('name').value.trim(), email: '', signature: f('signature').value }); renderIdentities(); };
  renderIdentities();
  f('cleanTrash').value = String(acc.cleanup?.trash || 0);
  f('cleanJunk').value = String(acc.cleanup?.junk || 0);
  if (existing) {
    // Storage used on the server (IMAP servers with QUOTA).
    api.quota(acc.id).then((q) => {
      if (q?.limit) $('#a-quota', dlg).textContent = t('quotaInfo', { used: fmtSize(q.used), limit: fmtSize(q.limit), pct: Math.round((q.used / q.limit) * 100) });
    }).catch(() => {});
    $('#a-cleanup', dlg).onclick = async () => {
      await guard(() => api.saveAccount({ id: acc.id, cleanup: { trash: Number(f('cleanTrash').value), junk: Number(f('cleanJunk').value) } }));
      if (!Number(f('cleanTrash').value) && !Number(f('cleanJunk').value)) { toast(t('cleanupChooseDays'), true); return; }
      const n = await guard(() => api.cleanup(acc.id));
      if (n !== undefined) { toast(t('cleanedN', { n })); refreshAll(); }
    };
  }

  /** Store the client ID typed into the dialog in the settings. */
  const saveClientId = async (prov) => {
    const id = f('clientId').value.trim();
    if (!id) { toast(t('needClientId'), true); f('clientId').focus(); return false; }
    const oauthCfg = { ...state.settings.oauth };
    if (prov === 'google') { oauthCfg.googleClientId = id; oauthCfg.googleClientSecret = f('clientSecret').value.trim(); }
    else oauthCfg.microsoftClientId = id;
    state.settings = await guard(() => api.saveSettings({ oauth: oauthCfg })) || state.settings;
    return !!clientIdOf(prov);
  };

  // "Sign in again" runs the browser sign-in even though a token is stored.
  let forceSignIn = false;
  if (existing) $('#a-reauth', dlg).onclick = () => { forceSignIn = true; $('#a-save', dlg).click(); };

  $('#a-cancel', dlg).onclick = () => dlg.close();
  if (existing) {
    $('#a-delete', dlg).onclick = async () => {
      if (!confirm(t('confirmRemove', { name: accountLabel(acc) }))) return;
      await guard(() => api.deleteAccount(acc.id));
      const shown = state.current?.accountId === acc.id || state.current?.accountIds?.includes(acc.id);
      dlg.close();
      await loadSidebar();
      // Leave a mailbox of the removed account, and a unified inbox that now
      // has fewer than two accounts.
      if (shown || (state.current?.type === 'unified' && !hasUnified(state.current.groupId))) await openGroupStart(activeGroup());
    };
  }
  $('#a-save', dlg).onclick = async () => {
    const key = f('provider').value;
    const p = P[key];
    const record = {
      id: acc.id,
      provider: key,
      protocol: p.protocol,
      oauthProvider: p.oauthProvider,
      label: f('label').value.trim(),
      color: dlg.querySelector('.swatch input:checked')?.value || '',
      groupId: f('groupId').value || null,
      pageSize: f('pageSize').value === 'all' ? 'all' : Number(f('pageSize').value),
      name: f('name').value.trim(),
      email: f('email').value.trim(),
      username: f('username').value.trim(),
      authType: f('api').value ? 'oauth2' : f('authType').value,
      api: f('api').value,
      deleteFromServer: f('deleteFromServer').checked,
      signature: f('signature').value.trim(),
      identities: identities.filter((x) => /^[^@\s]+@[^@\s]+$/.test(String(x.email || '').trim())),
      cleanup: { trash: Number(f('cleanTrash').value), junk: Number(f('cleanJunk').value) },
      incoming: { host: f('inHost').value.trim(), port: Number(f('inPort').value), secure: f('inSecure').value === '1' },
      smtp: { host: f('smtpHost').value.trim(), port: Number(f('smtpPort').value), secure: f('smtpSecure').value === '1' }
    };
    if (!/^[^@\s]+@[^@\s]+$/.test(record.email)) { toast(t('invalidEmail'), true); return; }
    if (!record.api && (!record.incoming.host || (p.protocol !== 'jmap' && !record.smtp.host))) { toast(t('needHosts'), true); $('#advanced', dlg).open = true; return; }

    if (record.authType === 'oauth2' && !clientIdOf(p.oauthProvider) && !(await saveClientId(p.oauthProvider))) return;

    const btn = $('#a-save', dlg);
    btn.disabled = true; btn.textContent = t('checking');
    const ok = await guard(async () => {
      if (record.authType === 'oauth2') {
        // Re-run the browser sign-in for new accounts, when switching the
        // method or when the user explicitly asked to sign in again.
        // Microsoft issues Graph and Outlook (IMAP) tokens separately, so a
        // change of the connection type needs a new sign-in as well.
        const apiChanged = record.oauthProvider === 'microsoft' && (existing?.api || '') !== record.api;
        if (!existing || existing.authType !== 'oauth2' || !existing.hasSecret || forceSignIn || apiChanged) {
          // Microsoft signs in in an own window, Google in the browser.
          if (record.oauthProvider !== 'microsoft') toast(t('completeSignIn'));
          const signed = await api.oauthSignIn(record.oauthProvider, record.email, record.api);
          record.secret = signed.secret;
          // XOAUTH2 must use the address of the account actually chosen in
          // the browser - it may differ from what was typed (aliases,
          // another account picked on the Microsoft page).
          if (signed.email && signed.email !== record.email.toLowerCase()) {
            record.username = signed.email;
            f('username').value = signed.email;
            toast(t('signedInAs', { email: signed.email }));
          }
        }
      } else if (f('password').value || !existing) {
        record.secret = f('password').value;
      }
      record.id = await api.saveAccount(record);
      if (record.secret !== undefined) acc.hasSecret = true;
      await api.testAccount(record.id);
      return true;
    });
    forceSignIn = false;
    btn.disabled = false; btn.textContent = existing ? t('save') : t('add');
    // A changed number of messages per load applies to the open list at
    // once (it was saved even when the connection test failed).
    const sizeChanged = () => existing && state.current?.type === 'folder' && state.current.accountId === record.id &&
      pageSizeOf(existing) !== record.pageSize;
    if (ok) {
      dlg.close();
      toast(t('accountReady'));
      await loadSidebar();
      // The account may have joined or left the group that is shown, so the
      // unified inbox may have appeared or disappeared.
      if (!state.current || state.current.type === 'unified' || !hasUnified(activeGroup())) await openGroupStart(activeGroup());
      else if (sizeChanged()) await loadMessages();
    }
    else if (record.id) {
      // Keep the account so the user can fix the settings, but tell them
      // (for existing accounts the error itself was shown already). The
      // sidebar is reloaded either way: the password may have been saved.
      if (!existing) { acc.id = record.id; toast(t('testFailed'), true); }
      await loadSidebar();
      if (sizeChanged()) await loadMessages();
    }
  };
  dlg.showModal();
}

/* ------------------------------------------------------------------ */
/* Account groups                                                      */
/* ------------------------------------------------------------------ */

/** Online setup guide for OAuth2 (README section in the repository). */
const GUIDE_URL = 'https://github.com/Chrisski333/Mails#oauth2-setup-gmail-outlookcom-microsoft-365';

/**
 * Manage account groups: create, rename, delete and assign accounts.
 * Every group automatically gets its own unified inbox in the sidebar.
 */
function openGroupsDialog() {
  // Work on copies; nothing is stored before "Save".
  let list = structuredClone(groups());
  const assign = Object.fromEntries(state.accounts.map((a) => [a.id, a.groupId || '']));
  const dlg = $('#modal');
  dlg.innerHTML = `
    <div class="modal-head">${esc(t('manageGroups'))}</div>
    <div class="modal-body">
      <fieldset><legend>${esc(t('groups'))}</legend>
        <div id="g-list" class="stack"></div>
        <div class="row"><input name="newGroup" placeholder="${esc(t('groupNamePh'))}">
          <button id="g-add">${icon('add')}<span>${esc(t('newGroup'))}</span></button></div>
      </fieldset>
      <fieldset><legend>${esc(t('accounts'))}</legend><div id="g-accounts" class="stack"></div></fieldset>
    </div>
    <div class="modal-foot"><span class="spacer"></span>
      <button id="g-cancel">${esc(t('cancel'))}</button><button id="g-save" class="primary">${esc(t('save'))}</button></div>`;

  const render = () => {
    // Group names (editable) with a delete button each
    $('#g-list', dlg).innerHTML = list.map((g, i) => `<div class="row">
        <input data-i="${i}" class="g-name" value="${esc(g.name)}">
        <button class="icon-btn danger g-del" data-i="${i}" title="${esc(t('remove'))}">${icon('trash')}</button></div>`).join('');
    dlg.querySelectorAll('.g-name').forEach((inp) => { inp.oninput = () => { list[+inp.dataset.i].name = inp.value; renderAccounts(); }; });
    dlg.querySelectorAll('.g-del').forEach((b) => {
      b.onclick = () => {
        const g = list[+b.dataset.i];
        if (!confirm(t('confirmDeleteGroup', { name: g.name }))) return;
        list.splice(+b.dataset.i, 1);
        for (const id of Object.keys(assign)) if (assign[id] === g.id) assign[id] = '';
        render();
      };
    });
    renderAccounts();
  };
  // One group selector per account
  const renderAccounts = () => {
    $('#g-accounts', dlg).innerHTML = state.accounts.map((a) => `<label class="field">
        <span title="${esc(a.email)}">${esc(accountLabel(a))} <span class="muted">${esc(a.email)}</span></span>
        <select data-acc="${esc(a.id)}"><option value="">${esc(t('noGroup'))}</option>
          ${list.map((g) => `<option value="${esc(g.id)}" ${assign[a.id] === g.id ? 'selected' : ''}>${esc(g.name || '…')}</option>`).join('')}
        </select></label>`).join('');
    dlg.querySelectorAll('[data-acc]').forEach((sel) => { sel.onchange = () => { assign[sel.dataset.acc] = sel.value; }; });
  };
  $('#g-add', dlg).onclick = () => {
    const name = $('[name="newGroup"]', dlg).value.trim();
    if (!name) { $('[name="newGroup"]', dlg).focus(); return; }
    list.push({ id: uid(), name });
    $('[name="newGroup"]', dlg).value = '';
    render();
  };
  $('[name="newGroup"]', dlg).onkeydown = (e) => { if (e.key === 'Enter') { e.preventDefault(); $('#g-add', dlg).click(); } };
  $('#g-cancel', dlg).onclick = () => dlg.close();
  $('#g-save', dlg).onclick = async () => {
    list = list.map((g) => ({ ...g, name: g.name.trim() })).filter((g) => g.name);
    const valid = new Set(list.map((g) => g.id));
    const mapping = Object.fromEntries(Object.entries(assign).map(([id, g]) => [id, valid.has(g) ? g : null]));
    const ok = await guard(async () => {
      state.settings = await api.saveSettings({ groups: list });
      await api.setAccountGroups(mapping);
      return true;
    });
    if (!ok) return;
    dlg.close();
    await loadSidebar();
    // Group membership may have changed: show the start mailbox again.
    await switchGroup(activeGroup());
  };
  render();
  dlg.showModal();
}

/* ------------------------------------------------------------------ */
/* Folder management (context menu)                                    */
/* ------------------------------------------------------------------ */

/** Show a small context menu at the mouse position. items: [{label, icon, action, danger}] or '-' */
function contextMenu(e, items) {
  e.preventDefault();
  closeContextMenu();
  const menu = document.createElement('div');
  menu.id = 'ctx-menu';
  for (const it of items) {
    if (it === '-') { menu.append(Object.assign(document.createElement('hr'), {})); continue; }
    const b = document.createElement('button');
    b.className = it.danger ? 'danger' : '';
    b.disabled = !!it.disabled;
    // A tag shows its colour instead of an icon, and a check mark when set.
    b.innerHTML = `${it.swatch ? `<span class="tag-swatch" data-color="${esc(it.swatch)}"></span>` : icon(it.icon || 'folder')}<span>${esc(it.label)}</span>` +
      (it.checked ? icon('check', 'ctx-check') : '');
    if (it.swatch) applyTagColors(b);
    b.onclick = () => { closeContextMenu(); it.action(); };
    menu.append(b);
  }
  // A modal dialog lies in the browser's top layer, above everything in the
  // page: a menu opened from inside one (e.g. "Export" in the address book)
  // has to be placed in that dialog, or it would be hidden behind it.
  (e.target?.closest?.('dialog[open]') || document.body).append(menu);
  const r = menu.getBoundingClientRect();
  menu.style.left = `${Math.max(4, Math.min(e.clientX, window.innerWidth - r.width - 4))}px`;
  menu.style.top = `${Math.max(4, Math.min(e.clientY, window.innerHeight - r.height - 4))}px`;
  setTimeout(() => document.addEventListener('mousedown', outsideClose), 0);
}
function outsideClose(e) { if (!e.target.closest('#ctx-menu')) closeContextMenu(); }
function closeContextMenu() {
  $('#ctx-menu')?.remove();
  document.removeEventListener('mousedown', outsideClose);
}

/** Context menu of a folder in the sidebar. */
function folderMenu(e, acc, f) {
  const own = f.role === 'folder';
  contextMenu(e, [
    { label: t('openInNewWindow'), icon: 'window', action: () => guard(() => api.openMainWindow({ type: 'folder', accountId: acc.id, folder: f.path })) },
    '-',
    { label: t('newSubfolder'), icon: 'folderAdd', action: () => createFolderIn(acc.id, f.path) },
    ...(own ? [
      { label: t('renameFolder'), icon: 'edit', action: () => renameFolderOf(acc.id, f) },
      { label: t('deleteFolder'), icon: 'trash', danger: true, action: () => deleteFolderOf(acc.id, f) }
    ] : []),
    '-',
    { label: t('markAllRead'), icon: 'read', action: () => markFolderRead(acc.id, f) },
    { label: t('folderAttachments'), icon: 'attach', action: async () => {
      const shown = state.current?.type === 'folder' && state.current.accountId === acc.id && state.current.folder === f.path;
      if (!shown) await openFolder(acc.id, f);
      openFolderAttachments();
    } },
    // Keep every message of the folder (with attachments) on this computer.
    ...(acc.protocol === 'pop3' ? [] : [(acc.offlineFolders || []).includes(f.path)
      ? { label: t('offlineKeepStop'), icon: 'check', action: () => setOfflineFolder(acc, f, false) }
      : { label: t('offlineKeep'), icon: 'download', disabled: state.settings.offlineCache === false, action: () => setOfflineFolder(acc, f, true) }]),
    { label: t('importMessages'), icon: 'import', action: () => importMessagesInto(acc.id, f.path) },
    { label: t('exportFolder'), icon: 'export', action: () => exportFolder(acc.id, f.path, folderName(f)) },
    // Trash folders: delete everything in them for good (after a warning).
    ...(f.role === 'trash' ? ['-', { label: t('emptyTrash'), icon: 'trash', danger: true, action: () => emptyTrashOf(acc, f) }] : []),
    '-',
    ...folderMoveItems(acc.id, f.path)
  ]);
}

/** Context menu of an account header. */
function accountMenu(e, acc) {
  contextMenu(e, [
    { label: t('newFolder'), icon: 'folderAdd', action: () => createFolderIn(acc.id, '') },
    { label: t('editAccount'), icon: 'edit', action: () => openAccountDialog(acc) },
    { label: t('vacation'), icon: 'away', action: () => openVacationDialog(acc) },
    // Fastmail masked addresses (masked.js); other JMAP servers answer
    // "not supported" inside the dialog
    ...(maskedPossible(acc) ? [{ label: t('maskedAddresses'), icon: 'mask', action: () => openMaskedDialog(acc) }] : []),
    { label: t('exportAccount'), icon: 'export', action: () => exportFolder(acc.id, null, accountLabel(acc)) },
    '-',
    ...blockMoveItems(accountKey(acc.id))
  ]);
}

async function createFolderIn(accountId, parent) {
  const name = await askText(t('newFolder'), '', t('add'));
  if (!name) return;
  if (await guard(() => api.createFolder(accountId, parent, name).then(() => true))) {
    toast(t('folderCreated', { name }));
    await refreshCounts([{ accountId }]);
  }
}

async function renameFolderOf(accountId, f) {
  const name = await askText(t('renameFolder'), f.name, t('save'));
  if (!name || name === f.name) return;
  const newPath = await guard(() => api.renameFolder(accountId, f.path, name));
  if (newPath === undefined) return;
  const wasOpen = state.current?.type === 'folder' && state.current.accountId === accountId && state.current.folder === f.path;
  await refreshCounts([{ accountId }]);
  if (wasOpen) {
    const nf = state.folders[accountId]?.find((x) => x.path === newPath);
    if (nf) openFolder(accountId, nf);
  }
}

async function deleteFolderOf(accountId, f) {
  if (!confirm(t('confirmDeleteFolder', { name: f.name }))) return;
  if (!(await guard(() => api.deleteFolder(accountId, f.path).then(() => true)))) return;
  const wasOpen = state.current?.type === 'folder' && state.current.accountId === accountId && state.current.folder === f.path;
  await refreshCounts([{ accountId }]);
  if (wasOpen) openGroupStart(activeGroup());
}

/** Mark every message of a folder as read (page by page). */
async function markFolderRead(accountId, f) {
  await guard(async () => {
    for (let page = 0; ; page++) {
      const { messages } = await api.list(accountId, f.path, page, '');
      for (const m of messages.filter((x) => !x.seen)) await api.setFlags(accountId, f.path, m.uid, { seen: true });
      if (messages.length < 50) break;
    }
  });
  await refreshCounts([{ accountId }]);
  if (state.current?.accountId === accountId && state.current.folder === f.path) loadMessages(false, true);
}

/* ------------------------------------------------------------------ */
/* Import and export                                                   */
/* ------------------------------------------------------------------ */

/** Import .eml/.emlx/mbox files (or an Apple Mail export folder) into a folder. */
async function importMessagesInto(accountId, folder) {
  const asFolder = confirm(t('importWhat'));
  const n = await guard(() => api.importMessages(accountId, folder, asFolder));
  if (n == null) return;
  toast(t('importedN', { n }));
  await refreshCounts([{ accountId }]);
  if (state.current?.accountId === accountId && state.current.folder === folder) loadMessages(false, true);
}

/**
 * Import an Outlook data file (.pst/.ost, point 16): choose the file, then
 * the folders, the account and the name of the new folder the tree is
 * copied into; contacts can go into the address book. The import runs in
 * the background processes; the dialog shows the progress and can stop it
 * (an interrupted import can be started again: messages already copied
 * are skipped).
 */
async function importPst() {
  const accounts = state.accounts.filter((a) => a.protocol !== 'smtp');
  if (!accounts.length) { toast(t('noAccounts'), true); return; }
  const info = await guard(() => api.pickPst());
  if (!info) return;
  if (!info.folders.length && !info.contacts) { await api.closePst(); toast(t('pstEmpty'), true); return; }
  const dlg = $('#modal');
  const preferred = state.current?.accountId && accounts.some((a) => a.id === state.current.accountId) ? state.current.accountId : accounts[0].id;
  const total = info.folders.reduce((n, f) => n + f.count, 0);
  const fileName = info.file.replace(/\.(pst|ost)$/i, '');
  dlg.innerHTML = `
    <div class="modal-head">${esc(t('importPst'))}</div>
    <div class="modal-body pst-import">
      <p class="hint">${esc(t('pstFound', { file: info.file, n: total, c: info.contacts }))}</p>
      <label class="field">${esc(t('pstTargetAccount'))} <select name="account">${accounts.map((a) =>
        `<option value="${esc(a.id)}" ${a.id === preferred ? 'selected' : ''}>${esc(accountLabel(a))} (${esc(a.email)})</option>`).join('')}</select></label>
      <label class="field">${esc(t('pstTargetFolder'))} <input name="target" value="${esc(t('pstDefaultFolder', { name: fileName }))}" maxlength="200"></label>
      <fieldset class="pst-folders"><legend>${esc(t('pstFolders'))}</legend>
        ${info.folders.map((f, i) => `<label class="check" style="padding-left:${(f.path.length - 1) * 18}px">
          <input type="checkbox" data-i="${i}" ${f.count ? 'checked' : 'disabled'}> <span>${esc(f.path[f.path.length - 1])}</span>
          <span class="muted">${f.count ? esc(String(f.count)) : ''}</span></label>`).join('') || `<p class="muted">${esc(t('pstNoMail'))}</p>`}
      </fieldset>
      ${info.contacts ? `<label class="check"><input type="checkbox" name="contacts" checked> ${esc(t('pstContacts', { n: info.contacts }))}</label>` : ''}
      <p class="hint">${esc(t('pstHint'))}</p>
      <div class="pst-progress hidden"><progress max="1" value="0"></progress><span class="pst-status muted"></span></div>
    </div>
    <div class="modal-foot"><span class="spacer"></span>
      <button id="pst-cancel">${esc(t('cancel'))}</button>
      <button id="pst-start" class="primary">${icon('import')}<span>${esc(t('importAction'))}</span></button></div>`;
  dlg.dataset.kind = 'pst';
  let running = false;
  let closed = false;
  const bar = $('.pst-progress progress', dlg);
  const status = $('.pst-status', dlg);
  pstProgressHandler = ({ done, total: n, folder }) => {
    if (closed) return;
    bar.max = Math.max(1, n);
    bar.value = done;
    status.textContent = t('pstProgress', { done, total: n, folder });
  };
  dlg.onclose = () => { closed = true; delete dlg.dataset.kind; dlg.onclose = null; if (!running) api.closePst(); };
  $('#pst-cancel', dlg).onclick = () => {
    if (running) { api.cancelPst(); $('#pst-cancel', dlg).disabled = true; status.textContent = t('pstStopping'); } else dlg.close();
  };
  $('#pst-start', dlg).onclick = async () => {
    const folders = [...dlg.querySelectorAll('.pst-folders input:checked')].map((c) => info.folders[+c.dataset.i]);
    const contacts = !!$('[name="contacts"]', dlg)?.checked;
    if (!folders.length && !contacts) { toast(t('pstChooseSomething'), true); return; }
    const accountId = $('[name="account"]', dlg).value;
    const target = $('[name="target"]', dlg).value.trim() || t('pstDefaultFolder', { name: fileName });
    running = true;
    dlg.querySelectorAll('.pst-import input, .pst-import select').forEach((el) => { el.disabled = true; });
    $('#pst-start', dlg).disabled = true;
    $('.pst-progress', dlg).classList.remove('hidden');
    bar.max = Math.max(1, folders.reduce((n, f) => n + f.count, 0));
    status.textContent = t('pstStarting');
    const r = await guard(() => api.importPst(accountId, { target, folders, contacts }));
    running = false;
    if (dlg.open && dlg.dataset.kind === 'pst') dlg.close();
    if (!r) return;
    const parts = [t('pstDone', { n: r.messages })];
    if (r.duplicates) parts.push(t('pstDuplicates', { n: r.duplicates }));
    if (r.failed) parts.push(t('pstFailed', { n: r.failed }));
    if (r.contacts) parts.push(t('pstContactsDone', { n: r.contacts }));
    toast(`${r.cancelled ? `${t('pstCancelled')} ` : ''}${parts.join(' · ')}`, !!r.failed);
    await loadSidebar();
    if (r.contacts) { addressBookRefresh(); contactPhotosChanged(); }
  };
  dlg.showModal();
}
/** Progress of a running import (set by importPst). */
let pstProgressHandler = () => {};

/**
 * Export a folder (or, with folder = null, a whole account) as mbox or as
 * Outlook data file (.pst). The dialog asks for the format, shows the
 * progress and can stop the export.
 */
async function exportFolder(accountId, folder, name) {
  const dlg = $('#modal');
  const isAccount = folder == null;
  const last = localStorage.getItem('exportFormat') === 'pst' ? 'pst' : 'mbox';
  dlg.innerHTML = `
    <div class="modal-head">${esc(t(isAccount ? 'exportAccount' : 'exportFolder'))}</div>
    <div class="modal-body export-dialog">
      <p class="hint">${esc(t(isAccount ? 'exportAccountWhat' : 'exportFolderWhat', { name }))}</p>
      <fieldset><legend>${esc(t('exportFormat'))}</legend>
        <label class="check"><input type="radio" name="format" value="mbox" ${last === 'mbox' ? 'checked' : ''}> <span>${esc(t('exportMbox'))}</span></label>
        <p class="hint">${esc(t(isAccount ? 'exportMboxHintAccount' : 'exportMboxHint'))}</p>
        <label class="check"><input type="radio" name="format" value="pst" ${last === 'pst' ? 'checked' : ''}> <span>${esc(t('exportPst'))}</span></label>
        <p class="hint">${esc(t('exportPstHint'))}</p>
      </fieldset>
      <div class="pst-progress hidden"><progress max="1" value="0"></progress><span class="pst-status muted"></span></div>
    </div>
    <div class="modal-foot"><span class="spacer"></span>
      <button id="export-cancel">${esc(t('cancel'))}</button>
      <button id="export-start" class="primary">${icon('export')}<span>${esc(t('exportAction'))}</span></button></div>`;
  dlg.dataset.kind = 'export';
  let running = false;
  const bar = $('.pst-progress progress', dlg);
  const status = $('.pst-status', dlg);
  dlg.onclose = () => {
    delete dlg.dataset.kind;
    dlg.onclose = null;
    exportProgressHandler = null;
    if (running) api.exportCancel();
  };
  $('#export-cancel', dlg).onclick = () => {
    if (running) { api.exportCancel(); $('#export-cancel', dlg).disabled = true; status.textContent = t('pstStopping'); } else dlg.close();
  };
  $('#export-start', dlg).onclick = async () => {
    const format = $('[name="format"]:checked', dlg).value;
    localStorage.setItem('exportFormat', format);
    running = true;
    dlg.querySelectorAll('.export-dialog input').forEach((el) => { el.disabled = true; });
    $('#export-start', dlg).disabled = true;
    $('.pst-progress', dlg).classList.remove('hidden');
    status.textContent = t('pstStarting');
    exportProgressHandler = ({ done, total }) => {
      bar.max = Math.max(1, total, done);
      bar.value = done;
      status.textContent = t('progress', { done, total: Math.max(total, done) });
    };
    const r = await guard(() => isAccount ? api.exportAccount(accountId, name, format) : api.exportFolder(accountId, folder, name, format));
    running = false;
    exportProgressHandler = null;
    if (dlg.open && dlg.dataset.kind === 'export') dlg.close();
    if (!r) return;
    if (r.cancelled) toast(t('exportCancelled'));
    else toast(t('exportedN', { n: r.count }));
  };
  dlg.showModal();
}
/** Receives the progress of a running export (set by exportFolder); else progress is shown as a toast. */
let exportProgressHandler = null;

/** Import accounts from a Thunderbird profile (passwords cannot be imported). */
async function importThunderbird() {
  const profiles = await guard(api.thunderbirdProfiles) || [];
  const dlg = $('#modal');
  dlg.innerHTML = `
    <div class="modal-head">${esc(t('importThunderbird'))}</div>
    <div class="modal-body">
      <p class="hint">${esc(t('importTbHint'))}</p>
      ${profiles.length ? `<div class="stack">${profiles.map((p, i) => `<label class="check"><input type="radio" name="profile" value="${i}" ${i ? '' : 'checked'}>
        <span>${esc(p.name)} <span class="muted">${esc(p.path)}</span></span></label>`).join('')}</div>` : `<p>${esc(t('noTbProfile'))}</p>`}
      <p class="hint">${esc(t('appleMailHint'))}</p>
    </div>
    <div class="modal-foot"><button id="tb-other">${esc(t('chooseProfile'))}</button><span class="spacer"></span>
      <button id="tb-cancel">${esc(t('cancel'))}</button>
      <button id="tb-go" class="primary" ${profiles.length ? '' : 'disabled'}>${icon('import')}<span>${esc(t('import'))}</span></button></div>`;
  const run = async (path) => {
    const n = await guard(() => api.importThunderbird(path));
    if (n == null) return;
    dlg.close();
    toast(t('importedAccounts', { n }));
    await loadSidebar();
    if (!state.current) openGroupStart(activeGroup());
  };
  $('#tb-cancel', dlg).onclick = () => dlg.close();
  $('#tb-other', dlg).onclick = () => run(null);
  $('#tb-go', dlg).onclick = () => {
    const i = Number($('[name="profile"]:checked', dlg)?.value);
    if (profiles[i]) run(profiles[i].path);
  };
  dlg.showModal();
}

/* ------------------------------------------------------------------ */
/* Send later / snoozed messages                                       */
/* ------------------------------------------------------------------ */

async function loadScheduled() {
  state.scheduled = await api.scheduledList().catch(() => []);
  renderSidebar();
}

function openScheduledDialog() {
  const dlg = $('#modal');
  const render = () => {
    const jobs = [...state.scheduled].sort((a, b) => a.at - b.at);
    dlg.innerHTML = `
      <div class="modal-head">${esc(t('scheduled'))}</div>
      <div class="modal-body">
        ${jobs.length ? jobs.map((j) => `<div class="job">
          ${icon(j.type === 'send' ? 'sent' : 'clock')}
          <div class="job-text"><strong>${esc(j.subject || t('noSubject'))}</strong>
            <span class="muted">${esc(j.type === 'send' ? `${t('sendAt')} ${fmtLong(new Date(j.at).toISOString())} · ${j.to}` : `${t('returnsAt')} ${fmtLong(new Date(j.at).toISOString())}`)}
            · ${esc(accountLabel(accountById(j.accountId)))}</span>
            ${j.error ? `<span class="error-text">${esc(j.error)}</span>` : ''}</div>
          <button data-id="${esc(j.id)}">${esc(j.type === 'send' ? t('cancelSending') : t('returnNow'))}</button></div>`).join('')
        : `<p class="muted">${esc(t('nothingScheduled'))}</p>`}
      </div>
      <div class="modal-foot"><button id="sc-close" class="primary">${esc(t('close'))}</button></div>`;
    $('#sc-close', dlg).onclick = () => dlg.close();
    dlg.querySelectorAll('[data-id]').forEach((b) => {
      b.onclick = async () => {
        b.disabled = true;
        await guard(() => api.cancelScheduled(b.dataset.id));
        await loadScheduled();
        render();
      };
    });
  };
  render();
  dlg.showModal();
}

/* ------------------------------------------------------------------ */
/* Keyboard shortcuts                                                  */
/* ------------------------------------------------------------------ */

const mod = () => (state.info.platform === 'darwin' ? '⌘' : 'Ctrl+');

/** Shortcut overview (F1 or "?"). */
function openShortcuts() {
  const k = mod();
  const rows = [
    [`${k}N`, t('newMessage')], [`${k}Shift+N`, t('newWindow')], [`${k}R`, t('reply')], [`${k}Shift+R`, t('replyAll')], [`${k}L`, t('forward')],
    [`${k}Enter`, t('send')], ['F5', t('getMail')], [`${k}K`, t('search')], [`${k}Shift+F`, t('advancedSearch')],
    ['↑ ↓ / F B', t('kbNextPrev')], ['Shift+↑ ↓', t('kbExtend')], [`${k}A`, t('kbSelectAll')], ['N', t('kbNextUnread')],
    ['M', t('kbToggleRead')], ['S', t('toggleFlag')], ['A', t('archive')], ['J', t('kbJunk')], ['Shift+J', t('notSpam')],
    ['1 … 9', t('tags')], ['0', t('removeAllTags')], ['Z', t('snooze')], ['Del', t('delete')], ['Enter', t('openInWindow')], [`${k}P`, t('print')], ['T', t('conversationView')], ['Esc', t('kbClear')], [`F1 / ?`, t('shortcuts')]
  ];
  const dlg = $('#modal');
  dlg.innerHTML = `<div class="modal-head">${esc(t('shortcuts'))}</div>
    <div class="modal-body"><table class="keys">${rows.map(([key, what]) => `<tr><td><kbd>${esc(key)}</kbd></td><td>${esc(what)}</td></tr>`).join('')}</table></div>
    <div class="modal-foot"><button id="k-close" class="primary">${esc(t('close'))}</button></div>`;
  $('#k-close', dlg).onclick = () => dlg.close();
  dlg.showModal();
}

/**
 * Help → Mails Help: a description of the program and its functions
 * (texts in shared/help.js, in the language of the user interface).
 * Topics on the left, filterable with the search field; the chosen
 * topic on the right.
 */
function openHelp() {
  const lang = document.documentElement.lang || 'en';
  const topics = MailHelp.topics(lang);
  const dlg = $('#modal');
  dlg.innerHTML = `<div class="modal-head">${icon('help')} ${esc(t('menuHelpContents'))}</div>
    <div class="modal-body help-body">
      <nav class="help-nav" aria-label="${esc(t('menuHelpContents'))}">
        <input type="search" id="help-filter" placeholder="${esc(t('helpSearch'))}" aria-label="${esc(t('helpSearch'))}">
        <ul id="help-list" role="list"></ul>
      </nav>
      <article id="help-topic" class="help-topic" tabindex="-1" aria-live="polite"></article>
    </div>
    <div class="modal-foot"><button id="help-keys">${esc(t('shortcuts'))}</button><span class="spacer"></span>
      <button id="help-close" class="primary">${esc(t('close'))}</button></div>`;
  let current = topics[0]?.id;
  const show = (id) => {
    const topic = topics.find((x) => x.id === id);
    if (!topic) return;
    current = id;
    $('#help-topic', dlg).innerHTML = `<h2>${esc(topic.title)}</h2>${topic.text.split('\n').map((p) => `<p>${esc(p)}</p>`).join('')}`;
    dlg.querySelectorAll('#help-list button').forEach((b) => b.setAttribute('aria-current', String(b.dataset.id === id)));
  };
  const list = () => {
    const q = $('#help-filter', dlg).value.trim().toLowerCase();
    const hits = topics.filter((x) => !q || `${x.title} ${x.text}`.toLowerCase().includes(q));
    $('#help-list', dlg).innerHTML = hits.map((x) => `<li><button type="button" data-id="${esc(x.id)}">${esc(x.title)}</button></li>`).join('')
      || `<li class="muted">${esc(t('noResults'))}</li>`;
    dlg.querySelectorAll('#help-list button').forEach((b) => { b.onclick = () => show(b.dataset.id); });
    if (hits.length && !hits.some((x) => x.id === current)) show(hits[0].id);
    else show(current);
  };
  $('#help-filter', dlg).oninput = list;
  $('#help-keys', dlg).onclick = () => { dlg.close(); openShortcuts(); };
  $('#help-close', dlg).onclick = () => dlg.close();
  // Wide dialog (like the address book); back to normal when closed.
  dlg.classList.add('wide');
  dlg.addEventListener('close', () => dlg.classList.remove('wide'), { once: true });
  list();
  dlg.showModal();
  $('#help-filter', dlg).focus();
}

/** Thunderbird-like single-key shortcuts in the main window. */
function onKey(e) {
  const typing = ['INPUT', 'TEXTAREA', 'SELECT'].includes(document.activeElement.tagName) || document.activeElement.isContentEditable;
  if ($('#modal').open || $('#picker').open || document.getElementById('confirm-removal')?.open) return;
  const cmd = e.ctrlKey || e.metaKey;
  if (cmd && e.key.toLowerCase() === 'k') { e.preventDefault(); $('#search').focus(); $('#search').select(); return; }
  if (e.key === 'Escape') {
    if (document.activeElement === $('#search')) { $('#search').blur(); return; }
    closeContextMenu();
    if (state.sel.size > 1) { state.sel.clear(); markSelection(); renderMessage(); }
    return;
  }
  if (typing) return;
  if (cmd && e.key.toLowerCase() === 'a') {
    e.preventDefault();
    state.sel = new Set(state.rows.map((r) => r.key));
    markSelection();
    renderMessage();
    return;
  }
  if (cmd || e.altKey) return;
  const i = currentRowIndex();
  const key = e.key.length === 1 ? e.key.toLowerCase() : e.key;
  const actions = {
    ArrowDown: () => selectRowAt(Math.min(state.rows.length - 1, i + 1), e.shiftKey),
    ArrowUp: () => selectRowAt(Math.max(0, i - 1), e.shiftKey),
    f: () => selectRowAt(Math.min(state.rows.length - 1, i + 1)),
    b: () => selectRowAt(Math.max(0, i - 1)),
    n: () => {
      const next = state.rows.findIndex((r, j) => j > i && r.unread);
      if (next >= 0) selectRowAt(next); else toast(t('noMoreUnread'));
    },
    Home: () => selectRowAt(0),
    End: () => selectRowAt(state.rows.length - 1),
    Enter: () => state.selected && openMessageWindow(state.selected.summary),
    Delete: () => messageAction('delete'),
    Backspace: () => messageAction('delete'),
    m: () => messageAction('toggleRead'),
    s: () => messageAction('flag'),
    a: () => messageAction('archive'),
    j: () => messageAction(e.shiftKey ? 'notJunk' : 'junk'),
    z: () => messageAction('snooze'),
    t: () => messageAction('toggleThreads'),
    '?': () => openShortcuts(),
    F5: () => refreshAll()
  };
  if (actions[key]) { e.preventDefault(); actions[key](); return; }
  // 1–9 set or remove the n-th tag, 0 removes all tags (like Thunderbird).
  if (/^[0-9]$/.test(key) && !e.shiftKey && state.sel.size && tagKey(key)) e.preventDefault();
}

/* ------------------------------------------------------------------ */
/* Unread counter (Dock / taskbar)                                     */
/* ------------------------------------------------------------------ */

/** Small red circle with the number, for the Windows taskbar overlay. */
function overlayImage(count) {
  const c = document.createElement('canvas');
  c.width = c.height = 32;
  const g = c.getContext('2d');
  g.fillStyle = '#d32f2f';
  g.beginPath(); g.arc(16, 16, 15, 0, Math.PI * 2); g.fill();
  g.fillStyle = '#fff';
  g.font = `bold ${count > 99 ? 13 : 18}px system-ui, sans-serif`;
  g.textAlign = 'center'; g.textBaseline = 'middle';
  g.fillText(count > 99 ? '99+' : String(count), 16, 17);
  return c.toDataURL('image/png');
}

let lastBadge = -1;
function updateBadge() {
  const n = totalUnread();
  if (n === lastBadge) return;
  lastBadge = n;
  api.setBadge(n, state.info.platform === 'win32' && n ? overlayImage(n) : undefined).catch(() => {});
}

/* ------------------------------------------------------------------ */
/* Settings                                                            */
/* ------------------------------------------------------------------ */

function openSettings() {
  const s = state.settings;
  const langs = window.I18N.LANGUAGES;
  const dlg = $('#modal');
  dlg.innerHTML = `
    <div class="modal-head">${esc(t('settings'))}</div>
    <div class="modal-body">
      <label class="field">${esc(t('language'))} <select name="language">
        <option value="auto">${esc(t('auto'))}</option>
        ${Object.entries(langs).map(([k, n]) => `<option value="${k}">${esc(n)}</option>`).join('')}</select></label>
      <label class="field">${esc(t('appearance'))} <select name="theme">
        <option value="system">${esc(t('system'))}</option><option value="light">${esc(t('light'))}</option>
        <option value="dark">${esc(t('dark'))}</option></select></label>
      <label class="field">${esc(t('fontSize'))} <select name="fontSize">
        ${FONT_SIZES.map((v) => `<option value="${v}">${esc(t(`fontSize_${v}`))}</option>`).join('')}</select></label>
      <label class="field">${esc(t('readingPane'))} <select name="readingPane">
        ${READING_PANES.map((v) => `<option value="${v}">${esc(t(`readingPane_${v}`))}</option>`).join('')}</select></label>
      <label class="check"><input type="checkbox" name="compactList"> ${esc(t('compactList'))}</label>
      <label class="check"><input type="checkbox" name="listPhotos"> ${esc(t('listPhotos'))}</label>
      <label class="check"><input type="checkbox" name="confirmTrash"> ${esc(t('confirmTrashSetting'))}</label>
      <label class="check"><input type="checkbox" name="confirmDelete"> ${esc(t('confirmDeleteSetting'))}</label>
      <label class="field">${esc(t('checkEvery'))} <span><input name="checkInterval" type="number" min="1" style="width:80px"> ${esc(t('minutes'))}</span></label>
      <label class="check"><input type="checkbox" name="push"> ${esc(t('pushSetting'))}</label>
      <label class="check"><input type="checkbox" name="conversationView"> ${esc(t('conversationView'))}</label>
      <label class="check"><input type="checkbox" name="smartMailboxes"> ${esc(t('showSmartMailboxes'))}</label>
      <label class="field">${esc(t('undoSendSetting'))} <select name="undoSend">
        ${[0, 5, 10, 20, 30].map((n) => `<option value="${n}">${esc(n ? t('nSeconds', { n }) : t('undoSendOff'))}</option>`).join('')}</select></label>
      <p class="hint">${esc(t('undoSendHint'))}</p>
      <fieldset class="stack"><legend>${esc(t('warnSettings'))}</legend>
        <label class="check"><input type="checkbox" name="warnOpenRecipients"> ${esc(t('warnOpenRecipientsSetting'))}</label>
        <label class="check"><input type="checkbox" name="warnReplyAll"> ${esc(t('warnReplyAllSetting'))}</label>
        <label class="field">${esc(t('warnThreshold'))} <input name="warnThreshold" type="number" min="2" max="500" style="width:80px"></label>
        <label class="check"><input type="checkbox" name="warnExternal"> ${esc(t('warnExternalSetting'))}</label>
        <p class="hint">${esc(t('warnExternalHint'))}</p></fieldset>
      <label class="field">${esc(t('composeFormat'))} <select name="composeFormat">
        <option value="html">${esc(t('formatHtml'))}</option><option value="text">${esc(t('formatText'))}</option></select></label>
      <label class="field">${esc(t('receiptPolicy'))} <select name="mdnPolicy">
        <option value="ask">${esc(t('receiptAsk'))}</option><option value="never">${esc(t('receiptNever'))}</option>
        <option value="always">${esc(t('receiptAlways'))}</option></select></label>
      <fieldset><legend>${esc(t('addressBook'))}</legend>
        <label class="check"><input type="checkbox" name="collectRecipients"> ${esc(t('collectRecipients'))}</label>
        <label class="field">${esc(t('syncContactsVia'))} <select name="contactsSync"><option value="">${esc(t('syncOff'))}</option>
          ${state.accounts.filter((a) => a.protocol !== 'pop3').map((a) => `<option value="${esc(a.id)}">${esc(accountLabel(a))} – ${esc(a.email)}</option>`).join('')}</select></label>
        <p class="hint">${esc(t('syncContactsHint'))}</p>
      </fieldset>
      ${filelinkSettingsHtml(s)}
      <label class="check"><input type="checkbox" name="loadRemoteImages"> ${esc(t('remoteAuto'))}</label>
      <div class="row"><span id="s-remote-info" class="hint"></span><span class="spacer"></span>
        <button id="s-remote-reset">${icon('shield')}<span>${esc(t('resetRemote'))}</span></button></div>
      <label class="check"><input type="checkbox" name="newsletterNote"> ${esc(t('newsletterNoteSetting'))}</label>
      <div class="row sub-option" id="s-lists-row"><span id="s-lists-info" class="hint"></span><span class="spacer"></span>
        <button id="s-lists-reset">${icon('unsubscribe')}<span>${esc(t('resetNewsletterNotes'))}</span></button></div>
      <label class="check"><input type="checkbox" name="trackingProtection"> ${esc(t('trackingProtection'))}</label>
      <label class="check"><input type="checkbox" name="phishingHint"> ${esc(t('phishingHintSetting'))}</label>
      <fieldset><legend>${esc(t('encryption'))}</legend>
        <label class="check"><input type="checkbox" name="autocrypt"> ${esc(t('autocryptSetting'))}</label>
        <label class="check"><input type="checkbox" name="wkdLookup"> ${esc(t('wkdSetting'))}</label>
        <label class="check"><input type="checkbox" name="certOnlineCheck"> ${esc(t('certOnlineSetting'))}</label>
        <label class="check"><input type="checkbox" name="keyserverLookup"> ${esc(t('keyserverSetting'))}</label>
        <label class="check"><input type="checkbox" name="protectSubject"> ${esc(t('protectSubjectSetting'))}</label>
        <div class="row"><button type="button" id="s-keys">${icon('key')}<span>${esc(t('encryptionKeys'))}…</span></button></div>
      </fieldset>
      <label class="check"><input type="checkbox" name="offlineCache"> ${esc(t('offlineCache'))}</label>
      <label class="check indent"><input type="checkbox" name="offlineDownload"> ${esc(t('offlineDownload'))}</label>
      <label class="check indent"><input type="checkbox" name="systemSearch"> ${esc(t('systemSearchSetting'))}</label>
      <div class="sub-option" id="s-syssearch-box">
        <p class="hint">${esc(t('systemSearchHint'))}</p>
        <div class="row"><span id="s-syssearch-dir" class="hint"></span><span class="spacer"></span>
          <button id="s-syssearch-open">${icon('folder')}<span>${esc(t('showFolder'))}</span></button></div>
      </div>
      <div class="row"><span id="s-cache-info" class="hint"></span><span class="spacer"></span>
        <button id="s-cache-clear">${icon('trash')}<span>${esc(t('clearCache'))}</span></button></div>
      <label class="check"><input type="checkbox" name="showTray"> ${esc(t('showTray'))}</label>
      <label class="check"><input type="checkbox" name="closeToTray"> ${esc(t('closeToTray'))}</label>
      <div class="row"><span id="s-default-state" class="hint"></span><span class="spacer"></span>
        <button id="s-default">${icon('inbox')}<span>${esc(t('makeDefault'))}</span></button></div>
      <div class="row"><span class="hint">${esc(t('importExport'))}</span><span class="spacer"></span>
        <button id="s-import-tb">${icon('import')}<span>${esc(t('importThunderbird'))}</span></button></div>
      <div class="row"><span class="hint">${esc(t('backupHint'))}</span><span class="spacer"></span>
        <button id="s-backup">${icon('backup')}<span>${esc(t('backupShort'))}</span></button>
        <button id="s-restore">${icon('import')}<span>${esc(t('restoreShort'))}</span></button></div>
      <div class="row"><label class="check"><input type="checkbox" name="autoUpdate"> ${esc(t('autoUpdate'))}</label>
        <span class="spacer"></span><button id="s-update">${icon('update')}<span>${esc(t('checkUpdates'))}</span></button></div>
      <fieldset><legend>${esc(t('oauthApps'))}</legend>
        <p class="hint">${esc(state.info.builtIn?.microsoft || state.info.builtIn?.google ? t('oauthBuiltIn') : t('oauthHelp'))}</p>
        <label class="field">Google Client ID <input name="googleClientId"></label>
        <label class="field">Google Client Secret <input name="googleClientSecret" type="password"></label>
        <label class="field">Microsoft Client ID <input name="microsoftClientId"></label>
      </fieldset>
      ${state.info.portable ? `<fieldset id="s-portable"><legend>${icon('usb')} ${esc(t('portableMode'))}</legend>
        <p class="hint">${esc(t('portableDataIn', { dir: state.info.portable.dir }))}</p>
        <p class="hint">${esc(t(state.info.portable.password ? 'portableHasPassword' : 'portableNoPasswordWarn'))}</p>
        <label class="field">${esc(t('portableNewPassword'))} <input type="password" id="s-ppw" autocomplete="new-password"></label>
        <label class="field">${esc(t('portableRepeat'))} <input type="password" id="s-ppw2" autocomplete="new-password"></label>
        <div class="row"><span class="hint">${esc(t('portableChangeHint'))}</span><span class="spacer"></span>
          <button type="button" id="s-ppw-save">${icon('key')}<span>${esc(t('portableChange'))}</span></button></div>
      </fieldset>` : ''}
      ${state.info.encryption || state.info.portable ? '' : `<p class="banner">${esc(t('noKeyring'))}</p>`}
      <p class="hint">Mails ${esc(state.info.version)}</p>
    </div>
    <div class="modal-foot"><button id="s-cancel">${esc(t('cancel'))}</button><button id="s-save" class="primary">${esc(t('save'))}</button></div>`;
  const f = (n) => $(`[name="${n}"]`, dlg);
  f('language').value = s.language || 'auto';
  f('theme').value = s.theme;
  f('fontSize').value = s.fontSize || 'normal';
  f('readingPane').value = s.readingPane || 'right';
  f('compactList').checked = !!s.compactList;
  f('listPhotos').checked = s.listPhotos !== false;
  f('checkInterval').value = s.checkInterval;
  f('loadRemoteImages').checked = s.loadRemoteImages;
  f('confirmTrash').checked = s.confirmTrash !== false;
  f('confirmDelete').checked = s.confirmDelete !== false;
  f('newsletterNote').checked = s.newsletterNote !== false;
  // Reset buttons: they take effect at once (like "Clear cache").
  const showResets = () => {
    const senders = (state.settings.remoteSenders || []).length;
    const lists = (state.settings.hiddenLists || []).length;
    $('#s-remote-info', dlg).textContent = t('remoteSendersInfo', { n: senders });
    $('#s-remote-reset', dlg).disabled = !senders && !f('loadRemoteImages').checked;
    $('#s-lists-info', dlg).textContent = t('hiddenListsInfo', { n: lists });
    // The reset of hidden newsletter notes only exists while the notes are on.
    $('#s-lists-row', dlg).classList.toggle('hidden', !f('newsletterNote').checked);
  };
  showResets();
  f('newsletterNote').onchange = showResets;
  f('loadRemoteImages').onchange = showResets;
  // External content blocked again for everybody: the senders' list is
  // emptied and "always load" for all messages is switched off.
  $('#s-remote-reset', dlg).onclick = async () => {
    const saved = await guard(() => api.saveSettings({ remoteSenders: [], loadRemoteImages: false }));
    if (!saved) return;
    state.settings = saved;
    f('loadRemoteImages').checked = false;
    state.remoteAllowed = false;
    showResets();
    toast(t('remoteReset'));
  };
  // All newsletter notes come back: hidden newsletters (for good) and notes
  // closed with their X (until restart).
  $('#s-lists-reset', dlg).onclick = async () => {
    const saved = await guard(() => api.saveSettings({ hiddenLists: [] }));
    if (!saved) return;
    state.settings = saved;
    await guard(() => api.clearNotes('newsletter:'));
    await Notices.load();
    showResets();
    toast(t('newsletterNotesReset'));
  };
  f('trackingProtection').checked = s.trackingProtection !== false;
  f('phishingHint').checked = s.phishingHint !== false;
  f('autocrypt').checked = s.autocrypt !== false;
  f('wkdLookup').checked = s.wkdLookup !== false;
  f('certOnlineCheck').checked = s.certOnlineCheck !== false;
  f('keyserverLookup').checked = s.keyserverLookup === true;
  f('protectSubject').checked = s.protectSubject === true;
  $('#s-keys').onclick = () => openEncryptionDialog();
  // Portable mode: change or remove the master password (portable.js). An
  // empty password removes the protection - after a warning.
  if (state.info.portable) {
    $('#s-ppw-save').onclick = async () => {
      const pw = $('#s-ppw').value;
      if (pw !== $('#s-ppw2').value) { toast(t('portableMismatch')); return; }
      if (pw && pw.length < 8) { toast(t('portableShort')); return; }
      if (!pw && !confirm(t('portableNoPasswordWarn'))) return;
      if (await guard(() => api.portableChangePassword(pw))) {
        state.info = await api.info();
        $('#s-ppw').value = $('#s-ppw2').value = '';
        toast(t('portableChanged'));
      }
    };
  }
  f('offlineCache').checked = s.offlineCache !== false;
  f('offlineDownload').checked = s.offlineDownload !== false;
  f('offlineDownload').disabled = !f('offlineCache').checked;
  // System search: works from the cache, so only with the cache switched on.
  f('systemSearch').checked = !!s.systemSearch;
  const showSystemSearch = () => {
    f('systemSearch').disabled = !f('offlineCache').checked;
    $('#s-syssearch-box', dlg).classList.toggle('hidden', !f('systemSearch').checked || !f('offlineCache').checked);
  };
  f('systemSearch').onchange = showSystemSearch;
  f('offlineCache').onchange = () => { f('offlineDownload').disabled = !f('offlineCache').checked; showSystemSearch(); };
  showSystemSearch();
  api.systemSearchInfo().then((info) => { $('#s-syssearch-dir', dlg).textContent = t('systemSearchFolder', { dir: info.dir }); }).catch(() => {});
  $('#s-syssearch-open', dlg).onclick = async () => {
    // Write the files first when the option was just switched on.
    if (!(await guard(() => api.openSystemSearchFolder()))) toast(t('systemSearchNotYet'));
  };
  const showCache = async () => {
    const st = await api.cacheStats().catch(() => null);
    $('#s-cache-info', dlg).textContent = st ? t('cacheInfo', { n: st.messages, offline: st.offline, size: fmtSize(st.bytes) }) : '';
  };
  showCache();
  $('#s-cache-clear', dlg).onclick = async () => {
    if (await guard(() => api.clearCache().then(() => true))) { toast(t('cacheCleared')); showCache(); }
  };
  $('#s-backup', dlg).onclick = () => backupSettings();
  $('#s-restore', dlg).onclick = () => { dlg.close(); restoreSettings(); };
  f('push').checked = s.push !== false;
  f('conversationView').checked = s.conversationView !== false;
  f('smartMailboxes').checked = s.smartMailboxes !== false;
  f('mdnPolicy').value = s.mdnPolicy || 'ask';
  f('composeFormat').value = s.composeFormat === 'text' ? 'text' : 'html';
  f('undoSend').value = String(s.undoSend || 0);
  {
    const w = SendChecks.settingsOf(s.sendWarnings);
    f('warnOpenRecipients').checked = w.openRecipients;
    f('warnReplyAll').checked = w.replyAll;
    f('warnExternal').checked = w.external;
    f('warnThreshold').value = String(w.threshold);
  }
  f('collectRecipients').checked = s.collectRecipients !== false;
  f('contactsSync').value = s.contactsSync?.accountId || '';
  f('showTray').checked = s.showTray !== false;
  f('closeToTray').checked = !!s.closeToTray;
  const showDefault = () => { $('#s-default-state', dlg).textContent = state.info.defaultMail ? t('isDefault') : t('notDefault'); };
  showDefault();
  $('#s-default', dlg).onclick = async () => {
    const ok = await guard(api.setDefaultMail);
    if (ok !== undefined) state.info.defaultMail = ok;
    showDefault();
    toast(ok ? t('isDefault') : t('defaultInSystem'));
  };
  $('#s-import-tb', dlg).onclick = () => { dlg.close(); importThunderbird(); };
  f('autoUpdate').checked = s.autoUpdate !== false;
  $('#s-update', dlg).onclick = () => { dlg.close(); checkUpdatesNow(); };
  f('googleClientId').value = s.oauth.googleClientId;
  f('googleClientSecret').value = s.oauth.googleClientSecret;
  f('microsoftClientId').value = s.oauth.microsoftClientId;
  wireFilelinkSettings(dlg);
  $('#s-cancel', dlg).onclick = () => dlg.close();
  $('#s-save', dlg).onclick = async () => {
    state.settings = await guard(() => api.saveSettings({
      filelinkThreshold: Math.min(1000, Math.max(1, Number(f('filelinkThreshold').value) || 10)),
      language: f('language').value,
      theme: f('theme').value,
      fontSize: f('fontSize').value,
      readingPane: f('readingPane').value,
      compactList: f('compactList').checked,
      listPhotos: f('listPhotos').checked,
      checkInterval: Math.max(1, Number(f('checkInterval').value) || 5),
      loadRemoteImages: f('loadRemoteImages').checked,
      confirmTrash: f('confirmTrash').checked,
      confirmDelete: f('confirmDelete').checked,
      newsletterNote: f('newsletterNote').checked,
      trackingProtection: f('trackingProtection').checked,
      phishingHint: f('phishingHint').checked,
      autocrypt: f('autocrypt').checked,
      wkdLookup: f('wkdLookup').checked,
      certOnlineCheck: f('certOnlineCheck').checked,
      keyserverLookup: f('keyserverLookup').checked,
      protectSubject: f('protectSubject').checked,
      offlineCache: f('offlineCache').checked,
      offlineDownload: f('offlineDownload').checked,
      systemSearch: f('systemSearch').checked && f('offlineCache').checked,
      push: f('push').checked,
      conversationView: f('conversationView').checked,
      smartMailboxes: f('smartMailboxes').checked,
      mdnPolicy: f('mdnPolicy').value,
      composeFormat: f('composeFormat').value,
      undoSend: Number(f('undoSend').value) || 0,
      sendWarnings: SendChecks.settingsOf({
        openRecipients: f('warnOpenRecipients').checked, replyAll: f('warnReplyAll').checked,
        external: f('warnExternal').checked, threshold: Number(f('warnThreshold').value)
      }),
      collectRecipients: f('collectRecipients').checked,
      contactsSync: { accountId: f('contactsSync').value },
      showTray: f('showTray').checked,
      closeToTray: f('closeToTray').checked && f('showTray').checked,
      autoUpdate: f('autoUpdate').checked,
      oauth: {
        googleClientId: f('googleClientId').value.trim(),
        googleClientSecret: f('googleClientSecret').value.trim(),
        microsoftClientId: f('microsoftClientId').value.trim()
      }
    })) || state.settings;
    applyLanguage();
    if (state.current?.type === 'folder') {
      const fo = state.folders[state.current.accountId]?.find((x) => x.path === state.current.folder);
      if (fo) state.current.name = folderName(fo);
    }
    if (state.current?.type === 'unified') state.current.name = state.current.groupId === 'all' ? t('allInboxes') : groupById(state.current.groupId)?.name;
    renderGroupSwitch();
    renderSidebar();
    renderList();
    renderMessage();
    renderUpdate();
    $('#folder-title').textContent = state.current?.name || t('welcome');
    scheduleChecks();
    dlg.close();
  };
  dlg.showModal();
}

/* ------------------------------------------------------------------ */
/* Periodic mail check                                                 */
/* ------------------------------------------------------------------ */

/** Refresh folder counts and the current list; notify about new mail. */
let refreshing = null;
async function refreshAll() {
  // Several triggers (timer, push, button) may coincide: run once at a time.
  if (refreshing) return refreshing;
  refreshing = doRefresh().finally(() => { refreshing = null; });
  return refreshing;
}
async function doRefresh() {
  const before = totalUnread();
  await loadSidebar();
  if (state.current) {
    // Accounts may have been added to or removed from the shown group.
    if (state.current.type === 'unified') {
      if (!hasUnified(state.current.groupId)) { await openGroupStart(state.current.groupId); return; }
      state.current.accountIds = accountsOf(state.current.groupId).map((a) => a.id);
    }
    if (state.current.type === 'smart' || state.current.type === 'saved') state.current.accountIds = accountsOf(activeGroup()).map((a) => a.id);
    await loadMessages(false, true);
  }
  const after = totalUnread();
  if (after > before) api.notify('Mails', t('newMail', { n: after - before }));
  updateBadge();
}

const totalUnread = () => Object.values(state.folders).flat().filter((f) => f.role === 'inbox').reduce((n, f) => n + (f.unseen || 0), 0);

/** Push (IMAP IDLE) reported new mail: refresh shortly afterwards. */
let pushTimer;
function onMailChanged() {
  clearTimeout(pushTimer);
  pushTimer = setTimeout(refreshAll, 1500);
}

let checkTimer;
function scheduleChecks() {
  clearInterval(checkTimer);
  checkTimer = setInterval(refreshAll, state.settings.checkInterval * 60 * 1000);
}

/* ------------------------------------------------------------------ */
/* Updates                                                             */
/* ------------------------------------------------------------------ */

/** Ask the core to look for a new version (shows the result). */
function checkUpdatesNow() {
  guard(() => api.checkUpdates());
}

/**
 * Show the current update status in the box above the sidebar footer:
 * available → download/install (or open the download page on macOS),
 * downloading → progress, ready → restart. "Current" and errors from a
 * manual check are shown as a toast.
 */
function renderUpdate() {
  const box = $('#update-box');
  const u = state.update;
  if (!u || u.state === 'current' || u.state === 'error' || u.dismissed) { box.classList.add('hidden'); return; }
  box.classList.remove('hidden');
  if (u.state === 'available') {
    box.innerHTML = `<div class="update-title">${icon('update')}<span>${esc(t('updateAvailable', { version: u.version }))}</span></div>
      <div class="row"><button id="u-go" class="primary">${esc(u.canInstall ? t('updateInstall') : t('updateDownloadPage'))}</button>
      <button id="u-later">${esc(t('later'))}</button></div>`;
    $('#u-go', box).onclick = () => guard(api.downloadUpdate);
  } else if (u.state === 'downloading') {
    box.innerHTML = `<div class="update-title">${icon('download')}<span>${esc(t('updateDownloading', { percent: u.percent || 0 }))}</span></div>
      <progress max="100" value="${Number(u.percent) || 0}"></progress>`;
  } else if (u.state === 'ready') {
    box.innerHTML = `<div class="update-title">${icon('update')}<span>${esc(t('updateReady', { version: u.version }))}</span></div>
      <div class="row"><button id="u-restart" class="primary">${esc(t('restartNow'))}</button>
      <button id="u-later">${esc(t('later'))}</button></div>`;
    $('#u-restart', box).onclick = () => guard(api.installUpdate);
  }
  const later = $('#u-later', box);
  if (later) later.onclick = () => { state.update.dismissed = true; renderUpdate(); };
}

/** Handle status events sent by the core (see src-tauri/src/updater.rs). */
function onUpdateEvent(ev) {
  if (ev.state === 'current') toast(t('upToDate', { version: ev.version }));
  if (ev.state === 'error') toast(t('updateFailed', { error: ev.error }), true);
  // Keep the version of an available update while it downloads.
  state.update = { ...(state.update || {}), ...ev, dismissed: false };
  renderUpdate();
}

/* ------------------------------------------------------------------ */
/* Start-up                                                            */
/* ------------------------------------------------------------------ */

async function init() {
  state.info = await api.info();
  state.settings = await api.getSettings();
  // Contact photos for the message list (loaded before the first list).
  await loadContactPhotos();
  // Notes closed in other windows of this program run (notices.js).
  await Notices.load();
  document.body.classList.add(state.info.platform);
  applyIcons();
  applyLanguage();
  initSplitters();
  // Standard tags get their names in the language in use (see tags.js).
  await nameDefaultTags();

  $('#btn-compose').onclick = () => openCompose();
  $('#btn-refresh').onclick = () => refreshAll();
  $('#btn-contacts').onclick = () => openAddressBook();
  $('#btn-save-search').onclick = () => saveSearch();
  api.onContactsChanged(() => { addressBookRefresh(); contactPhotosChanged(); QuickFilter.contactsChanged(); });
  $('#btn-add-account').onclick = () => openAccountDialog();
  $('#btn-settings').onclick = () => openSettings();
  $('#btn-groups').onclick = () => openGroupsDialog();
  $('#group-select').onchange = (e) => switchGroup(e.target.value);
  api.onUpdate(onUpdateEvent);
  $('#btn-load-remote').onclick = () => { state.remoteAllowed = true; renderMessage(); };
  // Arrow of "Load images": always load external content of this sender.
  $('#btn-remote-more').onclick = (e) => Notices.dropdown(e.currentTarget, [{ label: t('remoteAlwaysSender'), action: trustSender }]);
  // The X of a note hides it for this message until Mails restarts.
  $('#btn-remote-close').onclick = () => {
    if (state.selected) Notices.hide('remote', Notices.messageKey(state.selected, state.selected.summary));
    updateNotes();
  };
  $('#btn-unsub-close').onclick = () => {
    if (state.selected) Notices.hide('newsletter', Notices.messageKey(state.selected, state.selected.summary));
    updateNotes();
  };
  $('#btn-hide-list').onclick = () => hideNewsletter();
  $('#btn-unsubscribe').onclick = () => unsubscribeSelected();
  $('#btn-edit-draft').onclick = () => messageAction('editDraft');
  // The toolbar of the reading pane: buttons and "More actions" as the
  // user arranged them (toolbar.js).
  ReaderToolbar.init();
  $('#multi-move').onchange = (e) => { if (e.target.value) moveMessages(selectedMessages(), e.target.value); };
  document.querySelectorAll('#reader-multi [data-act]').forEach((b) => { b.onclick = () => messageAction(b.dataset.act); });
  // The tag buttons open the tag menu below themselves.
  document.querySelectorAll('[data-act="tag"]').forEach((b) => { b.onclick = () => tagMenuBelow(b); });
  let searchTimer;
  $('#search').oninput = (e) => {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => runSearch(e.target.value), 400);
  };
  // Search scope: the current folder (server + local index) or all folders
  // of the shown accounts (local full-text index).
  $('#btn-sort').onclick = (e) => sortMenu(e.currentTarget);
  $('#btn-quick-filter').onclick = () => QuickFilter.setVisible(state.settings.quickFilterBar === false);
  QuickFilter.render();
  $('#search-scope').onclick = () => {
    setSearchAll(!state.searchAll);
    if (listQuery()) loadMessages();
    $('#search').focus();
  };
  $('#btn-adv-search').onclick = () => openSearchDialog();
  $('#search-scope').title = t('searchThisFolder');
  api.onMenu(messageAction);

  document.addEventListener('keydown', onKey);
  // Dropping files anywhere outside the composer must not open them.
  document.addEventListener('dragover', (e) => { if ([...e.dataTransfer.types].includes('Files')) e.preventDefault(); });
  document.addEventListener('drop', (e) => { if ([...e.dataTransfer.types].includes('Files')) e.preventDefault(); });

  // Background events from the core
  api.onMailChanged(onMailChanged);
  // An account lost or regained its connection: mark it, use the cache.
  api.onOffline(({ accountId, offline }) => {
    const was = state.offline.size;
    if (offline) state.offline.add(accountId); else state.offline.delete(accountId);
    renderSidebar();
    renderOfflineNote();
    if (!offline && was && !state.offline.size) refreshAll();
  });
  api.onScheduled((ev) => {
    if (ev.type === 'sent' && ev.undo) { undoSendDone(ev.id); toast(t('messageSent')); } else if (ev.type === 'sent') toast(t('scheduledSent', { subject: ev.subject || t('noSubject') }));
    if (ev.type === 'error') undoSendDone(ev.id);
    if (ev.type === 'returned') api.notify('Mails', t('snoozeReturned', { subject: ev.subject || t('noSubject') }));
    if (ev.type === 'error') toast(`${ev.subject}: ${ev.error}`, true);
    loadScheduled();
  });
  api.onMailto((fields) => openCompose({ ...fields, text: fields.body }));
  // Files from the file manager dropped onto the message list are imported
  // into the folder shown (only a folder of an account, not a smart view).
  const list = $('#message-list');
  const listTarget = () => (state.current?.type === 'folder' ? state.current : null);
  list.addEventListener('dragover', (e) => {
    if (!draggingFiles(e) || !listTarget()) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = 'copy';
    list.classList.add('drop-target');
  });
  list.addEventListener('dragleave', (e) => { if (!list.contains(e.relatedTarget)) list.classList.remove('drop-target'); });
  list.addEventListener('drop', (e) => {
    list.classList.remove('drop-target');
    const target = listTarget();
    if (!draggingFiles(e) || !target) return;
    e.preventDefault();
    importDroppedFiles(target.accountId, target.folder, [...e.dataTransfer.files]);
  });
  // Another main window changed settings, accounts or folders.
  api.onStateChanged(onStateChanged);
  api.onComposeFor(composeFor);
  api.onProgress((p) => (exportProgressHandler ? exportProgressHandler(p) : toast(t('progress', { done: p.done, total: p.total }))));
  api.onPstProgress((p) => pstProgressHandler(p));
  api.onOfflineProgress(onOfflineProgress);
  // Link check: real target of the link under the mouse (render.js).
  api.onLinkHover((url) => MailRender.showLinkStatus($('#link-status'), url, t, $('#msg-attachments')));

  // Fast start: show the cached folders and messages at once, then ask the
  // servers (loadMessages() itself shows the cache first, then the server).
  if (await primeFromCache()) {
    renderGroupSwitch();
    renderSidebar();
    await openStart();
    await loadSidebar();
    if (!state.current && state.accounts.length) await openStart();
  } else {
    await loadSidebar();
    // Start with the unified inbox of the last selected group (or the view
    // this window was opened for).
    if (state.accounts.length) await openStart();
    else if (!startView) openAccountDialog();
  }
  scheduleChecks();
  updateBadge();
  loadScheduled();
  // Mails was started through a mailto: link.
  const mailto = await api.pendingMailto().catch(() => null);
  if (mailto && state.accounts.length) openCompose({ ...mailto, text: mailto.body });
}

init();
