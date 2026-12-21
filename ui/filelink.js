'use strict';
/**
 * Large attachments as links (user interface, point 27 of the feature
 * list): the services in the settings and the upload from the composer.
 * The uploads themselves run in the core (src-tauri/src/filelink.rs);
 * passwords and sign-ins never reach this window.
 *
 * Loaded before app.js; shares its globals (state, api, t, esc, $, guard,
 * toast, icon, fmtSize, ...).
 */

/** Kinds of services: [type, label key, needs password?]. */
const FILELINK_KINDS = [['nextcloud', 'filelinkNextcloud'], ['webdav', 'filelinkWebdav'], ['onedrive', 'filelinkOneDrive'], ['gdrive', 'filelinkGDrive']];

/** The services ([{ id, type, name, ... }]), read when needed. */
async function loadFilelinks() {
  state.filelinks = await api.filelinks().catch(() => []) || [];
  return state.filelinks;
}

/** Name of a service for lists: "Name (Nextcloud)". */
function filelinkLabel(f) {
  const kind = t(FILELINK_KINDS.find((k) => k[0] === f.type)?.[1] || 'filelinkWebdav');
  return f.name && f.name !== f.type ? `${f.name} (${kind})` : kind;
}

/* ------------------------------------------------------------------ */
/* Settings                                                            */
/* ------------------------------------------------------------------ */

/** The part of the settings dialog (filled by wireFilelinkSettings). */
function filelinkSettingsHtml(s) {
  return `<fieldset class="filelink-settings"><legend>${esc(t('filelinks'))}</legend>
    <p class="hint">${esc(t('filelinksHint'))}</p>
    <div id="fl-list"></div>
    <div class="row"><button id="fl-add">${icon('add')}<span>${esc(t('filelinkAdd'))}</span></button><span class="spacer"></span>
      <label class="inline">${esc(t('filelinkThreshold'))} <input type="number" name="filelinkThreshold" min="1" max="1000" value="${esc(s.filelinkThreshold || 10)}"> MB</label></div>
  </fieldset>`;
}

/** List of services in the settings dialog, with edit and remove. */
async function wireFilelinkSettings(dlg) {
  const render = async () => {
    const list = await loadFilelinks();
    const box = $('#fl-list', dlg);
    box.innerHTML = list.length ? list.map((f) => `<div class="fl-row" data-id="${esc(f.id)}">${icon('cloud')}<span>${esc(filelinkLabel(f))}</span>
      <span class="muted">${esc(f.email || f.user || '')}</span><span class="spacer"></span>
      <button class="icon-btn" data-act="edit" title="${esc(t('edit'))}">${icon('edit')}</button>
      <button class="icon-btn" data-act="delete" title="${esc(t('remove'))}">${icon('trash')}</button></div>`).join('')
      : `<p class="muted">${esc(t('noFilelinks'))}</p>`;
    box.querySelectorAll('.fl-row').forEach((row) => {
      const f = list.find((x) => x.id === row.dataset.id);
      $('[data-act="edit"]', row).onclick = () => openFilelinkDialog(f, render);
      $('[data-act="delete"]', row).onclick = async () => {
        if (!confirm(t('filelinkDeleteConfirm', { name: filelinkLabel(f) }))) return;
        await guard(() => api.deleteFilelink(f.id));
        render();
      };
    });
  };
  $('#fl-add', dlg).onclick = () => openFilelinkDialog(null, render);
  await render();
}

/**
 * Add or change a service (in the small dialog above the settings).
 * OneDrive and Google Drive sign in in the browser when saved.
 */
function openFilelinkDialog(service, onDone) {
  const dlg = $('#picker');
  const f = service || { type: 'nextcloud', name: '', url: '', user: '', folder: 'Mails', publicUrl: '' };
  dlg.innerHTML = `<div class="modal-head">${icon('cloud')} ${esc(t(service ? 'filelinkEdit' : 'filelinkAdd'))}</div>
    <div class="modal-body filelink-form">
      <label class="field">${esc(t('filelinkKind'))} <select name="type" ${service ? 'disabled' : ''}>${FILELINK_KINDS.map(([k, l]) =>
        `<option value="${k}" ${f.type === k ? 'selected' : ''}>${esc(t(l))}</option>`).join('')}</select></label>
      <label class="field">${esc(t('ruleName'))} <input name="name" value="${esc(f.name && f.name !== f.type ? f.name : '')}" placeholder="${esc(t('optional'))}"></label>
      <div class="fl-dav">
        <label class="field fl-url">${esc(t('filelinkUrl'))} <input name="url" value="${esc(f.url || '')}" placeholder="https://"></label>
        <label class="field">${esc(t('userName'))} <input name="user" value="${esc(f.user || '')}" autocomplete="off"></label>
        <label class="field">${esc(t('password'))} <input name="secret" type="password" autocomplete="new-password" placeholder="${esc(service?.hasSecret ? t('passwordUnchanged') : '')}"></label>
        <label class="field fl-folder">${esc(t('filelinkFolder'))} <input name="folder" value="${esc(f.folder || 'Mails')}"></label>
        <label class="field fl-public">${esc(t('filelinkPublicUrl'))} <input name="publicUrl" value="${esc(f.publicUrl || '')}" placeholder="https://"></label>
      </div>
      <p class="hint fl-hint"></p>
      ${service && (f.type === 'onedrive' || f.type === 'gdrive') ? `<label class="check"><input type="checkbox" name="signIn"> ${esc(t('filelinkSignInAgain'))}</label>` : ''}
    </div>
    <div class="modal-foot"><button id="fl-cancel">${esc(t('cancel'))}</button><span class="spacer"></span>
      <button id="fl-save" class="primary">${esc(t('save'))}</button></div>`;
  const field = (n) => $(`[name="${n}"]`, dlg);
  const show = () => {
    const type = field('type').value;
    const dav = type === 'nextcloud' || type === 'webdav';
    $('.fl-dav', dlg).classList.toggle('hidden', !dav);
    $('.fl-folder', dlg).classList.toggle('hidden', type === 'webdav' || type === 'onedrive');
    $('.fl-public', dlg).classList.toggle('hidden', type !== 'webdav');
    $('.fl-url', dlg).firstChild.textContent = `${t(type === 'webdav' ? 'filelinkUploadUrl' : 'filelinkUrl')} `;
    $('.fl-hint', dlg).textContent = t({ nextcloud: 'filelinkHintNextcloud', webdav: 'filelinkHintWebdav', onedrive: 'filelinkHintOneDrive', gdrive: 'filelinkHintGDrive' }[type]);
    if (!dav) $('.fl-folder', dlg).classList.toggle('hidden', type !== 'gdrive');
    if (type === 'gdrive') $('.fl-dav', dlg).classList.remove('hidden');
    if (type === 'gdrive') dlg.querySelectorAll('.fl-dav > label:not(.fl-folder)').forEach((l) => l.classList.add('hidden'));
    else dlg.querySelectorAll('.fl-dav > label:not(.fl-folder):not(.fl-public)').forEach((l) => l.classList.remove('hidden'));
  };
  field('type').onchange = show;
  show();
  $('#fl-cancel', dlg).onclick = () => dlg.close();
  $('#fl-save', dlg).onclick = async () => {
    const btn = $('#fl-save', dlg);
    btn.disabled = true;
    const record = {
      id: service?.id, type: field('type').value, name: field('name').value.trim(),
      url: field('url').value.trim(), user: field('user').value.trim(), folder: field('folder').value.trim(),
      publicUrl: field('publicUrl').value.trim(), email: service?.email || '', signIn: !!field('signIn')?.checked
    };
    const secret = field('secret').value;
    const id = await guard(() => api.saveFilelink(record, secret || undefined));
    btn.disabled = false;
    if (!id) return;
    dlg.close();
    toast(t('filelinkSaved'));
    onDone?.();
  };
  dlg.showModal();
}

/* ------------------------------------------------------------------ */
/* Composer                                                            */
/* ------------------------------------------------------------------ */

/** The composer that is waiting for upload progress (one at a time). */
let filelinkProgress = null;
let filelinkProgressWired = false;

/**
 * Ask which service to use (and whether at all) for large attachments.
 * @param {number} size bytes of the attachments
 * @param {boolean} asked true: the user chose "as link" (no size note)
 * @returns {Promise<string|null>} service id or null (keep as attachment)
 */
function chooseFilelink(size, asked) {
  const list = state.filelinks || [];
  if (asked && list.length === 1) return Promise.resolve(list[0].id);
  return new Promise((resolve) => {
    const dlg = $('#picker');
    dlg.innerHTML = `<div class="modal-head">${icon('cloud')} ${esc(t('filelinkTitle'))}</div>
      <div class="modal-body">
        ${asked ? '' : `<p>${esc(t('filelinkLarge', { size: fmtSize(size) }))}</p>`}
        <label class="field">${esc(t('filelinkService'))} <select name="service">${list.map((f) => `<option value="${esc(f.id)}">${esc(filelinkLabel(f))}</option>`).join('')}</select></label>
      </div>
      <div class="modal-foot"><button id="fc-keep">${esc(t(asked ? 'cancel' : 'filelinkKeep'))}</button><span class="spacer"></span>
        <button id="fc-link" class="primary">${icon('cloud')}<span>${esc(t('filelinkSend'))}</span></button></div>`;
    let result = null;
    $('#fc-keep', dlg).onclick = () => dlg.close();
    $('#fc-link', dlg).onclick = () => { result = $('[name="service"]', dlg).value; dlg.close(); };
    dlg.onclose = () => { dlg.onclose = null; resolve(result); };
    dlg.showModal();
  });
}

/**
 * Upload files and return their links. Progress is shown through
 * `status(text)` of the composer.
 * @param {string} serviceId
 * @param {Array<{path, name, size}>} files
 * @param {Function} status
 * @returns {Promise<Array<{url, name, size, path}>>} the uploaded ones
 */
async function uploadFilelinks(serviceId, files, status) {
  if (!filelinkProgressWired) {
    filelinkProgressWired = true;
    api.onFilelinkProgress((p) => filelinkProgress?.(p));
  }
  const done = [];
  for (const f of files) {
    filelinkProgress = (p) => {
      if (p.file !== f.path) return;
      status(t('filelinkUploading', { name: f.name, pct: p.total ? Math.round((p.done / p.total) * 100) : 100 }));
    };
    status(t('filelinkUploading', { name: f.name, pct: 0 }));
    const res = await guard(() => api.uploadFilelink(serviceId, f.path));
    if (!res) break;
    done.push({ ...res, path: f.path });
  }
  filelinkProgress = null;
  status(done.length ? t('filelinkUploaded', { n: done.length }) : '');
  return done;
}

/** HTML of the block with the download links in a message. */
function filelinkBlockHtml(links) {
  return `<p>${esc(t('filelinkIntro'))}</p><ul>${links.map((l) =>
    `<li><a href="${esc(l.url)}">${esc(l.name)}</a> (${esc(fmtSize(l.size))})</li>`).join('')}</ul>`;
}

/** The same as plain text. */
function filelinkBlockText(links) {
  return `${t('filelinkIntro')}\n${links.map((l) => `- ${l.name} (${fmtSize(l.size)}): ${l.url}`).join('\n')}\n`;
}
