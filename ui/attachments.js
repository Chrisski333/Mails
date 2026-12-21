'use strict';
/**
 * Attachments of a message in the main window and in message windows
 * (point 15 of the feature list): the row of attachment chips with "Save
 * all", and previews of pictures, PDF documents, text files, audio and
 * video.
 *
 * Loaded before app.js / message.js; uses their globals ($, t, esc, icon,
 * guard, toast, fmtSize, api) only when called.
 *
 * Security: the content arrives from the core. Pictures come as
 * data: URL, audio and video as bytes that become a blob: URL of this page
 * (the page's policy allows media from blob: only), text is shown as
 * textContent. Nothing of the attachment can run as code.
 */

/** Text files shown in the preview (by type or by file name). */
const TEXT_TYPES = /^(text\/(plain|csv|markdown|x-markdown|xml|x-log|tab-separated-values|calendar|vcard|x-vcard)|application\/(json|xml|x-yaml|yaml))$/i;
const TEXT_NAMES = /\.(txt|log|csv|tsv|md|json|xml|ya?ml|ini|conf|cfg|vcf|ics)$/i;

/**
 * What kind of preview an attachment can have: 'image', 'pdf', 'text',
 * 'audio', 'video' or '' (none - it can only be saved).
 */
function previewKind(a) {
  const type = String(a.contentType || '').toLowerCase();
  const name = String(a.filename || '');
  if (/^image\/(png|jpe?g|gif|webp|bmp|avif)$/.test(type)) return 'image';
  if (type === 'application/pdf' || /\.pdf$/i.test(name)) return 'pdf';
  if (TEXT_TYPES.test(type) || (type === 'application/octet-stream' && TEXT_NAMES.test(name)) || (!type && TEXT_NAMES.test(name))) return 'text';
  if (/^audio\/(mpeg|mp3|mp4|x-m4a|aac|ogg|opus|wav|x-wav|wave|webm|flac|x-flac)$/.test(type) || /\.(mp3|m4a|aac|ogg|opus|wav|flac)$/i.test(name)) return 'audio';
  if (/^video\/(mp4|webm|ogg|quicktime)$/.test(type) || /\.(mp4|m4v|webm|ogv|mov)$/i.test(name)) return 'video';
  return '';
}

/** Icon of an attachment chip by its kind of preview. */
const ATTACHMENT_ICONS = { image: 'eye', pdf: 'eye', text: 'eye', audio: 'play', video: 'play' };

/* ------------------------------------------------------------------ */
/* Dangerous attachments (point 21, see main/attachrisk.js)            */
/* ------------------------------------------------------------------ */

/** Text keys of the risk reasons found by main/attachrisk.js. */
const RISK_TEXTS = {
  executable: 'riskExecutable', doubleExt: 'riskDoubleExt', bidi: 'riskBidi', disguised: 'riskDisguised',
  archiveExec: 'riskArchiveExec', macro: 'riskMacro', container: 'riskContainer', page: 'riskPage', encryptedArchive: 'riskEncryptedArchive'
};

/** Explanation of an attachment's risk, or ''. */
function riskText(a) {
  if (!a || !a.risk || !RISK_TEXTS[a.risk.reason]) return '';
  return t(RISK_TEXTS[a.risk.reason], { name: a.filename, inner: a.risk.detail || '' });
}

/**
 * Ask before risky attachments are saved. Resolves true when nothing is
 * risky or the user chose "Save anyway". The question is a native dialog of
 * the core, so it also works on top of the attachment overview.
 * @param {Array<object>} list attachments ({ filename, risk })
 */
async function confirmRisky(list) {
  const risky = (list || []).filter((a) => a && a.risk);
  if (!risky.length) return true;
  const shown = risky.slice(0, 5).map(riskText);
  if (risky.length > 5) shown.push(t('riskMore', { n: risky.length - 5 }));
  return !!(await api.confirmRisk(risky.some((a) => a.risk.level === 'danger') ? 'danger' : 'warn', shown.join('\n\n')));
}

/**
 * Fill the attachment row below a message.
 * @param {HTMLElement} box
 * @param {object} ref { accountId, folder, uid } of the message
 * @param {Array} attachments [{ index, filename, contentType, size }]
 */
function renderAttachmentBox(box, ref, attachments) {
  box.innerHTML = '';
  // Risky attachments: one note above the chips names the worst one.
  const risky = attachments.filter((a) => a.risk);
  if (risky.length) {
    const worst = risky.find((a) => a.risk.level === 'danger') || risky[0];
    const note = document.createElement('div');
    note.className = `att-risk-note ${worst.risk.level}`;
    note.setAttribute('role', 'alert');
    note.innerHTML = `${icon('warning')}<span></span>`;
    note.querySelector('span').textContent = riskText(worst) + (risky.length > 1 ? ` ${t('riskMore', { n: risky.length - 1 })}` : '');
    box.append(note);
  }
  for (const a of attachments) {
    const kind = previewKind(a);
    const chip = document.createElement('span');
    chip.className = 'att' + (a.risk ? ` risky ${a.risk.level}` : '');
    const tip = a.risk ? riskText(a) : (kind ? t('preview') : t('saveAttachment'));
    chip.innerHTML = `<button class="att-main" title="${esc(tip)}">${icon(a.risk ? 'warning' : (ATTACHMENT_ICONS[kind] || 'attach'))}<span>${esc(a.filename)} (${esc(fmtSize(a.size))})</span></button>
      <button class="att-save icon-btn" title="${esc(t('saveAttachment'))}">${icon('download')}</button>`;
    const save = () => saveOneAttachment(ref, a);
    $('.att-save', chip).onclick = save;
    $('.att-main', chip).onclick = () => (kind ? showAttachmentPreview(ref, a) : save());
    box.append(chip);
  }
  // Several attachments: all of them into one folder at once.
  if (attachments.length > 1) {
    const all = document.createElement('button');
    all.className = 'att-all';
    all.innerHTML = `${icon('download')}<span>${esc(t('saveAllAttachments'))}</span>`;
    all.onclick = () => saveAllAttachments(ref, attachments);
    box.append(all);
  }
}

/** Save one attachment (asks for the file name). */
function saveOneAttachment(ref, a) {
  return guard(async () => {
    if (!(await confirmRisky([a]))) return;
    if (await api.saveAttachment(ref.accountId, ref.folder, ref.uid, a.index)) toast(t('attachmentSaved'));
  });
}

/** Save every attachment of a message into a folder the user chooses. */
function saveAllAttachments(ref, attachments = []) {
  return guard(async () => {
    if (!(await confirmRisky(attachments))) return;
    const res = await api.saveAllAttachments(ref.accountId, ref.folder, ref.uid);
    if (res) toast(t('attachmentsSaved', { n: res.count, folder: res.folder }));
  });
}

/**
 * Preview of an attachment: pictures, text, audio and video in a dialog,
 * PDF documents in a viewer window of their own (opened by main).
 */
async function showAttachmentPreview(ref, a) {
  const res = await guard(() => api.previewAttachment(ref.accountId, ref.folder, ref.uid, a.index));
  if (!res || res.kind === 'pdf') return;
  if (res.kind === 'none') { saveOneAttachment(ref, a); return; }
  const dlg = $('#picker');
  dlg.innerHTML = `<div class="modal-head">${esc(res.filename)}</div>
    <div class="modal-body preview preview-${esc(res.kind)}"></div>
    <div class="modal-foot">${res.truncated ? `<span class="hint">${esc(t('previewTruncated'))}</span>` : ''}
      <button id="pv-save">${icon('download')}<span>${esc(t('saveAttachment'))}</span></button>
      <span class="spacer"></span><button id="pv-close" class="primary">${esc(t('close'))}</button></div>`;
  const body = $('.modal-body', dlg);
  let blobUrl = null;
  if (res.kind === 'image') {
    const img = document.createElement('img');
    img.alt = '';
    img.src = res.url; // data: URL created by the core
    body.append(img);
  } else if (res.kind === 'text') {
    const pre = document.createElement('pre');
    pre.textContent = res.text;
    body.append(pre);
  } else if (res.kind === 'audio' || res.kind === 'video') {
    blobUrl = URL.createObjectURL(new Blob([res.data], { type: res.contentType }));
    const media = document.createElement(res.kind);
    media.controls = true;
    media.src = blobUrl;
    // Media the program cannot play: a note instead of an empty player.
    media.onerror = () => { body.innerHTML = `<p class="hint">${esc(t('previewUnsupported'))}</p>`; };
    body.append(media);
  }
  $('#pv-close', dlg).onclick = () => dlg.close();
  $('#pv-save', dlg).onclick = () => saveOneAttachment(ref, a);
  dlg.onclose = () => {
    dlg.onclose = null;
    // Stop playing and free the memory of the media.
    body.querySelectorAll('audio, video').forEach((m) => m.pause());
    if (blobUrl) URL.revokeObjectURL(blobUrl);
    dlg.innerHTML = '';
  };
  dlg.showModal();
}
