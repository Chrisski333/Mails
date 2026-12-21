'use strict';
/*
 * Templates and text snippets.
 *
 * Two kinds of stored text, kept together in settings.templates (see
 * store.js cleanTemplates):
 *   - a template ("Vorlage") is a whole message: subject and text. Chosen
 *     in the composer, it fills the subject (if still empty) and puts its
 *     text above the signature (or at the cursor when text was already
 *     written);
 *   - a text snippet ("Textbaustein") is a piece of text inserted at the
 *     cursor. It may have a shortcut: typing the shortcut and pressing Tab
 *     in the composer replaces it with the snippet.
 * Both may contain placeholders that are filled when inserted:
 *   {name} / {firstname}  name / first name of the first recipient
 *   {myname}               the sender's name
 *   {date}                 today's date
 * Text is stored as HTML written by Mails's own editor; it is cleaned
 * with DOMPurify again whenever it is inserted.
 *
 * Templates are created in the composer ("Save as template", "Save
 * selection as text snippet") and managed in their own dialog (menu File →
 * Templates and text snippets, or from the composer's template menu).
 */

/** All stored templates and snippets. */
const allTemplates = () => (state.settings.templates || []).filter((x) => x && x.id);

/** Store the list (normalised by the core). */
async function saveTemplates(list) {
  state.settings = await guard(() => api.saveSettings({ templates: list })) || state.settings;
}

/** Sanitised HTML of a template, safe for the editor. */
function templateHtml(html) {
  return DOMPurify.sanitize(String(html || ''), {
    FORBID_TAGS: ['style', 'form', 'input', 'button', 'script', 'iframe', 'video', 'audio'],
    FORBID_ATTR: ['class', 'id']
  });
}

/** Plain text of template HTML (for plain-text messages). */
function templateText(html) {
  const box = document.createElement('div');
  box.innerHTML = templateHtml(html);
  return htmlToText(box).replace(/\n+$/, '');
}

/**
 * Fill the placeholders of a text. Values are inserted as text (escaped
 * for HTML when `asHtml`), never as markup.
 * @param {string} text template HTML or plain text
 * @param {{name?:string, firstname?:string, myname?:string}} ctx
 */
function fillPlaceholders(text, ctx, asHtml = true) {
  const val = (v) => (asHtml ? esc(v || '') : String(v || ''));
  const today = new Date().toLocaleDateString(state.info?.locale || undefined, { day: 'numeric', month: 'long', year: 'numeric' });
  return String(text || '')
    .replace(/\{name\}/gi, () => val(ctx.name))
    .replace(/\{firstname\}/gi, () => val(ctx.firstname))
    .replace(/\{myname\}/gi, () => val(ctx.myname))
    .replace(/\{date\}/gi, () => val(today));
}

/**
 * Name and first name of the first recipient of an address field
 * ("Anna Berg <anna@example.org>, …"); without a display name the address
 * book is asked, then the part before the @ is used.
 */
async function recipientNames(toValue) {
  const first = String(toValue || '').split(/[,;]/).map((s) => s.trim()).find(Boolean) || '';
  const m = /^\s*"?([^"<]*?)"?\s*<([^>]+)>\s*$/.exec(first);
  let name = m ? m[1].trim() : '';
  const address = (m ? m[2] : first).trim().toLowerCase();
  if (!name && address.includes('@')) {
    const found = await api.suggestContacts(address).catch(() => []);
    name = found.find((x) => String(x.address || '').toLowerCase() === address)?.name || '';
  }
  if (!name && address.includes('@')) name = address.split('@')[0];
  return { name, firstname: name.split(/\s+/)[0] || '' };
}

/**
 * The template menu of the composer.
 * @param {MouseEvent} e the click on the button
 * @param {object} c the composer's functions (see compose.js templateHooks)
 */
function templateMenu(e, c) {
  const list = allTemplates();
  const templates = list.filter((x) => x.kind === 'template');
  const snippets = list.filter((x) => x.kind === 'snippet');
  const r = e.currentTarget.getBoundingClientRect();
  const items = [];
  for (const x of templates) items.push({ label: x.name, icon: 'template', action: () => c.applyTemplate(x) });
  if (templates.length && snippets.length) items.push('-');
  for (const x of snippets) items.push({ label: x.shortcut ? `${x.name}  (${x.shortcut} ⇥)` : x.name, icon: 'edit', action: () => c.insertSnippet(x) });
  if (!list.length) items.push({ label: t('noTemplates'), icon: 'template', disabled: true, action: () => {} });
  items.push('-',
    { label: t('saveAsTemplate'), icon: 'add', action: () => saveComposerAsTemplate(c) },
    { label: t('saveSelectionAsSnippet'), icon: 'add', disabled: !c.selectionHtml(), action: () => saveSelectionAsSnippet(c) },
    { label: `${t('manageTemplates')}…`, icon: 'settings', action: () => openTemplatesDialog() });
  // Opened above the button: it sits at the bottom of the composer.
  contextMenu({ preventDefault() {}, target: e.currentTarget, clientX: r.left, clientY: r.top - 8 - (items.length * 34) }, items);
}

/** "Save as template": subject and own text (without signature and quote). */
async function saveComposerAsTemplate(c) {
  const name = await askText(t('saveAsTemplate'), c.subject() || t('template'), t('save'));
  if (!name) return;
  const html = c.ownHtml();
  await saveTemplates([...allTemplates(), { id: uid(), kind: 'template', name, subject: c.subject(), html, shortcut: '' }]);
  toast(t('templateSaved', { name }));
}

/** "Save selection as text snippet". */
async function saveSelectionAsSnippet(c) {
  const html = c.selectionHtml();
  if (!html) return;
  const box = document.createElement('div');
  box.innerHTML = html;
  const suggestion = box.textContent.trim().split(/\s+/).slice(0, 4).join(' ');
  const name = await askText(t('saveSelectionAsSnippet'), suggestion, t('save'));
  if (!name) return;
  await saveTemplates([...allTemplates(), { id: uid(), kind: 'snippet', name, subject: '', html, shortcut: '' }]);
  toast(t('templateSaved', { name }));
}

/** The snippet whose shortcut was typed (case ignored). */
function snippetByShortcut(word) {
  const w = String(word || '').toLowerCase();
  return w ? allTemplates().find((x) => x.kind === 'snippet' && x.shortcut && x.shortcut.toLowerCase() === w) : null;
}

/**
 * Manage templates and snippets: a list on the left, the chosen entry on
 * the right (name, kind, subject or shortcut, text). It has its own
 * dialog element, so it can open above the composer.
 */
function openTemplatesDialog() {
  let dlg = $('#templates-dlg');
  if (!dlg) {
    dlg = document.createElement('dialog');
    dlg.id = 'templates-dlg';
    document.body.append(dlg);
  }
  let list = allTemplates().map((x) => ({ ...x }));
  let current = list[0]?.id || null;
  let dirty = false;
  const render = () => {
    const sel = list.find((x) => x.id === current);
    const group = (kind, title) => {
      const entries = list.filter((x) => x.kind === kind);
      return `<div class="tpl-group">${esc(title)}</div>${entries.map((x) => `<button type="button" class="tpl-item ${x.id === current ? 'active' : ''}" data-id="${esc(x.id)}">
        ${icon(kind === 'template' ? 'template' : 'edit')}<span>${esc(x.name)}</span>${x.shortcut ? `<span class="muted">${esc(x.shortcut)}</span>` : ''}</button>`).join('') ||
        `<p class="muted tpl-none">${esc(t('noneYet'))}</p>`}`;
    };
    dlg.innerHTML = `
      <div class="modal-head">${esc(t('manageTemplates'))}</div>
      <div class="modal-body tpl-body">
        <div class="tpl-list">${group('template', t('templates'))}${group('snippet', t('snippets'))}</div>
        <div class="tpl-edit">${sel ? `
          <label class="field">${esc(t('name'))} <input name="name" value="${esc(sel.name)}" maxlength="200"></label>
          <label class="field">${esc(t('templateKind'))} <select name="kind">
            <option value="template" ${sel.kind === 'template' ? 'selected' : ''}>${esc(t('template'))}</option>
            <option value="snippet" ${sel.kind === 'snippet' ? 'selected' : ''}>${esc(t('snippet'))}</option></select></label>
          <label class="field ${sel.kind === 'template' ? '' : 'hidden'}" id="tpl-subject">${esc(t('subject'))} <input name="subject" value="${esc(sel.subject || '')}"></label>
          <label class="field ${sel.kind === 'snippet' ? '' : 'hidden'}" id="tpl-shortcut">${esc(t('snippetShortcut'))} <input name="shortcut" value="${esc(sel.shortcut || '')}" maxlength="30" placeholder="mfg"></label>
          <div class="editor tpl-editor" contenteditable="true" spellcheck="true" role="textbox" aria-multiline="true" aria-label="${esc(t('templateText'))}"></div>
          <p class="hint">${esc(t('templatePlaceholders'))} <code>{name} {firstname} {myname} {date}</code></p>`
          : `<p class="muted">${esc(t('templatesEmpty'))}</p>`}
        </div>
      </div>
      <div class="modal-foot">
        <button type="button" id="tpl-new">${icon('add')}<span>${esc(t('newTemplate'))}</span></button>
        <button type="button" id="tpl-delete" class="danger" ${sel ? '' : 'disabled'}>${icon('trash')}<span>${esc(t('delete'))}</span></button>
        <span class="spacer"></span>
        <button type="button" id="tpl-cancel">${esc(t('cancel'))}</button>
        <button type="button" id="tpl-save" class="primary">${esc(t('save'))}</button></div>`;
    const ed = $('.tpl-editor', dlg);
    if (ed && sel) ed.innerHTML = templateHtml(sel.html) || '<p><br></p>';
    // Every change goes straight into the working copy of the list.
    const take = () => {
      if (!sel) return;
      sel.name = $('[name="name"]', dlg).value.trim() || sel.name;
      sel.kind = $('[name="kind"]', dlg).value;
      sel.subject = $('[name="subject"]', dlg).value;
      sel.shortcut = $('[name="shortcut"]', dlg).value.trim().replace(/\s+/g, '');
      sel.html = ed.innerHTML;
      dirty = true;
    };
    dlg.querySelectorAll('.tpl-edit input, .tpl-edit select').forEach((el) => el.addEventListener('input', take));
    ed?.addEventListener('input', take);
    $('[name="kind"]', dlg)?.addEventListener('change', () => { take(); render(); });
    $('[name="name"]', dlg)?.addEventListener('change', () => { take(); render(); });
    dlg.querySelectorAll('.tpl-item').forEach((b) => { b.onclick = () => { take(); current = b.dataset.id; render(); }; });
    $('#tpl-new', dlg).onclick = () => {
      take();
      const x = { id: uid(), kind: 'template', name: t('newTemplate'), subject: '', html: '<p><br></p>', shortcut: '' };
      list.push(x);
      current = x.id;
      dirty = true;
      render();
      $('[name="name"]', dlg).select();
    };
    $('#tpl-delete', dlg).onclick = () => {
      list = list.filter((x) => x.id !== current);
      current = list[0]?.id || null;
      dirty = true;
      render();
    };
    $('#tpl-cancel', dlg).onclick = () => dlg.close();
    $('#tpl-save', dlg).onclick = async () => {
      take();
      // Shortcuts must be unique: a later duplicate loses its shortcut.
      const seen = new Set();
      for (const x of list) {
        const k = (x.shortcut || '').toLowerCase();
        if (x.kind !== 'snippet' || !k) { x.shortcut = ''; continue; }
        if (seen.has(k)) x.shortcut = '';
        seen.add(k);
      }
      if (dirty) await saveTemplates(list);
      dlg.close();
    };
  };
  render();
  dlg.showModal();
}
