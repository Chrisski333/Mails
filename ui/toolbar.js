/**
 * The toolbar of the reading pane and its "More actions" menu, customisable
 * like Firefox's toolbar (layout and pure rules: shared/toolbar.js).
 *
 *  - Right-click on the toolbar → "Edit toolbar" starts the edit mode.
 *  - In edit mode the buttons do nothing when clicked; they can be dragged
 *    within the toolbar (new order), into the "More actions" panel shown
 *    below it, or into the palette of unused actions - and back. The
 *    palette always offers a separator ("|" in the toolbar, a line in the
 *    menu) that can be dragged in as often as wanted; dropping a separator
 *    onto the palette removes it.
 *  - Every entry also has a context menu with the same moves (for the
 *    keyboard and for touch pads without comfortable dragging).
 *  - Changes are saved at once (settings.readerToolbar); other windows get
 *    them through "state:changed". "Restore default" brings back the
 *    layout of earlier versions, "Done" (or Escape) ends the edit mode.
 *  - An empty "More actions" menu is shown only in edit mode, so that it
 *    can be filled again.
 *
 * Uses the globals of app.js (state, api, t, icon, esc, $, guard, toast,
 * contextMenu, messageAction, inJunk, tagMenuBelow).
 */
const ReaderToolbar = (() => {
  const TB = window.MailToolbar;
  const ITEM = Object.fromEntries(TB.ITEMS.map((x) => [x.id, x]));
  /** Drag data type (only drags started here are accepted). */
  const DRAG_TYPE = 'application/x-mails-toolbar';
  let editing = false;
  /** The entry being dragged: { id, from, index }. */
  let dragged = null;

  const bar = () => $('#reader-content .toolbar');
  const layout = () => TB.clean(state.settings.readerToolbar);

  /** Is the open message in the spam folder? (The spam action then means "Not spam".) */
  const spamIsNot = () => !!(state.selected && inJunk(state.selected.summary));
  /** The action of an entry for the open message. */
  const actOf = (id) => (id === 'spam' ? (spamIsNot() ? 'notJunk' : 'junk') : id);
  /** Icon and label of an entry (the spam action follows the open message). */
  function look(id) {
    if (id === 'spam' && spamIsNot()) return { icon: 'notJunk', label: t('notSpam') };
    return { icon: ITEM[id].icon, label: t(ITEM[id].label) };
  }

  /* ---------------------------------------------------------------- */
  /* Showing                                                           */
  /* ---------------------------------------------------------------- */

  /** A toolbar button (or separator) for position `index` of the bar. */
  function barEntry(id, index) {
    if (id === TB.SEP) {
      const s = document.createElement('span');
      s.className = 'tb-sep';
      s.setAttribute('role', 'separator');
      s.title = t('toolbarSeparator');
      return prepare(s, id, 'bar', index);
    }
    const it = ITEM[id];
    const { icon: ic, label } = look(id);
    const b = document.createElement('button');
    b.className = (it.text ? '' : 'icon-btn') + (it.danger ? ' danger' : '');
    b.dataset.item = id;
    b.dataset.act = actOf(id);
    b.title = label;
    b.setAttribute('aria-label', label);
    b.innerHTML = icon(ic) + (it.text ? `<span>${esc(label)}</span>` : '');
    b.onclick = (e) => {
      if (editing) { e.preventDefault(); return; }
      if (id === 'tag') tagMenuBelow(b);
      else messageAction(actOf(id));
    };
    return prepare(b, id, 'bar', index);
  }

  /**
   * Build the toolbar from the saved layout. Separators at the edges or
   * next to each other are left out outside the edit mode (in edit mode
   * every separator is shown, so it can be moved or removed).
   */
  function render() {
    const tb = bar();
    if (!tb) return;
    const l = layout();
    tb.querySelectorAll('[data-item], .tb-sep').forEach((el) => el.remove());
    const more = $('#btn-more-actions');
    const shown = editing ? l.bar : TB.tidy(l.bar);
    // In edit mode each entry knows its index in the saved list (for moving it).
    shown.forEach((id, i) => tb.insertBefore(barEntry(id, editing ? i : -1), more));
    // "More actions": hidden while empty, except in edit mode.
    const hasMore = l.more.some((id) => id !== TB.SEP);
    more.classList.toggle('hidden', !hasMore && !editing);
    more.title = t('moreActions');
    tb.classList.toggle('tb-editing', editing);
    if (editing) renderEditor(l);
  }
  /** The "More actions" menu (outside the edit mode). */
  function openMore(e) {
    if (editing) return;
    const l = layout();
    const r = e.currentTarget.getBoundingClientRect();
    const items = TB.tidy(l.more).map((id) => {
      if (id === TB.SEP) return '-';
      const { icon: ic, label } = look(id);
      const action = id === 'tag' ? () => tagMenuBelow($('#btn-more-actions')) : () => messageAction(actOf(id));
      return { icon: ic, label, danger: !!ITEM[id].danger, action };
    });
    if (items.length) contextMenu({ preventDefault() {}, target: e.currentTarget, clientX: r.right, clientY: r.bottom + 4 }, items);
  }

  /** After the open message changed: the spam action shows "Spam" or "Not spam". */
  function update() {
    const b = bar()?.querySelector('[data-item="spam"]');
    if (!b) return;
    const { icon: ic, label } = look('spam');
    b.dataset.act = actOf('spam');
    b.title = label;
    b.setAttribute('aria-label', label);
    b.innerHTML = icon(ic);
  }

  /* ---------------------------------------------------------------- */
  /* Edit mode                                                         */
  /* ---------------------------------------------------------------- */

  /** Right-click on the toolbar. */
  function onContextMenu(e) {
    if (editing) return; // entries have their own menu in edit mode
    contextMenu(e, [{ icon: 'edit', label: t('editToolbar'), action: start }]);
  }

  function start() {
    if (editing) return;
    editing = true;
    document.addEventListener('keydown', onKey, true);
    render();
    toast(t('editToolbarHint'));
  }

  function stop() {
    if (!editing) return;
    editing = false;
    document.removeEventListener('keydown', onKey, true);
    $('#tb-editor')?.remove();
    render();
  }

  function onKey(e) {
    if (e.key === 'Escape' && !document.querySelector('#ctx-menu')) { e.preventDefault(); e.stopPropagation(); stop(); }
  }

  /** Save a new layout and show it. */
  async function save(next) {
    state.settings.readerToolbar = next;
    render();
    const saved = await guard(() => api.saveSettings({ readerToolbar: next }));
    if (saved) state.settings.readerToolbar = saved.readerToolbar;
  }

  /** Move an entry (see MailToolbar.move) and save. */
  function moveEntry(spec) {
    return save(TB.move(layout(), spec));
  }

  /** An entry of the "More actions" panel or of the palette. */
  function listEntry(id, zone, index) {
    const el = document.createElement('div');
    el.className = 'tb-entry' + (id === TB.SEP ? ' tb-entry-sep' : '');
    el.tabIndex = 0;
    if (id === TB.SEP) {
      el.innerHTML = `${icon('separator')}<span>${esc(t('toolbarSeparator'))}</span>`;
    } else {
      const { icon: ic, label } = look(id);
      el.innerHTML = `${icon(ic)}<span>${esc(label)}</span>`;
      el.dataset.item = id;
    }
    return prepare(el, id, zone, index);
  }

  /** The panel below the toolbar: "More actions", unused actions, buttons. */
  function renderEditor(l) {
    let ed = $('#tb-editor');
    if (!ed) {
      ed = document.createElement('section');
      ed.id = 'tb-editor';
      ed.setAttribute('aria-label', t('editToolbar'));
      bar().after(ed);
    }
    ed.innerHTML = `
      <p class="hint">${esc(t('editToolbarHint'))}</p>
      <div class="tb-columns">
        <div><h3>${esc(t('moreActions'))}</h3><div class="tb-zone" data-zone="more"></div></div>
        <div><h3>${esc(t('toolbarUnused'))}</h3><div class="tb-zone" data-zone="palette"></div></div>
      </div>
      <div class="row"><button id="tb-reset">${esc(t('toolbarReset'))}</button><span class="spacer"></span>
        <button id="tb-done" class="primary">${esc(t('done'))}</button></div>`;
    const more = $('[data-zone="more"]', ed);
    l.more.forEach((id, i) => more.append(listEntry(id, 'more', i)));
    if (!l.more.length) more.append(Object.assign(document.createElement('p'), { className: 'hint tb-empty', textContent: t('toolbarMoreEmpty') }));
    const pal = $('[data-zone="palette"]', ed);
    // The separator is always there (an endless supply).
    pal.append(listEntry(TB.SEP, 'palette', -1));
    TB.unused(l).forEach((id) => pal.append(listEntry(id, 'palette', -1)));
    for (const z of [more, pal, bar()]) dropZone(z, z === bar() ? 'bar' : z.dataset.zone);
    $('#tb-reset', ed).onclick = () => save(TB.clean(null));
    $('#tb-done', ed).onclick = () => stop();
  }

  /**
   * Make an entry draggable in edit mode, with a context menu offering
   * the same moves.
   */
  function prepare(el, id, zone, index) {
    el.dataset.zone = zone;
    el.dataset.index = String(index);
    if (!editing) return el;
    el.draggable = true;
    el.classList.add('tb-draggable');
    el.addEventListener('dragstart', (e) => {
      dragged = { id, from: zone, index: Number(el.dataset.index) };
      e.dataTransfer.setData(DRAG_TYPE, id);
      e.dataTransfer.effectAllowed = 'move';
      el.classList.add('tb-dragging');
    });
    el.addEventListener('dragend', () => { dragged = null; el.classList.remove('tb-dragging'); clearMarks(); });
    el.addEventListener('contextmenu', (e) => {
      e.stopPropagation();
      const spec = { id, from: zone, index: Number(el.dataset.index) };
      const items = [];
      if (zone !== 'bar') items.push({ icon: 'add', label: t('toolbarToBar'), action: () => moveEntry({ ...spec, to: 'bar' }) });
      if (zone !== 'more') items.push({ icon: 'more', label: t('toolbarToMore'), action: () => moveEntry({ ...spec, to: 'more' }) });
      if (zone === 'bar' || zone === 'more') {
        const list = layout()[zone];
        const i = spec.index;
        if (i > 0) items.push({ icon: zone === 'bar' ? 'arrowLeft' : 'arrowUp', label: t(zone === 'bar' ? 'toolbarLeft' : 'toolbarUp'), action: () => moveEntry({ ...spec, to: zone, at: i - 1 }) });
        if (i < list.length - 1) items.push({ icon: zone === 'bar' ? 'arrowRight' : 'arrowDown', label: t(zone === 'bar' ? 'toolbarRight' : 'toolbarDown'), action: () => moveEntry({ ...spec, to: zone, at: i + 2 }) });
        items.push('-', { icon: 'close', label: t(id === TB.SEP ? 'toolbarRemoveSep' : 'toolbarRemove'), action: () => moveEntry({ ...spec, to: 'palette' }) });
      }
      contextMenu(e, items);
    });
    return el;
  }

  function clearMarks() {
    document.querySelectorAll('.tb-drop-before, .tb-drop-after, .tb-drop-zone').forEach((x) => x.classList.remove('tb-drop-before', 'tb-drop-after', 'tb-drop-zone'));
  }

  /**
   * Position in a zone where a drop at (x, y) puts the entry: before the
   * first entry whose middle lies after the pointer (horizontal in the
   * toolbar, vertical in the menu panel).
   */
  function dropIndex(zoneEl, zone, e) {
    const entries = [...zoneEl.children].filter((c) => c.dataset.zone === zone && Number(c.dataset.index) >= 0);
    for (const c of entries) {
      const r = c.getBoundingClientRect();
      const before = zone === 'bar'
        ? (e.clientY < r.bottom && e.clientX < r.left + r.width / 2) || e.clientY < r.top
        : e.clientY < r.top + r.height / 2;
      if (before) return { at: Number(c.dataset.index), mark: c, side: 'before' };
    }
    const last = entries[entries.length - 1];
    return { at: layout()[zone].length, mark: last, side: 'after' };
  }

  function dropZone(zoneEl, zone) {
    if (zoneEl.dataset.dropReady === '1') return;
    zoneEl.dataset.dropReady = '1';
    zoneEl.addEventListener('dragover', (e) => {
      if (!editing || !dragged || !e.dataTransfer.types.includes(DRAG_TYPE)) return;
      e.preventDefault();
      e.dataTransfer.dropEffect = 'move';
      clearMarks();
      zoneEl.classList.add('tb-drop-zone');
      if (zone === 'palette') return;
      const { mark, side } = dropIndex(zoneEl, zone, e);
      mark?.classList.add(side === 'before' ? 'tb-drop-before' : 'tb-drop-after');
    });
    zoneEl.addEventListener('dragleave', (e) => { if (!zoneEl.contains(e.relatedTarget)) zoneEl.classList.remove('tb-drop-zone'); });
    zoneEl.addEventListener('drop', (e) => {
      if (!editing || !dragged) return;
      e.preventDefault();
      const spec = { ...dragged, to: zone };
      // Dropped onto the "More actions" button: into the menu, at its end.
      if (zone === 'bar' && e.target.closest?.('#btn-more-actions')) spec.to = 'more';
      else if (zone !== 'palette') spec.at = dropIndex(zoneEl, zone, e).at;
      clearMarks();
      dragged = null;
      // A drop onto the palette of what came from there changes nothing.
      if (spec.from === 'palette' && zone === 'palette') return;
      moveEntry(spec);
    });
  }

  /** Wire the toolbar once (init of app.js). */
  function init() {
    const tb = bar();
    tb.addEventListener('contextmenu', onContextMenu);
    $('#btn-more-actions').onclick = (e) => openMore(e);
    render();
  }

  return { init, render, update, start, stop, isEditing: () => editing };
})();
