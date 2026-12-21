'use strict';
/**
 * Tags: coloured labels on messages (user interface).
 *
 * Loaded before app.js; shares its globals (state, api, t, esc, $, guard,
 * toast, icon, contextMenu, renderList, selectedMessages, ...).
 *
 * The tags are defined in the settings: [{ id, name, color, keyword }].
 * The server keeps them with the message, so they appear in other mail
 * programs and on other computers too:
 *  - IMAP servers as keywords (`keyword`; Thunderbird's five standard tags
 *    use $label1…$label5, so tags set there show up here and back),
 *  - Gmail as labels and Outlook / Microsoft 365 as categories (`name`),
 *  - POP3 accounts only on this computer.
 * A message summary carries `tags`: the keywords, labels or categories as
 * the server has them; a tag of the settings matches its keyword or its
 * name (case ignored). Keywords and labels nobody defined are not shown.
 */

/** Translation keys of the standard tags (their names follow the language until renamed). */
const DEFAULT_TAG_NAMES = { important: 'tagImportant', work: 'tagWork', personal: 'tagPersonal', todo: 'tagTodo', later: 'tagLater' };

/** All tags of the settings, in their order. */
const allTags = () => state.settings.tags || [];

/** Shown name of a tag. */
function tagName(tag) {
  if (tag.name) return tag.name;
  return DEFAULT_TAG_NAMES[tag.id] ? t(DEFAULT_TAG_NAMES[tag.id]) : tag.keyword;
}

const lowerText = (x) => String(x || '').toLowerCase();

/** Does a keyword / label / category of the server mean this tag? */
function tagMatches(tag, value) {
  const v = lowerText(value);
  return v !== '' && (v === lowerText(tag.keyword) || v === lowerText(tagName(tag)));
}

/** Does a message carry a tag? */
const hasTag = (m, tag) => (m?.tags || []).some((v) => tagMatches(tag, v));

/** Tags of a message, in the order of the settings. */
function tagsOf(m) {
  if (!m?.tags?.length) return [];
  return allTags().filter((tag) => hasTag(m, tag));
}

/** What the core needs to set or remove a tag on the server. */
const tagRef = (tag) => ({ name: tagName(tag), keyword: tag.keyword });

/**
 * The standard tags have no name of their own at first. Gmail and Outlook
 * keep tags by name, so the names are written into the settings once, in
 * the language in use: the labels on the server stay the same afterwards,
 * whatever language is chosen later.
 */
async function nameDefaultTags() {
  if (!allTags().some((x) => !x.name)) return;
  const tags = allTags().map((x) => ({ ...x, name: tagName(x) }));
  state.settings = await api.saveSettings({ tags }).catch(() => state.settings) || state.settings;
}

/**
 * IMAP keyword for a new tag, made from its name like Thunderbird does:
 * lower case, without spaces and characters IMAP does not allow.
 */
function keywordFor(name, taken) {
  const base = String(name).normalize('NFKD').replace(/[̀-ͯ]/g, '').toLowerCase()
    .replace(/[^\x21-\x7e]|[(){}%*"\\\]]/g, '_').replace(/^\$+/, '').slice(0, 48) || 'tag';
  let k = base;
  for (let n = 2; taken.has(k.toLowerCase()); n++) k = `${base}_${n}`;
  return k;
}

/* ------------------------------------------------------------------ */
/* Setting and removing tags                                           */
/* ------------------------------------------------------------------ */

/**
 * Set (on = true) or remove a tag on messages. The server answers with the
 * message's tags afterwards; the list and the reading pane follow.
 */
async function setTagOn(list, tag, on) {
  let failed = false;
  for (const m of list) {
    if (hasTag(m, tag) === on) continue;
    const res = await guard(() => api.setTags(m.accountId, m.folder, m.uid, on ? [tagRef(tag)] : [], on ? [] : [tagRef(tag)]));
    if (Array.isArray(res)) m.tags = res;
    else failed = true;
  }
  refreshTagViews();
  return !failed;
}

/** Set a tag on all messages of the list, or remove it when all have it. */
function toggleTag(tag, list = selectedMessages()) {
  if (!list.length) return undefined;
  return setTagOn(list, tag, !list.every((m) => hasTag(m, tag)));
}

/** Remove all tags from the messages. */
async function clearTags(list = selectedMessages()) {
  for (const m of list) {
    const own = tagsOf(m);
    if (!own.length) continue;
    const res = await guard(() => api.setTags(m.accountId, m.folder, m.uid, [], own.map(tagRef)));
    if (Array.isArray(res)) m.tags = res;
  }
  refreshTagViews();
}

/** Show changed tags in the list and the reading pane. */
function refreshTagViews() {
  renderList();
  renderMessageTags(state.selected?.summary);
}

/** Keys 1–9 set the n-th tag, 0 removes all (like Thunderbird). */
function tagKey(key) {
  if (key === '0') { clearTags(); return true; }
  const tag = allTags()[Number(key) - 1];
  if (!tag) return false;
  toggleTag(tag);
  return true;
}

/**
 * Menu with all tags (checked = all chosen messages have it), "Remove all
 * tags" and "Manage tags…".
 * @param {{clientX:number, clientY:number, target?:Element, preventDefault:Function}} e position
 */
function tagMenu(e, list = selectedMessages()) {
  const items = allTags().map((tag, i) => ({
    swatch: tag.color,
    label: tagName(tag) + (i < 9 ? ` ${i + 1}` : ''),
    checked: list.length > 0 && list.every((m) => hasTag(m, tag)),
    action: () => toggleTag(tag, list)
  }));
  if (items.length) items.push('-');
  items.push(
    { icon: 'close', label: t('removeAllTags'), disabled: !list.some((m) => tagsOf(m).length), action: () => clearTags(list) },
    { icon: 'tag', label: `${t('manageTags')}…`, action: openTagsDialog }
  );
  contextMenu(e, items);
}

/** The tag menu below a button (toolbar of the reading pane, several messages). */
function tagMenuBelow(button) {
  const r = button.getBoundingClientRect();
  tagMenu({ preventDefault() {}, target: button, clientX: r.left, clientY: r.bottom + 4 });
}

/** The tag menu below the toolbar button of the reading pane (menu, keyboard). */
function tagMenuFromToolbar() {
  const b = $('#reader-content:not(.hidden) .toolbar [data-act="tag"]') || $('#reader-multi:not(.hidden) [data-act="tag"]');
  if (b) { tagMenuBelow(b); return; }
  // No tag button in the toolbar (moved into "More actions", see toolbar.js).
  const more = $('#reader-content:not(.hidden) #btn-more-actions:not(.hidden)');
  if (more) { tagMenuBelow(more); return; }
  tagMenu({ preventDefault() {}, clientX: window.innerWidth / 2, clientY: 80 });
}

/* ------------------------------------------------------------------ */
/* Showing tags                                                        */
/* ------------------------------------------------------------------ */

/**
 * Coloured dots for a list row (all messages of a conversation).
 * Colours are set through the DOM afterwards (applyTagColors), not as
 * inline style attributes.
 */
function tagDotsHtml(messages) {
  const seen = new Set();
  const tags = [];
  for (const m of messages) for (const tag of tagsOf(m)) if (!seen.has(tag.id)) { seen.add(tag.id); tags.push(tag); }
  if (!tags.length) return '';
  return `<span class="tag-dots" title="${esc(tags.map(tagName).join(', '))}">${tags.map((tag) =>
    `<span class="tag-dot" data-color="${esc(tag.color)}"></span>`).join('')}</span>`;
}

/** Give elements with data-color their colour (dots, pills, swatches). */
function applyTagColors(root) {
  root.querySelectorAll('[data-color]').forEach((el) => {
    const c = el.dataset.color;
    if (/^#[0-9a-f]{6}$/i.test(c)) el.style.setProperty('--tag-color', c);
  });
}

/** Tags of the shown message, as pills under the sender (click: tag menu). */
function renderMessageTags(summary) {
  const box = $('#msg-tags');
  if (!box) return;
  const tags = tagsOf(summary);
  box.classList.toggle('hidden', !tags.length);
  box.innerHTML = tags.map((tag) => `<button class="tag-pill" data-color="${esc(tag.color)}" data-id="${esc(tag.id)}" title="${esc(t('removeTag'))}">
    <span>${esc(tagName(tag))}</span>${icon('close')}</button>`).join('');
  applyTagColors(box);
  box.querySelectorAll('.tag-pill').forEach((b) => {
    b.onclick = () => { const tag = allTags().find((x) => x.id === b.dataset.id); if (tag && summary) setTagOn([summary], tag, false); };
  });
}

/* ------------------------------------------------------------------ */
/* Managing tags                                                       */
/* ------------------------------------------------------------------ */

/**
 * Dialog for the tags: name, colour, order (up/down), new and delete.
 * Renaming a tag does not rename it on the server; for Gmail and Outlook a
 * renamed tag is a new label or category (the dialog says so).
 */
function openTagsDialog() {
  const dlg = $('#picker');
  if (dlg.open) dlg.close();
  let tags = structuredClone(allTags()).map((x) => ({ ...x, name: tagName(x) }));
  // Wider than the other small dialogs of #picker (see styles.css).
  dlg.classList.add('tags');
  dlg.onclose = () => { dlg.classList.remove('tags'); dlg.onclose = null; };
  dlg.innerHTML = `
    <div class="modal-head">${icon('tag')} ${esc(t('manageTags'))}</div>
    <div class="modal-body">
      <p class="hint">${esc(t('tagsHint'))}</p>
      <div id="tg-list" class="stack"></div>
      <div class="row tag-row"><input id="tg-new-name" class="tg-name" placeholder="${esc(t('tagName'))}">
        <input id="tg-new-color" type="color" value="#808080" title="${esc(t('tagColor'))}">
        <button id="tg-add">${icon('add')}<span>${esc(t('newTag'))}</span></button></div>
    </div>
    <div class="modal-foot"><span class="spacer"></span>
      <button id="tg-cancel">${esc(t('cancel'))}</button><button id="tg-save" class="primary">${esc(t('save'))}</button></div>`;

  const render = () => {
    const list = $('#tg-list', dlg);
    list.innerHTML = tags.length ? '' : `<p class="muted">${esc(t('noTags'))}</p>`;
    tags.forEach((tag, i) => {
      const row = document.createElement('div');
      row.className = 'row tag-row';
      row.innerHTML = `<input type="color" value="${esc(tag.color)}" title="${esc(t('tagColor'))}">
        <input class="tg-name" value="${esc(tag.name)}">
        <span class="muted tag-key" title="${esc(t('tagKeyword'))}">${esc(tag.keyword)}${i < 9 ? ` · ${i + 1}` : ''}</span>
        <button class="icon-btn" data-move="-1" title="${esc(t('moveUp'))}" ${i ? '' : 'disabled'}>${icon('chevron', 'up')}</button>
        <button class="icon-btn danger" title="${esc(t('delete'))}">${icon('trash')}</button>`;
      $('input[type="color"]', row).oninput = (e) => { tag.color = e.target.value; };
      $('.tg-name', row).oninput = (e) => { tag.name = e.target.value; };
      $('[data-move]', row).onclick = () => { tags.splice(i - 1, 0, tags.splice(i, 1)[0]); render(); };
      $('.danger', row).onclick = () => { tags.splice(i, 1); render(); };
      list.append(row);
    });
  };
  const add = () => {
    const name = $('#tg-new-name', dlg).value.trim();
    if (!name) return;
    if (tags.some((x) => lowerText(x.name) === lowerText(name))) { toast(t('tagExists'), true); return; }
    const keyword = keywordFor(name, new Set(tags.map((x) => lowerText(x.keyword))));
    tags.push({ id: uid(), name, color: $('#tg-new-color', dlg).value, keyword });
    $('#tg-new-name', dlg).value = '';
    render();
  };
  $('#tg-add', dlg).onclick = add;
  $('#tg-new-name', dlg).onkeydown = (e) => { if (e.key === 'Enter') { e.preventDefault(); add(); } };
  $('#tg-cancel', dlg).onclick = () => dlg.close();
  $('#tg-save', dlg).onclick = async () => {
    tags = tags.map((x) => ({ ...x, name: x.name.trim() || tagName(x) }));
    const saved = await guard(() => api.saveSettings({ tags }));
    if (!saved) return;
    state.settings = saved;
    dlg.close();
    renderSidebar();
    refreshTagViews();
  };
  render();
  dlg.showModal();
}
