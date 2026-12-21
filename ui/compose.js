'use strict';
/**
 * Composer: rich-text editor, automatic drafts, attachments by drag and
 * drop, "send later" - plus the small picker dialogs used by app.js.
 *
 * Loaded before app.js; shares its globals (state, api, t, esc, $, guard,
 * toast, ...). Nothing here runs before app.js has started, so the order of
 * the scripts does not matter for these references.
 *
 * Security: the editor is a contenteditable element inside the app window.
 * Quoted HTML of other people's messages is sanitised with DOMPurify before
 * it is inserted, and the app's CSP blocks scripts and remote images there.
 * The HTML that is sent is sanitised once more.
 */

/* ------------------------------------------------------------------ */
/* Small dialogs: text input and date/time choice                      */
/* ------------------------------------------------------------------ */

/**
 * Ask for a line of text in a small dialog (window.prompt does not exist
 * in the web view). Resolves to the text or null when cancelled.
 */
function askText(title, value = '', okLabel = t('ok')) {
  return new Promise((resolve) => {
    const dlg = $('#picker');
    dlg.innerHTML = `<form method="dialog">
      <div class="modal-head">${esc(title)}</div>
      <div class="modal-body"><input name="value" value="${esc(value)}" autocomplete="off"></div>
      <div class="modal-foot"><button value="cancel" type="button" id="p-cancel">${esc(t('cancel'))}</button>
        <button value="ok" class="primary">${esc(okLabel)}</button></div></form>`;
    const input = $('[name="value"]', dlg);
    let result = null;
    $('form', dlg).onsubmit = () => { result = input.value.trim() || null; };
    $('#p-cancel', dlg).onclick = () => dlg.close();
    dlg.onclose = () => resolve(result);
    dlg.showModal();
    input.select();
  });
}

/* ------------------------------------------------------------------ */
/* Undo send                                                           */
/* ------------------------------------------------------------------ */

/**
 * Messages held back for "Undo send": job id → { bar, timer }. Each one has
 * a bar at the bottom of the window with a countdown and an "Undo" button.
 * The bar goes away when the time is up or the core reports the
 * message as sent (undoSendDone, from the scheduler event in app.js).
 */
const heldMessages = new Map();

function showUndoSend(jobId, seconds, subject) {
  let stack = document.getElementById('undo-send-stack');
  if (!stack) {
    stack = document.createElement('div');
    stack.id = 'undo-send-stack';
    document.body.appendChild(stack);
  }
  const bar = document.createElement('div');
  bar.className = 'undo-send';
  bar.setAttribute('role', 'status');
  bar.innerHTML = `${icon('sent')}<span class="undo-send-text"></span>
    <button type="button" class="undo-send-btn">${esc(t('undoSend'))}</button>`;
  stack.appendChild(bar);
  const end = Date.now() + seconds * 1000;
  const text = bar.querySelector('.undo-send-text');
  const tick = () => {
    const left = Math.max(0, Math.ceil((end - Date.now()) / 1000));
    text.textContent = t('sendingIn', { subject: subject || t('noSubject'), n: left });
    // Kept a moment longer than the wait: the scheduler event closes it.
    if (Date.now() > end + 4000) undoSendDone(jobId);
  };
  tick();
  const timer = setInterval(tick, 250);
  heldMessages.set(jobId, { bar, timer });
  bar.querySelector('.undo-send-btn').onclick = () => undoSend(jobId);
}

/** Remove the bar of a held message (sent, failed or taken back). */
function undoSendDone(jobId) {
  const held = heldMessages.get(jobId);
  if (!held) return;
  clearInterval(held.timer);
  held.bar.remove();
  heldMessages.delete(jobId);
}

/** "Undo": take the message back and open it in the composer again. */
async function undoSend(jobId) {
  // Only one composer at a time, and #modal is shared with other dialogs.
  if ($('#modal').open) { toast(t('undoSendBusy'), true); return; }
  const back = await guard(() => api.takeBackSend(jobId));
  if (back === undefined) return; // error reported by guard
  undoSendDone(jobId);
  if (!back) { toast(t('undoSendTooLate'), true); return; }
  const m = back.mail;
  const draft = {
    ...m,
    accountId: back.accountId,
    // The automatic draft (if there was one) is still in the drafts folder:
    // editing continues there.
    draftRef: m.draft ? { folder: m.draft.folder, uid: m.draft.uid } : undefined,
    // Without an HTML part it was written as plain text.
    plain: !m.html
  };
  delete draft.draft;
  openCompose(draft);
  toast(t('sendUndone'));
}

/* ------------------------------------------------------------------ */
/* Forgotten attachment                                                */
/* ------------------------------------------------------------------ */

/**
 * Words that announce an attachment, in all languages of the program
 * (beginning of a word, case-insensitive): "attached", "Anhang", "anbei",
 * "pièce jointe", "allegato", "bijlage", "vedlagt", "anexo", "bifogad", ...
 */
const ATTACHMENT_WORDS = new RegExp('(?<!\\p{L})(' + [
  'attach', 'enclos',                                  // en
  'anhang', 'anhänge', 'angehängt', 'anbei', 'beigefügt', 'beiliegend', // de
  'vedhæft', 'bilag',                                  // da
  'pièce jointe', 'pièces jointes', 'ci-joint', 'en pj', // fr
  'ceangaltán', 'ceangailte',                           // ga
  'allegat', 'in allegato',                            // it
  'bijlage', 'bijgevoegd',                             // nl
  'vedlegg', 'vedlagt',                                // nb
  'anexo', 'anexa', 'em anexo',                        // pt
  'bifoga',                                            // sv (bifogad, bifogat, bifogar)
  'adjunt',                                            // es (adjunto, adjunta)
  'atodiad', 'ynghlwm',                                // cy
  'załącz', 'zalacz', 'w załączeniu',                   // pl (załącznik, załączam)
  'přílo', 'přikládám', 'přiložen', 'v příloze',        // cs (příloha, přílohu)
  'prílo', 'prikladám', 'priložen', 'v prílohe'         // sk (príloha, prílohu)
].join('|') + ')', 'iu');

/**
 * Does the text the user wrote mention an attachment? Quoted text of a
 * reply (blockquote) and the forwarded message are ignored: they may talk
 * about attachments of the original message.
 */
function mentionsAttachment(editor, subject) {
  const own = editor.cloneNode(true);
  own.querySelectorAll('blockquote, [data-mails-quote], [data-mails-signature]').forEach((n) => n.remove());
  return ATTACHMENT_WORDS.test(`${subject || ''}\n${own.textContent}`);
}

/**
 * Ask what to do when an attachment is mentioned but none is attached.
 * @returns {Promise<'attach'|'send'|null>} null = back to the message
 */
function askForgottenAttachment() {
  return new Promise((resolve) => {
    const dlg = $('#picker');
    dlg.innerHTML = `<div class="modal-head">${icon('attach')} ${esc(t('attachmentForgottenTitle'))}</div>
      <div class="modal-body"><p>${esc(t('attachmentForgotten'))}</p></div>
      <div class="modal-foot"><button id="fa-cancel">${esc(t('cancel'))}</button><span class="spacer"></span>
        <button id="fa-send">${esc(t('sendAnyway'))}</button>
        <button id="fa-attach" class="primary">${icon('attach')}<span>${esc(t('attach'))}</span></button></div>`;
    let result = null;
    const pick = (r) => () => { result = r; dlg.close(); };
    $('#fa-cancel', dlg).onclick = pick(null);
    $('#fa-send', dlg).onclick = pick('send');
    $('#fa-attach', dlg).onclick = pick('attach');
    dlg.onclose = () => { dlg.onclose = null; resolve(result); };
    dlg.showModal();
    $('#fa-attach', dlg).focus();
  });
}

/**
 * Warnings before sending (shared/sendchecks.js): many open recipients,
 * colleagues and outsiders together, "Reply all" to many. Each warning
 * offers its remedy where there is one ("Move all to Bcc", "Reply only to
 * the sender"); `fix(kind)` applies it to the composer's fields.
 * Resolves to true (send) or false (back to the message).
 */
function askSendWarnings(warnings, fix) {
  return new Promise((resolve) => {
    const dlg = $('#picker');
    const block = (w) => {
      if (w.kind === 'openRecipients') {
        return `<div class="send-warning" data-kind="openRecipients">${icon('people')}<div><p>${esc(t('warnOpenRecipients', { n: w.count }))}</p>
          <button data-fix="openRecipients">${esc(t('warnMoveToBcc'))}</button></div></div>`;
      }
      if (w.kind === 'replyAll') {
        return `<div class="send-warning" data-kind="replyAll">${icon('replyAll')}<div><p>${esc(t('warnReplyAll', { n: w.count }))}</p>
          <button data-fix="replyAll">${esc(t('warnReplySender'))}</button></div></div>`;
      }
      const shown = w.addresses.slice(0, 6).join(', ') + (w.addresses.length > 6 ? ` (+${w.addresses.length - 6})` : '');
      return `<div class="send-warning" data-kind="external">${icon('warning')}<div><p>${esc(t('warnExternal', { domains: w.domains.join(', ') }))}</p>
        <p class="muted">${esc(shown)}</p></div></div>`;
    };
    dlg.innerHTML = `<div class="modal-head">${icon('warning')} ${esc(t('warnTitle'))}</div>
      <div class="modal-body stack">${warnings.map(block).join('')}
        <p class="hint">${esc(t('warnSettingsHint'))}</p></div>
      <div class="modal-foot"><button id="sw-cancel">${esc(t('warnBack'))}</button><span class="spacer"></span>
        <button id="sw-send" class="primary">${icon('sent')}<span>${esc(t('sendAnyway'))}</span></button></div>`;
    let result = false;
    dlg.querySelectorAll('[data-fix]').forEach((b) => {
      b.onclick = () => {
        fix(b.dataset.fix);
        // Done: the remedy is replaced by a short confirmation.
        b.replaceWith(Object.assign(document.createElement('p'), { className: 'send-warning-done', textContent: t('warnFixed') }));
        $('#sw-send span', dlg).textContent = t('send');
      };
    });
    $('#sw-cancel', dlg).onclick = () => dlg.close();
    $('#sw-send', dlg).onclick = () => { result = true; dlg.close(); };
    dlg.onclose = () => { dlg.onclose = null; resolve(result); };
    dlg.showModal();
    $('#sw-cancel', dlg).focus();
  });
}

/** Value for <input type="datetime-local"> in local time. */
const toLocalInput = (d) => new Date(d.getTime() - d.getTimezoneOffset() * 60000).toISOString().slice(0, 16);

/**
 * Let the user choose a point in time: later today, tomorrow morning, next
 * Monday or any date. Resolves to a timestamp (ms) or null.
 */
function chooseTime(title) {
  const now = new Date();
  const at = (days, hour) => { const d = new Date(now); d.setDate(d.getDate() + days); d.setHours(hour, 0, 0, 0); return d; };
  const inHours = new Date(now.getTime() + 3 * 3600 * 1000);
  const tomorrow = at(1, 8);
  const monday = at(((8 - now.getDay()) % 7) || 7, 8);
  const presets = [[t('laterToday'), inHours], [t('tomorrowMorning'), tomorrow], [t('nextWeek'), monday]];
  return new Promise((resolve) => {
    const dlg = $('#picker');
    dlg.innerHTML = `
      <div class="modal-head">${esc(title)}</div>
      <div class="modal-body">
        ${presets.map(([label, d], i) => `<button class="preset" data-i="${i}">${icon('clock')}<span>${esc(label)}</span>
          <span class="muted">${esc(d.toLocaleString(document.documentElement.lang, { weekday: 'short', hour: '2-digit', minute: '2-digit', day: 'numeric', month: 'short' }))}</span></button>`).join('')}
        <label class="field">${esc(t('chooseDate'))} <input type="datetime-local" name="custom" value="${toLocalInput(tomorrow)}" min="${toLocalInput(now)}"></label>
      </div>
      <div class="modal-foot"><button id="p-cancel">${esc(t('cancel'))}</button><button id="p-ok" class="primary">${esc(t('ok'))}</button></div>`;
    let result = null;
    dlg.querySelectorAll('.preset').forEach((b) => { b.onclick = () => { result = presets[+b.dataset.i][1].getTime(); dlg.close(); }; });
    $('#p-ok', dlg).onclick = () => {
      const v = new Date($('[name="custom"]', dlg).value).getTime();
      if (!(v > Date.now())) { toast(t('pickFuture'), true); return; }
      result = v;
      dlg.close();
    };
    $('#p-cancel', dlg).onclick = () => dlg.close();
    dlg.onclose = () => resolve(result);
    dlg.showModal();
  });
}

/* ------------------------------------------------------------------ */
/* Text helpers                                                        */
/* ------------------------------------------------------------------ */

/** Plain text as HTML paragraphs (for drafts and messages without HTML). */
const textToHtml = (text) => esc(text || '').replace(/\r?\n/g, '<br>');

/** Sanitised HTML of a received message, safe to quote in the editor. */
function safeQuoteHtml(m) {
  if (!m.html) return textToHtml(m.text);
  const doc = new DOMParser().parseFromString(DOMPurify.sanitize(m.html, {
    FORBID_TAGS: ['style', 'form', 'input', 'button', 'img', 'video', 'audio'], FORBID_ATTR: ['style', 'class', 'id']
  }), 'text/html');
  return doc.body.innerHTML;
}

/**
 * Plain-text alternative of the editor content: quoted parts get "> "
 * prefixes, links keep their address, list items a bullet.
 */
function htmlToText(rootEl) {
  const lines = [];
  let line = '';
  const flush = () => { lines.push(line); line = ''; };
  const walk = (node, depth) => {
    for (const n of node.childNodes) {
      if (n.nodeType === Node.TEXT_NODE) { line += n.textContent.replace(/\s+/g, ' '); continue; }
      if (n.nodeType !== Node.ELEMENT_NODE) continue;
      const tag = n.tagName;
      if (tag === 'BR') { flush(); continue; }
      const block = /^(P|DIV|BLOCKQUOTE|LI|UL|OL|H\d|PRE|TABLE|TR)$/.test(tag);
      if (block && line) flush();
      if (tag === 'LI') line += '• ';
      // Table cells side by side, separated by a bar.
      if ((tag === 'TD' || tag === 'TH') && n.previousElementSibling) line += ' | ';
      if (tag === 'IMG') { if (n.alt) line += `[${n.alt}]`; continue; }
      if (tag === 'BLOCKQUOTE') {
        const start = lines.length;
        walk(n, depth + 1);
        if (line) flush();
        for (let i = start; i < lines.length; i++) lines[i] = '> ' + lines[i];
        continue;
      }
      walk(n, depth);
      if (tag === 'A' && n.href && !n.textContent.includes(n.getAttribute('href'))) line += ` <${n.getAttribute('href')}>`;
      if (block && line) flush();
    }
  };
  walk(rootEl, 0);
  if (line) flush();
  return lines.join('\n').replace(/\n{3,}/g, '\n\n').trim() + '\n';
}

/* ------------------------------------------------------------------ */
/* Reply / forward drafts                                              */
/* ------------------------------------------------------------------ */

/**
 * Sender identities of an account: its own address first, then the aliases
 * from the account dialog. Each: { id, name, email, signature }.
 */
function identitiesOf(acc) {
  if (!acc) return [];
  return [
    { id: '', name: acc.name || '', email: acc.email, signature: acc.signature || '' },
    ...(acc.identities || []).map((i) => ({ id: i.id, name: i.name || acc.name || '', email: i.email, signature: i.signature || '' }))
  ];
}

/** The signature as HTML block (marked, so it can be swapped when the sender changes). */
function signatureHtml(text) {
  return text ? `<div data-mails-signature="1">-- <br>${textToHtml(text)}</div>` : '<div data-mails-signature="1"></div>';
}

/**
 * Sanitised HTML of a passage the user marked in a message (see
 * bodySelection in app.js): quoted instead of the whole message.
 */
function safeSelectionHtml(sel) {
  if (!sel.html) return textToHtml(sel.text);
  const doc = new DOMParser().parseFromString(DOMPurify.sanitize(sel.html, {
    FORBID_TAGS: ['style', 'form', 'input', 'button', 'img', 'video', 'audio'], FORBID_ATTR: ['style', 'class', 'id']
  }), 'text/html');
  return doc.body.textContent.trim() ? doc.body.innerHTML : textToHtml(sel.text);
}

/**
 * Draft of a reply.
 * @param {object} m the message
 * @param {boolean} all reply to all
 * @param {{html:string, text:string}|null} [selection] text marked in the
 *        message: only that is quoted
 */
function replyDraft(m, all, selection = null) {
  const accountId = m.summary.accountId;
  const acc = accountById(accountId);
  const own = new Set(identitiesOf(acc).map((i) => i.email.toLowerCase()));
  // Reply from the address (alias) the message was sent to.
  const addressed = [...m.to, ...m.cc].map((a) => String(a.address || '').toLowerCase());
  const identity = identitiesOf(acc).find((i) => i.id && addressed.includes(i.email.toLowerCase()))?.id || '';
  const to = (m.replyTo.length ? m.replyTo : m.from).map(fmtAddr);
  const cc = all ? [...m.to, ...m.cc].filter((a) => !own.has(String(a.address || '').toLowerCase())).map(fmtAddr) : [];
  return {
    accountId,
    identity,
    to: to.join(', '),
    cc: cc.join(', '),
    subject: /^(re|aw|sv|vs|r|antw|ynt):/i.test(m.subject) ? m.subject : `Re: ${m.subject}`,
    html: `<p><br></p><p>${esc(t('wrote', { date: fmtLong(m.date), from: fmtAddrs(m.from) }))}</p>` +
      `<blockquote type="cite">${selection?.text?.trim() ? safeSelectionHtml(selection) : safeQuoteHtml(m)}</blockquote>`,
    inReplyTo: m.messageId,
    references: [...m.references, m.messageId].filter(Boolean),
    replyTo: { folder: m.summary.folder, uid: m.uid },
    // "Reply all": the composer warns when it goes to many (sendchecks.js)
    // and can reduce it to the sender.
    replyAll: all ? { sender: to.join(', ') } : undefined,
    // The answer to an encrypted message is encrypted too.
    security: m.security?.encrypted && !m.security.error ? { encrypt: true } : undefined
  };
}

function forwardDraft(m) {
  const head = [[t('subject'), m.subject], [t('date'), fmtLong(m.date)], [t('from'), fmtAddrs(m.from)], [t('to'), fmtAddrs(m.to)]]
    .map(([k, v]) => `${esc(k)}: ${esc(v)}`).join('<br>');
  return {
    accountId: m.summary.accountId,
    subject: /^(fwd?|wg|tr|vs|i):/i.test(m.subject) ? m.subject : `Fwd: ${m.subject}`,
    // data-mails-quote marks the forwarded part (see mentionsAttachment).
    html: `<p><br></p><div data-mails-quote="1"><p>-------- ${esc(t('fwdHeader'))} --------<br>${head}</p>${safeQuoteHtml(m)}</div>`,
    // Forwarding an encrypted message: encrypted again where possible.
    security: m.security?.encrypted && !m.security.error ? { encrypt: true } : undefined
  };
}

/** Open a saved draft for editing (from the Drafts folder). */
async function editDraft(m) {
  const { accountId, folder } = m.summary;
  const attachments = m.attachments.length ? await guard(() => api.draftAttachments(accountId, folder, m.uid)) || [] : [];
  openCompose({
    accountId,
    to: fmtAddrs(m.to), cc: fmtAddrs(m.cc), bcc: fmtAddrs(m.bcc),
    subject: m.subject,
    html: m.html ? DOMPurify.sanitize(m.html, { FORBID_TAGS: ['style', 'form', 'input', 'button'] }) : textToHtml(m.text),
    // A draft saved without HTML was written as plain text.
    plain: !m.html,
    inReplyTo: m.inReplyTo || undefined,
    references: m.references,
    attachments,
    draftRef: { folder, uid: m.uid },
    security: m.draftSecurity || undefined
  });
}

/* ------------------------------------------------------------------ */
/* The composer                                                        */
/* ------------------------------------------------------------------ */

/** Formatting buttons: [icon, execCommand, argument, title key] */
const FORMAT_TOOLS = [
  ['bold', 'bold', null, 'fmtBold'], ['italic', 'italic', null, 'fmtItalic'],
  ['underline', 'underline', null, 'fmtUnderline'], ['strike', 'strikeThrough', null, 'fmtStrike'], '|',
  ['listUl', 'insertUnorderedList', null, 'fmtBullets'], ['listOl', 'insertOrderedList', null, 'fmtNumbers'],
  ['quote', 'formatBlock', 'blockquote', 'fmtQuote'], '|',
  ['link', 'createLink', null, 'fmtLink'], ['clearFormat', 'removeFormat', null, 'fmtClear'], '|',
  // Not execCommand: handled by the composer itself (see openCompose).
  ['image', 'msImage', null, 'insertImage'], ['table', 'msTable', null, 'insertTable']
];

/** Tools shown while the cursor is in a table: [icon, action, title key] */
const TABLE_TOOLS = [
  ['rowAdd', 'rowAdd', 'tableRowAdd'], ['colAdd', 'colAdd', 'tableColAdd'],
  ['rowRemove', 'rowRemove', 'tableRowRemove'], ['colRemove', 'colRemove', 'tableColRemove'],
  ['trash', 'tableRemove', 'tableRemove']
];

/** Sizes offered for a selected picture, in percent of its own size. */
const IMAGE_SIZES = [25, 50, 75, 100];

/** Largest picture placed into the text (the same limit as in main.js). */
const MAX_INLINE_IMAGE = 10 * 1024 * 1024;

/** Width a newly inserted picture gets at most (it fits a mail window). */
const DEFAULT_IMAGE_WIDTH = 600;

/**
 * Ask for the size of a new table. Resolves to { rows, cols } or null.
 */
function askTableSize() {
  return new Promise((resolve) => {
    const dlg = $('#picker');
    dlg.innerHTML = `<form method="dialog">
      <div class="modal-head">${icon('table')} ${esc(t('insertTable'))}</div>
      <div class="modal-body table-size">
        <label class="field">${esc(t('tableColumns'))} <input type="number" name="cols" min="1" max="20" value="3"></label>
        <label class="field">${esc(t('tableRows'))} <input type="number" name="rows" min="1" max="100" value="3"></label>
      </div>
      <div class="modal-foot"><button type="button" id="p-cancel">${esc(t('cancel'))}</button>
        <button value="ok" class="primary">${esc(t('insert'))}</button></div></form>`;
    let result = null;
    const num = (n, max) => Math.min(max, Math.max(1, Math.round(Number($(`[name="${n}"]`, dlg).value) || 1)));
    $('form', dlg).onsubmit = () => { result = { rows: num('rows', 100), cols: num('cols', 20) }; };
    $('#p-cancel', dlg).onclick = () => dlg.close();
    dlg.onclose = () => { dlg.onclose = null; resolve(result); };
    dlg.showModal();
    $('[name="cols"]', dlg).select();
  });
}

/** HTML of an empty table. Borders are attributes, so every mail program draws them. */
function tableHtml(rows, cols) {
  const row = `<tr>${'<td><br></td>'.repeat(cols)}</tr>`;
  return `<table border="1" cellspacing="0" cellpadding="6" style="border-collapse:collapse;min-width:50%">` +
    `<tbody>${row.repeat(rows)}</tbody></table><p><br></p>`;
}

/** A File (pasted or dropped picture) as data: URL. */
function readAsDataUrl(file) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result);
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(file);
  });
}

/** Natural width of a picture given as URL (0 when it cannot be read). */
function imageWidth(url) {
  return new Promise((resolve) => {
    const img = new Image();
    img.onload = () => resolve(img.naturalWidth || 0);
    img.onerror = () => resolve(0);
    img.src = url;
  });
}

/**
 * Does the editor content use anything plain text cannot keep (pictures,
 * tables, links, lists or text formatting)? Asked before switching to plain
 * text. The signature and quotes do not count: they become plain text well.
 */
function hasRichContent(editor) {
  const c = editor.cloneNode(true);
  c.querySelectorAll('[data-mails-signature], blockquote, [data-mails-quote]').forEach((n) => n.remove());
  return !!c.querySelector('img, table, a, ul, ol, b, strong, i, em, u, s, strike, font, h1, h2, h3, h4, [style]');
}

/**
 * Show the languages of the spelling check in a list: the system language
 * first, then every language the system spell checker can check, named in the program's
 * language (e.g. "Deutsch (Deutschland)").
 */
async function fillSpellLanguages(select) {
  const info = await api.spellLanguages().catch(() => null);
  if (!info?.supported || !info.available.length) return false;
  let names = null;
  try { names = new Intl.DisplayNames([document.documentElement.lang || 'en'], { type: 'language' }); } catch { /* names stay the codes */ }
  const label = (code) => { try { return names?.of(code) || code; } catch { return code; } };
  const chosen = state.settings.spellLanguages || [];
  select.innerHTML = `<option value="">${esc(t('spellSystem'))}</option>` + info.available
    .map((code) => ({ code, name: label(code) }))
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((x) => `<option value="${esc(x.code)}" ${chosen[0] === x.code ? 'selected' : ''}>${esc(x.name)}</option>`).join('');
  return true;
}

/**
 * Open the compose window.
 * @param {object} draft prefilled fields: accountId, to, cc, bcc, subject,
 *        html or text, inReplyTo, references, attachments, draftRef (a saved
 *        draft that is being edited), replyTo (marked as answered after sending)
 */
function openCompose(draft = {}) {
  if (!state.accounts.length) { toast(t('addAccountFirst'), true); return; }
  const dlg = $('#modal');
  if (dlg.open && dlg.dataset.kind === 'compose') { toast(t('composerOpen'), true); return; }
  const accountId = draft.accountId || state.current?.accountId || state.current?.accountIds?.[0] || state.accounts[0].id;
  const attachments = [...(draft.attachments || [])];
  dlg.dataset.kind = 'compose';
  dlg.classList.add('compose');
  dlg.innerHTML = `
    <div class="modal-head">${esc(draft.draftRef ? t('editDraft') : t('newMessage'))}</div>
    <div class="modal-body">
      <label class="field">${esc(t('from'))} <select name="from">${state.accounts.map((a) => identitiesOf(a).map((i) => {
        // value "accountId|identityId": the account sends, the identity is the sender address.
        const value = `${a.id}|${i.id}`;
        const selected = a.id === accountId && i.id === (draft.identity || '');
        return `<option value="${esc(value)}" ${selected ? 'selected' : ''}>${esc(accountLabel(a))} – ${esc(fmtAddr({ name: i.name, address: i.email }))}</option>`;
      }).join('')).join('')}</select><button type="button" id="c-masked" class="icon-btn hidden" title="${esc(t('maskedSender'))}">${icon('mask')}</button></label>
      <label class="field">${esc(t('to'))} <input name="to" value="${esc(draft.to)}" placeholder="name@example.com, …"></label>
      <label class="field">${esc(t('cc'))} <input name="cc" value="${esc(draft.cc)}"></label>
      <label class="field">${esc(t('bcc'))} <input name="bcc" value="${esc(draft.bcc)}"></label>
      <label class="field">${esc(t('subject'))} <input name="subject" value="${esc(draft.subject)}"></label>
      <div class="compose-opts">
        <label>${icon('priorityHigh')}<select name="priority" title="${esc(t('priority'))}">
          <option value="">${esc(t('priorityNormal'))}</option>
          <option value="high" ${draft.priority === 'high' ? 'selected' : ''}>${esc(t('priorityHigh'))}</option>
          <option value="low" ${draft.priority === 'low' ? 'selected' : ''}>${esc(t('priorityLow'))}</option></select></label>
        <label class="check"><input type="checkbox" name="receipt" ${draft.receipt ? 'checked' : ''}> ${icon('receipt')}<span>${esc(t('requestReceipt'))}</span></label>
        <label class="check" title="${esc(t('plainTextHint'))}"><input type="checkbox" name="plain" data-local="1"> ${icon('plainText')}<span>${esc(t('plainText'))}</span></label>
        <label class="check crypto-opt" data-crypto="encrypt"><input type="checkbox" name="encrypt"> ${icon('lock')}<span>${esc(t('encrypt'))}</span></label>
        <label class="check crypto-opt" data-crypto="sign"><input type="checkbox" name="sign"> ${icon('seal')}<span>${esc(t('sign'))}</span></label>
        <span id="c-crypto" class="crypto-status hint" aria-live="polite"></span>
        <label class="spell hidden" title="${esc(t('spellLanguage'))}">${icon('spell')}<select name="spell" data-local="1" aria-label="${esc(t('spellLanguage'))}"></select></label>
      </div>
      <div class="editor-tools">${FORMAT_TOOLS.map((x) => (x === '|' ? '<span class="sep"></span>'
        : `<button type="button" class="icon-btn" data-cmd="${x[1]}" ${x[2] ? `data-arg="${x[2]}"` : ''} title="${esc(t(x[3]))}">${icon(x[0])}</button>`)).join('')}
        <span class="table-tools hidden"><span class="sep"></span>${TABLE_TOOLS.map((x) =>
          `<button type="button" class="icon-btn" data-table="${x[1]}" title="${esc(t(x[2]))}">${icon(x[0])}</button>`).join('')}</span>
        <span class="image-tools hidden"><span class="sep"></span>${IMAGE_SIZES.map((p) =>
          `<button type="button" class="size-btn" data-size="${p}" title="${esc(t('imageSize'))}">${p} %</button>`).join('')}
          <button type="button" class="icon-btn" data-image="remove" title="${esc(t('imageRemove'))}">${icon('trash')}</button></span></div>
      <div class="editor-wrap">
        <div class="editor" contenteditable="true" spellcheck="true" role="textbox" aria-multiline="true"></div>
        <div class="img-handle hidden" title="${esc(t('imageResize'))}"></div>
      </div>
      <div class="chips" id="att-list"></div>
      <div class="drop-hint hidden">${icon('attach')}<span>${esc(t('dropToAttach'))}</span></div>
    </div>
    <div class="modal-foot">
      <button id="c-attach">${icon('attach')}<span>${esc(t('attach'))}</span></button>
      <button id="c-templates" title="${esc(t('templatesSnippets'))}">${icon('template')}<span>${esc(t('templates'))}</span></button>
      <span id="c-status" class="hint"></span><span class="spacer"></span>
      <button id="c-cancel">${esc(t('close'))}</button>
      <button id="c-later" title="${esc(t('sendLater'))}">${icon('clock')}<span>${esc(t('sendLater'))}</span></button>
      <button id="c-send" class="primary" title="Ctrl+Enter">${icon('sent')}<span>${esc(t('send'))}</span></button>
    </div>`;
  const field = (n) => $(`[name="${n}"]`, dlg);
  // The account that sends and the chosen identity (see the From list).
  const fromAcc = () => field('from').value.split('|')[0];
  const fromIdentity = () => field('from').value.split('|')[1] || '';
  const identity = () => identitiesOf(accountById(fromAcc())).find((i) => i.id === fromIdentity());
  if (!field('from').value.startsWith(`${accountId}|`)) field('from').value = `${accountId}|`;
  const editor = $('.editor', dlg);
  editor.innerHTML = draft.html || (draft.text ? textToHtml(draft.text) : '<p><br></p>');
  // Signature of the sender: below the own text, above a quote. A draft
  // that is edited again already contains it.
  if (!draft.draftRef && !editor.querySelector('[data-mails-signature]')) {
    const sig = document.createElement('div');
    sig.innerHTML = signatureHtml(identity()?.signature || '');
    const first = editor.firstElementChild;
    if (first && first.tagName === 'P' && !first.textContent.trim()) first.after(sig.firstElementChild);
    else editor.append(sig.firstElementChild);
  }
  // Another sender: swap the signature.
  // In plain text the old signature text is replaced, if it is still there.
  let lastSignature = identity()?.signature || '';
  field('from').addEventListener('change', () => {
    const next = identity()?.signature || '';
    if (plain) {
      const text = plainText();
      const old = lastSignature ? `-- \n${lastSignature}` : '';
      const at = old ? text.lastIndexOf(old) : -1;
      if (at >= 0) editor.textContent = text.slice(0, at) + (next ? `-- \n${next}` : '') + text.slice(at + old.length);
      else if (next && !old) editor.textContent = `${text.replace(/\n+$/, '')}\n\n-- \n${next}\n`;
    } else {
      const box = editor.querySelector('[data-mails-signature]');
      if (box) box.outerHTML = signatureHtml(next);
    }
    lastSignature = next;
  });
  // Completion of addresses from the address book (contacts.js).
  for (const n of ['to', 'cc', 'bcc']) attachAddressCompletion(field(n));

  /* --- Masked sender address (Fastmail, point 16; masked.js) ---
     The mask button next to "From" is only shown for JMAP accounts. It
     creates a new disposable address for this message (website = domain
     of the first recipient, note = subject), adds it as a sender identity
     of the account and selects it. */
  const maskedBtn = $('#c-masked', dlg);
  const showMasked = () => maskedBtn.classList.toggle('hidden', !maskedPossible(accountById(fromAcc())));
  showMasked();
  field('from').addEventListener('change', showMasked);
  maskedBtn.onclick = async () => {
    maskedBtn.disabled = true;
    const acc = fromAcc();
    const first = SendChecks.parseField(field('to').value)[0]?.address || '';
    const made = await createMaskedSender(acc, first, field('subject')?.value || '');
    maskedBtn.disabled = false;
    if (!made?.identity) return;
    const a = accountById(acc);
    const i = identitiesOf(a).find((x) => x.id === made.identity) || { id: made.identity, name: '', email: made.email };
    const opt = document.createElement('option');
    opt.value = `${acc}|${i.id}`;
    opt.textContent = `${accountLabel(a)} – ${fmtAddr({ name: i.name, address: i.email })}`;
    field('from').append(opt);
    field('from').value = opt.value;
    field('from').dispatchEvent(new Event('change'));
  };

  /* --- Encryption and signature (point 19, see main/mailcrypt.js) --- */
  // The core says what is possible for the recipients (own keys,
  // keys of the recipients, looked up in their Web Key Directory). The
  // switches follow the account's preferences until the user changes them.
  const cryptoState = {
    plan: null, seq: 0, timer: null, looking: false,
    touchedEncrypt: draft.security?.encrypt != null, touchedSign: draft.security?.sign != null
  };
  if (draft.security) {
    field('encrypt').checked = !!draft.security.encrypt;
    field('sign').checked = !!draft.security.sign;
  }
  const recipientList = () => [...new Set(['to', 'cc', 'bcc']
    .flatMap((n) => field(n).value.match(/[^\s<>,;"'()]+@[^\s<>,;"'()]+\.[^\s<>,;"'()]+/g) || [])
    .map((a) => a.toLowerCase()))];
  const methodName = (m) => (m === 'smime' ? 'S/MIME' : 'OpenPGP');
  const showCrypto = () => {
    const p = cryptoState.plan;
    // Until the first answer arrives the switches stay as they are.
    const hasOwn = p ? !!(p.own.pgp || p.own.smime) : true;
    for (const n of ['encrypt', 'sign']) {
      const box = field(n);
      box.disabled = !hasOwn;
      if (!hasOwn) box.checked = false;
      box.closest('label').title = hasOwn ? t(n === 'encrypt' ? 'encryptTip' : 'signTip') : t('cryptoNoOwnKey');
      box.closest('label').classList.toggle('on', box.checked);
    }
    const out = $('#c-crypto', dlg);
    out.className = 'crypto-status hint';
    let text = '';
    if (cryptoState.looking) text = t('cryptoLooking');
    else if (p && field('encrypt').checked) {
      if (!recipientList().length) text = '';
      else if (p.encryptMethod) { text = t('cryptoWillEncrypt', { method: methodName(p.encryptMethod) }); out.classList.add('ok'); }
      else {
        const missing = (p.own.pgp ? p.pgp : p.smime).missing;
        text = t('cryptoMissing', { list: missing.join(', ') });
        out.classList.add('warn');
      }
    } else if (p && field('sign').checked && p.signMethod) text = t('cryptoWillSign', { method: methodName(p.signMethod) });
    out.textContent = text;
  };
  /** Ask the core again; `lookup` also searches missing keys online. */
  const refreshCrypto = async (lookup = false) => {
    const seq = ++cryptoState.seq;
    const list = recipientList();
    if (lookup && list.length) { cryptoState.looking = true; showCrypto(); }
    const plan = await api.cryptoPlan(fromAcc(), list, lookup).catch(() => null);
    if (seq !== cryptoState.seq || !dlg.open) return;
    cryptoState.looking = false;
    cryptoState.plan = plan;
    if (plan) {
      if (!cryptoState.touchedSign) field('sign').checked = !!(plan.prefs.sign && plan.signMethod);
      if (!cryptoState.touchedEncrypt) {
        field('encrypt').checked = plan.prefs.encrypt === 'always'
          || (plan.prefs.encrypt === 'auto' && !!plan.encryptMethod && list.length > 0);
      }
    }
    showCrypto();
  };
  for (const n of ['to', 'cc', 'bcc']) {
    field(n).addEventListener('input', () => { clearTimeout(cryptoState.timer); cryptoState.timer = setTimeout(() => refreshCrypto(false), 600); });
    field(n).addEventListener('change', () => refreshCrypto(true));
  }
  field('from').addEventListener('change', () => refreshCrypto(true));
  field('encrypt').addEventListener('change', () => { cryptoState.touchedEncrypt = true; showCrypto(); });
  field('sign').addEventListener('change', () => { cryptoState.touchedSign = true; showCrypto(); });
  /** The choice for collect(): only what is possible. */
  const securityChoice = () => ({
    sign: field('sign').checked && !field('sign').disabled,
    encrypt: field('encrypt').checked && !field('encrypt').disabled
  });

  /* --- Formatting toolbar --- */
  document.execCommand('defaultParagraphSeparator', false, 'p');
  dlg.querySelectorAll('[data-cmd]').forEach((b) => {
    b.onmousedown = (e) => e.preventDefault(); // keep the selection in the editor
    b.onclick = async () => {
      if (b.dataset.cmd === 'msImage') return insertImages();
      if (b.dataset.cmd === 'msTable') return insertTable();
      let arg = b.dataset.arg || null;
      if (b.dataset.cmd === 'createLink') {
        const sel = window.getSelection();
        const range = sel.rangeCount ? sel.getRangeAt(0).cloneRange() : null;
        arg = await askText(t('fmtLink'), 'https://');
        if (!arg || !/^(https?:|mailto:)/i.test(arg)) return;
        editor.focus();
        if (range) { sel.removeAllRanges(); sel.addRange(range); }
      }
      editor.focus();
      document.execCommand(b.dataset.cmd, false, arg);
      changed();
    };
  });
  /* --- Pictures in the text --- */
  // Remember where the cursor was: the file dialog takes the focus away.
  let savedRange = null;
  const rememberRange = () => {
    const sel = window.getSelection();
    if (sel.rangeCount && editor.contains(sel.getRangeAt(0).commonAncestorContainer)) savedRange = sel.getRangeAt(0).cloneRange();
  };
  const restoreRange = () => {
    editor.focus();
    if (!savedRange) return;
    const sel = window.getSelection();
    sel.removeAllRanges();
    sel.addRange(savedRange);
  };
  /** Place pictures ({ name, url }) at the cursor, at most DEFAULT_IMAGE_WIDTH wide. */
  const placeImages = async (images) => {
    let html = '';
    for (const img of images) {
      const natural = await imageWidth(img.url);
      if (!natural) continue;
      const width = Math.min(natural, DEFAULT_IMAGE_WIDTH);
      html += `<img src="${esc(img.url)}" alt="${esc(img.name || '')}" width="${width}" style="width:${width}px;max-width:100%;height:auto">`;
    }
    if (!html) return;
    restoreRange();
    document.execCommand('insertHTML', false, html);
    changed();
  };
  /** Too large pictures are named in a message instead of being inserted. */
  const tooLarge = (list) => list.filter((x) => x.tooLarge || x.size > MAX_INLINE_IMAGE)
    .forEach((x) => toast(t('imageTooLarge', { name: x.name }), true));
  const insertImages = async () => {
    rememberRange();
    const picked = await guard(api.pickImages) || [];
    tooLarge(picked);
    await placeImages(picked.filter((x) => x.url));
  };
  /** Pictures from the clipboard or from a drop: File objects. */
  const insertImageFiles = async (files) => {
    const list = files.map((f) => ({ name: f.name, size: f.size, file: f }));
    tooLarge(list);
    const ok = list.filter((x) => x.size <= MAX_INLINE_IMAGE);
    await placeImages(await Promise.all(ok.map(async (x) => ({ name: x.name, url: await readAsDataUrl(x.file) }))));
  };

  /* --- Selected picture: sizes and the handle to resize it --- */
  let selectedImg = null;
  const handle = $('.img-handle', dlg);
  const imageTools = $('.image-tools', dlg);
  const placeHandle = () => {
    if (!selectedImg || !editor.contains(selectedImg)) { selectImage(null); return; }
    const wrap = editor.parentElement.getBoundingClientRect();
    const r = selectedImg.getBoundingClientRect();
    const ed = editor.getBoundingClientRect();
    // Hidden when the corner is scrolled out of the editor.
    const visible = r.bottom <= ed.bottom && r.bottom >= ed.top;
    handle.classList.toggle('hidden', !visible);
    handle.style.left = `${r.right - wrap.left - 6}px`;
    handle.style.top = `${r.bottom - wrap.top - 6}px`;
  };
  function selectImage(img) {
    if (selectedImg) selectedImg.classList.remove('mails-selected');
    selectedImg = img;
    if (img) img.classList.add('mails-selected');
    imageTools.classList.toggle('hidden', !img);
    handle.classList.toggle('hidden', !img);
    if (img) placeHandle();
  }
  /** Set the width of the selected picture (pixels); the height follows. */
  const setImageWidth = (width) => {
    if (!selectedImg) return;
    const w = Math.max(16, Math.round(width));
    selectedImg.setAttribute('width', String(w));
    selectedImg.removeAttribute('height');
    selectedImg.style.width = `${w}px`;
    selectedImg.style.height = 'auto';
    selectedImg.style.maxWidth = '100%';
    placeHandle();
    changed();
  };
  editor.addEventListener('click', (e) => selectImage(e.target.tagName === 'IMG' ? e.target : null));
  editor.addEventListener('scroll', placeHandle);
  editor.addEventListener('input', () => { if (selectedImg) placeHandle(); });
  imageTools.querySelectorAll('[data-size]').forEach((b) => {
    b.onmousedown = (e) => e.preventDefault();
    b.onclick = () => { if (selectedImg) setImageWidth((selectedImg.naturalWidth || selectedImg.width) * Number(b.dataset.size) / 100); };
  });
  $('[data-image="remove"]', imageTools).onclick = () => {
    if (!selectedImg) return;
    selectedImg.remove();
    selectImage(null);
    changed();
  };
  // Drag the corner: the picture keeps its proportions.
  handle.addEventListener('pointerdown', (e) => {
    if (!selectedImg) return;
    e.preventDefault();
    handle.setPointerCapture(e.pointerId);
    const startX = e.clientX;
    const startW = selectedImg.getBoundingClientRect().width;
    const maxW = editor.clientWidth - 24;
    const move = (ev) => setImageWidth(Math.min(maxW, Math.max(16, startW + ev.clientX - startX)));
    const up = () => { handle.removeEventListener('pointermove', move); handle.removeEventListener('pointerup', up); };
    handle.addEventListener('pointermove', move);
    handle.addEventListener('pointerup', up);
  });

  /* --- Tables --- */
  const tableTools = $('.table-tools', dlg);
  /** The table cell the cursor is in (or null). */
  const currentCell = () => {
    const sel = window.getSelection();
    const node = sel.rangeCount ? sel.getRangeAt(0).startContainer : null;
    const el = node && (node.nodeType === Node.ELEMENT_NODE ? node : node.parentElement);
    const cell = el?.closest('td, th');
    return cell && editor.contains(cell) ? cell : null;
  };
  const updateTableTools = () => tableTools.classList.toggle('hidden', plain || !currentCell());
  const insertTable = async () => {
    rememberRange();
    const size = await askTableSize();
    if (!size) return;
    restoreRange();
    document.execCommand('insertHTML', false, tableHtml(size.rows, size.cols));
    changed();
    updateTableTools();
  };
  /** Put the cursor into a cell. */
  const focusCell = (cell) => {
    if (!cell) return;
    const range = document.createRange();
    range.selectNodeContents(cell);
    range.collapse(true);
    const sel = window.getSelection();
    sel.removeAllRanges();
    sel.addRange(range);
  };
  const emptyCell = (like) => { const c = document.createElement(like?.tagName === 'TH' ? 'th' : 'td'); c.innerHTML = '<br>'; return c; };
  const tableAction = (action) => {
    const cell = currentCell();
    if (!cell) return;
    const row = cell.parentElement;
    const table = cell.closest('table');
    const col = [...row.children].indexOf(cell);
    const rows = [...table.rows];
    if (action === 'rowAdd') {
      const fresh = document.createElement('tr');
      for (const c of row.children) fresh.append(emptyCell(c));
      row.after(fresh);
      focusCell(fresh.children[Math.min(col, fresh.children.length - 1)]);
    } else if (action === 'colAdd') {
      for (const r of rows) {
        const ref = r.children[Math.min(col, r.children.length - 1)];
        if (ref) ref.after(emptyCell(ref)); else r.append(emptyCell());
      }
      focusCell(row.children[col + 1]);
    } else if (action === 'rowRemove') {
      const next = row.nextElementSibling || row.previousElementSibling;
      row.remove();
      if (!table.rows.length) table.remove(); else focusCell(next.children[Math.min(col, next.children.length - 1)]);
    } else if (action === 'colRemove') {
      for (const r of rows) r.children[col]?.remove();
      if (![...table.rows].some((r) => r.children.length)) table.remove();
      else focusCell(row.children[Math.max(0, col - 1)]);
    } else if (action === 'tableRemove') {
      table.remove();
    }
    editor.focus();
    changed();
    updateTableTools();
  };
  tableTools.querySelectorAll('[data-table]').forEach((b) => {
    b.onmousedown = (e) => e.preventDefault(); // keep the cursor in the cell
    b.onclick = () => tableAction(b.dataset.table);
  });
  // Tab moves to the next cell (a new row after the last one), Shift+Tab back.
  editor.addEventListener('keydown', (e) => {
    if (e.key !== 'Tab' || plain) return;
    const cell = currentCell();
    if (!cell) return;
    e.preventDefault();
    const cells = [...cell.closest('table').querySelectorAll('td, th')];
    const i = cells.indexOf(cell) + (e.shiftKey ? -1 : 1);
    if (i >= cells.length) {
      // After the last cell: a new row, starting in its first cell.
      tableAction('rowAdd');
      focusCell(cell.parentElement.nextElementSibling?.firstElementChild);
    } else if (i >= 0) focusCell(cells[i]);
  });
  const onSelection = () => { if (dlg.open) updateTableTools(); };
  document.addEventListener('selectionchange', onSelection);

  /* --- Plain text or formatted text --- */
  let plain = false;
  const plainBox = field('plain');
  /** Text of the editor in plain text mode (no-break spaces become spaces). */
  const plainText = () => editor.innerText.replace(/\u00a0/g, ' ').replace(/\n{3,}/g, '\n\n');
  /** Show the editor as plain text: formatting tools disappear. */
  const setPlainView = (on) => {
    plain = on;
    plainBox.checked = on;
    editor.setAttribute('contenteditable', on ? 'plaintext-only' : 'true');
    editor.classList.toggle('plain', on);
    $('.editor-tools', dlg).classList.toggle('hidden', on);
    selectImage(null);
    updateTableTools();
  };
  /** Turn the content into plain text (the signature stays recognisable). */
  const toPlain = () => {
    const sig = editor.querySelector('[data-mails-signature]');
    const sigText = sig ? htmlToText(sig).trimEnd() : '';
    if (sig) sig.remove();
    let text = htmlToText(editor).replace(/\n+$/, '');
    if (sigText) text += `\n\n${sigText}`;
    editor.textContent = `${text}\n`;
    setPlainView(true);
  };
  /** Turn plain text into formatted text again; the signature becomes the marked block. */
  const toHtml = () => {
    let text = plainText();
    const sigText = identity()?.signature ? `-- \n${identity().signature}` : '';
    let sig = '';
    const at = sigText ? text.lastIndexOf(sigText) : -1;
    if (at >= 0) { text = text.slice(0, at) + text.slice(at + sigText.length); sig = signatureHtml(identity().signature); }
    editor.innerHTML = text.replace(/\n+$/, '').split(/\n/).map((l) => `<p>${esc(l) || '<br>'}</p>`).join('') + sig;
    setPlainView(false);
  };
  plainBox.addEventListener('change', () => {
    if (plainBox.checked) {
      // Pictures, tables and formatting are lost: ask first.
      if (hasRichContent(editor) && !confirm(t('plainTextLoses'))) { plainBox.checked = false; return; }
      toPlain();
    } else {
      toHtml();
    }
    changed();
  });

  /* --- Language of the spelling check --- */
  fillSpellLanguages(field('spell')).then((shown) => { if (shown) $('.spell', dlg).classList.remove('hidden'); });
  field('spell').addEventListener('change', async () => {
    const code = field('spell').value;
    const info = await guard(() => api.setSpellLanguages(code ? [code] : []));
    if (!info) return;
    state.settings.spellLanguages = code ? [code] : [];
    // Check the text again with the new dictionary.
    editor.spellcheck = false;
    requestAnimationFrame(() => { editor.spellcheck = true; });
  });

  // Pasted content: keep simple formatting, drop scripts and styles.
  // Pictures from the clipboard (screenshots, copied images) are placed
  // into the text; pictures inside pasted HTML are left out (they would
  // load from the internet).
  editor.addEventListener('paste', (e) => {
    if (plain) return; // plaintext-only takes the text alone
    const images = [...(e.clipboardData.files || [])].filter((f) => f.type.startsWith('image/'));
    const html = e.clipboardData.getData('text/html');
    const htmlText = html ? new DOMParser().parseFromString(html, 'text/html').body.textContent.trim() : '';
    if (images.length && !htmlText) {
      e.preventDefault();
      rememberRange();
      insertImageFiles(images);
      return;
    }
    if (!html) return;
    e.preventDefault();
    document.execCommand('insertHTML', false, DOMPurify.sanitize(html, {
      FORBID_TAGS: ['style', 'img', 'form', 'input', 'button', 'meta'], FORBID_ATTR: ['style', 'class', 'id']
    }));
  });

  /* --- Attachments: button and drag & drop --- */
  // Services for large attachments (settings → "Large attachments as
  // links"); read now, so the "as link" buttons can be shown.
  loadFilelinks().then(() => renderAtt());
  /** Files sent as links so far: [{ url, name, size }]. */
  const linked = [];
  /** Asked once about large attachments; "keep" is not asked again. */
  let askedLarge = false;
  const renderAtt = () => {
    const canLink = !!state.filelinks?.length;
    $('#att-list', dlg).innerHTML = attachments.map((a, i) =>
      `<span class="chip">${icon('attach')}${esc(a.name)} (${esc(fmtSize(a.size))})
        ${canLink ? `<button class="chip-link" data-i="${i}" title="${esc(t('filelinkSend'))}">${icon('cloud')}</button>` : ''}
        <button class="chip-remove" data-i="${i}" title="${esc(t('remove'))}">${icon('close')}</button></span>`).join('');
    dlg.querySelectorAll('.chip-remove').forEach((x) => { x.onclick = () => { attachments.splice(+x.dataset.i, 1); renderAtt(); changed(); }; });
    dlg.querySelectorAll('.chip-link').forEach((x) => { x.onclick = () => sendAsLinks([attachments[+x.dataset.i]], true); });
  };
  /**
   * Put the download links into the text: formatted text gets one marked
   * block before the signature (extended by later uploads), plain text
   * gets the lines before the "-- " signature line.
   */
  const insertLinks = (links) => {
    linked.push(...links);
    if (plain) {
      const text = plainText();
      const at = text.lastIndexOf('\n-- \n');
      const add = `\n${filelinkBlockText(links)}`;
      editor.textContent = at >= 0 ? `${text.slice(0, at)}${add}${text.slice(at)}` : `${text.replace(/\n+$/, '')}\n${add}`;
      return;
    }
    let box = editor.querySelector('[data-mails-filelink]');
    if (!box) {
      box = document.createElement('div');
      box.dataset.mailsFilelink = '1';
      const sig = editor.querySelector('[data-mails-signature]');
      // Before the signature or the quoted text, otherwise at the end.
      const before = sig || editor.querySelector('blockquote, [data-mails-quote]');
      if (before) editor.insertBefore(box, before); else editor.appendChild(box);
    }
    box.innerHTML = filelinkBlockHtml(linked);
  };
  /**
   * Upload attachments and replace them by links.
   * @param {Array} files attachments of this message
   * @param {boolean} asked the user chose "as link" for them
   */
  const sendAsLinks = async (files, asked) => {
    const size = files.reduce((n, a) => n + (a.size || 0), 0);
    const id = await chooseFilelink(size, asked);
    if (!id) return;
    const buttons = dlg.querySelectorAll('.modal-foot button');
    buttons.forEach((b) => { b.disabled = true; });
    try {
      const done = await uploadFilelinks(id, files, status);
      if (!done.length) return;
      for (const d of done) {
        const i = attachments.findIndex((a) => a.path === d.path);
        if (i >= 0) attachments.splice(i, 1);
      }
      insertLinks(done.map(({ url, name, size: bytes }) => ({ url, name, size: bytes })));
      renderAtt();
      changed();
    } finally {
      buttons.forEach((b) => { b.disabled = false; });
    }
  };
  /** Large attachments (over the limit in the settings): offer links. */
  const checkLarge = () => {
    const limit = (state.settings.filelinkThreshold || 10) * 1024 * 1024;
    const total = attachments.reduce((n, a) => n + (a.size || 0), 0);
    if (askedLarge || total <= limit) return;
    askedLarge = true;
    if (!state.filelinks?.length) { toast(t('filelinkNone', { size: fmtSize(total) })); return; }
    sendAsLinks([...attachments], false);
  };
  const addFiles = (files) => { if (files?.length) { attachments.push(...files); renderAtt(); changed(); checkLarge(); } };
  $('#c-attach', dlg).onclick = async () => addFiles(await guard(api.pickFiles));
  const hasFiles = (e) => [...(e.dataTransfer?.types || [])].includes('Files');
  let dragDepth = 0;
  dlg.addEventListener('dragenter', (e) => { if (hasFiles(e)) { dragDepth++; $('.drop-hint', dlg).classList.remove('hidden'); } });
  dlg.addEventListener('dragleave', (e) => { if (hasFiles(e) && --dragDepth <= 0) { dragDepth = 0; $('.drop-hint', dlg).classList.add('hidden'); } });
  dlg.addEventListener('dragover', (e) => { if (hasFiles(e)) { e.preventDefault(); e.dataTransfer.dropEffect = 'copy'; } });
  // Capture phase: files must not be inserted into the editor as images.
  // Pictures dropped onto the text are placed there (formatted text only);
  // everything else becomes an attachment.
  dlg.addEventListener('drop', async (e) => {
    if (!hasFiles(e)) return;
    e.preventDefault();
    e.stopPropagation();
    dragDepth = 0;
    $('.drop-hint', dlg).classList.add('hidden');
    let files = [...e.dataTransfer.files];
    if (!plain && editor.contains(e.target)) {
      const images = files.filter((f) => f.type.startsWith('image/'));
      if (images.length) {
        files = files.filter((f) => !images.includes(f));
        const at = document.caretRangeFromPoint?.(e.clientX, e.clientY);
        if (at) savedRange = at; else rememberRange();
        await insertImageFiles(images);
      }
    }
    if (files.length) addFiles(await guard(() => api.droppedFiles(files)));
  }, true);
  renderAtt();

  /* --- Collect the message --- */
  const collect = () => {
    // Plain text: no HTML part at all.
    let html;
    if (!plain) {
      const copy = editor.cloneNode(true);
      // The selection mark of a picture is not part of the message.
      copy.querySelectorAll('.mails-selected').forEach((n) => { n.classList.remove('mails-selected'); if (!n.classList.length) n.removeAttribute('class'); });
      const body = DOMPurify.sanitize(copy.innerHTML, { FORBID_TAGS: ['style', 'form', 'input', 'button'] });
      html = `<!DOCTYPE html><html><head><meta charset="utf-8"></head><body>${body}</body></html>`;
    }
    return {
      to: field('to').value.trim(), cc: field('cc').value.trim(), bcc: field('bcc').value.trim(),
      subject: field('subject').value,
      html,
      text: plain ? `${plainText().replace(/\s+$/, '')}\n` : htmlToText(editor),
      inReplyTo: draft.inReplyTo, references: draft.references,
      replyTo: draft.replyTo,
      identity: fromIdentity(),
      priority: field('priority').value,
      receipt: field('receipt').checked,
      // Sign / encrypt (OpenPGP or S/MIME, chosen by the core).
      security: securityChoice(),
      attachments: attachments.map((a) => ({ path: a.path, name: a.name }))
    };
  };
  // Empty: nothing typed (the inserted signature does not count).
  const ownText = () => { const c = editor.cloneNode(true); c.querySelectorAll('[data-mails-signature]').forEach((n) => n.remove()); return c.textContent.trim(); };
  const isEmpty = () => !field('to').value.trim() && !field('subject').value.trim() && !ownText() && !attachments.length;

  /* --- Automatic drafts --- */
  // The draft is saved a few seconds after the last change. Saves run one
  // after the other; each new version replaces the previous one.
  let saved = draft.draftRef ? { accountId, ...draft.draftRef } : null;
  let dirty = false;
  let autosave = true;
  let saveTimer = null;
  let chain = Promise.resolve();
  const status = (text) => { $('#c-status', dlg).textContent = text; };
  const saveDraftNow = () => {
    clearTimeout(saveTimer);
    if (!dirty || !autosave) return chain;
    dirty = false;
    chain = chain.then(async () => {
      const acc = fromAcc();
      const previous = saved && saved.accountId === acc ? saved : null;
      if (saved && saved.accountId !== acc) await api.deleteDraft(saved.accountId, saved).catch(() => {});
      try {
        const ref = await api.saveDraft(acc, collect(), previous);
        saved = { accountId: acc, ...ref };
        status(t('draftSaved', { time: new Date().toLocaleTimeString(document.documentElement.lang, { hour: '2-digit', minute: '2-digit' }) }));
      } catch (err) {
        if (err.code === 'NO_DRAFTS') { autosave = false; return; }
        dirty = true;
        status(t('draftFailed'));
      }
    });
    return chain;
  };
  const changed = () => {
    dirty = true;
    clearTimeout(saveTimer);
    if (autosave) saveTimer = setTimeout(saveDraftNow, 4000);
  };
  // Settings of the window itself (format switch, spelling language) are no change of the message.
  dlg.querySelectorAll('input:not([data-local]), select:not([data-local])').forEach((el) => el.addEventListener('input', changed));
  field('from').addEventListener('change', changed);
  editor.addEventListener('input', changed);

  /* --- Templates and text snippets (templates.js) --- */
  /** The own text: without signature, quoted message and its "… wrote:" line. */
  const ownPart = () => {
    const copy = editor.cloneNode(true);
    copy.querySelectorAll('[data-mails-signature], [data-mails-quote]').forEach((el) => el.remove());
    copy.querySelectorAll('blockquote[type="cite"]').forEach((q) => {
      if (q.previousElementSibling?.tagName === 'P') q.previousElementSibling.remove();
      q.remove();
    });
    return copy;
  };
  const ownIsEmpty = () => {
    if (plain) {
      const text = plainText();
      const sig = lastSignature ? text.lastIndexOf(`-- \n${lastSignature}`) : -1;
      return !(sig >= 0 ? text.slice(0, sig) : text).split('\n').filter((l) => !l.startsWith('>')).join('').trim();
    }
    const own = ownPart();
    return !own.textContent.trim() && !own.querySelector('img, table');
  };
  /** Values of the placeholders ({name}, {firstname}, {myname}, {date}). */
  const placeholderValues = async () => ({ ...(await recipientNames(field('to').value)), myname: identity()?.name || accountById(fromAcc())?.name || '' });
  /** Put text at the cursor, or at the start when the cursor is not in the editor. */
  const insertAtCursor = (html, text) => {
    const sel = window.getSelection();
    const inside = savedRange || (sel.rangeCount && editor.contains(sel.getRangeAt(0).commonAncestorContainer) ? sel.getRangeAt(0) : null);
    editor.focus();
    if (inside) { sel.removeAllRanges(); sel.addRange(inside); }
    else { const r = document.createRange(); r.setStart(editor, 0); r.collapse(true); sel.removeAllRanges(); sel.addRange(r); }
    if (plain) document.execCommand('insertText', false, text);
    else document.execCommand('insertHTML', false, html);
    savedRange = null;
    changed();
  };
  const templateHooks = {
    subject: () => field('subject').value.trim(),
    ownHtml: () => (plain ? textToHtml(plainText().split(/\n-- \n/)[0].replace(/\n+$/, '')) : ownPart().innerHTML),
    selectionHtml: () => {
      const r = savedRange;
      if (!r || r.collapsed) return '';
      const box = document.createElement('div');
      box.append(r.cloneContents());
      return plain ? textToHtml(box.textContent) : box.innerHTML;
    },
    async applyTemplate(x) {
      const ctx = await placeholderValues();
      if (x.subject && !field('subject').value.trim()) field('subject').value = fillPlaceholders(x.subject, ctx, false);
      const html = fillPlaceholders(templateHtml(x.html), ctx);
      const text = fillPlaceholders(templateText(x.html), ctx, false);
      if (ownIsEmpty()) {
        // Nothing written yet: the template becomes the text, above the
        // signature and a quoted message.
        if (plain) {
          editor.textContent = `${text}\n${plainText().replace(/^\n+/, '\n')}`;
        } else {
          while (editor.firstElementChild?.tagName === 'P' && !editor.firstElementChild.textContent.trim() && !editor.firstElementChild.querySelector('img')) editor.firstElementChild.remove();
          editor.insertAdjacentHTML('afterbegin', `${html}<p><br></p>`);
        }
        savedRange = null;
        changed();
      } else {
        insertAtCursor(html, text);
      }
    },
    async insertSnippet(x) {
      const ctx = await placeholderValues();
      insertAtCursor(fillPlaceholders(templateHtml(x.html), ctx), fillPlaceholders(templateText(x.html), ctx, false));
    }
  };
  // The button keeps the cursor (and a selection) of the editor.
  $('#c-templates', dlg).onmousedown = (e) => { e.preventDefault(); savedRange = null; rememberRange(); };
  $('#c-templates', dlg).onclick = (e) => templateMenu(e, templateHooks);
  // A snippet's shortcut followed by Tab is replaced by the snippet. Runs
  // before the table's Tab handling (capture phase).
  editor.addEventListener('keydown', async (e) => {
    if (e.key !== 'Tab' || e.shiftKey || e.ctrlKey || e.metaKey || e.altKey) return;
    const sel = window.getSelection();
    if (!sel.rangeCount || !sel.isCollapsed) return;
    const node = sel.anchorNode;
    if (node?.nodeType !== Node.TEXT_NODE) return;
    const before = node.textContent.slice(0, sel.anchorOffset);
    const word = /(\S+)$/.exec(before)?.[1];
    const x = snippetByShortcut(word);
    if (!x) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    const r = document.createRange();
    r.setStart(node, sel.anchorOffset - word.length);
    r.setEnd(node, sel.anchorOffset);
    sel.removeAllRanges();
    sel.addRange(r);
    savedRange = r;
    await templateHooks.insertSnippet(x);
  }, true);

  /** Close the window; `discard` deletes the saved draft. */
  const finish = async (discard) => {
    clearTimeout(saveTimer);
    autosave = false;
    await chain;
    if (discard && saved) await api.deleteDraft(saved.accountId, saved).catch(() => {});
    dlg.close();
    if (saved || discard) refreshCurrentDraftsView();
  };

  /* --- Buttons --- */
  $('#c-cancel', dlg).onclick = async () => {
    if (isEmpty()) return finish(true);
    if (!dirty && saved) return finish(false);
    // OK = keep as draft, Cancel = discard
    if (confirm(t('keepDraft'))) { autosave = true; dirty = true; await saveDraftNow(); return finish(false); }
    return finish(true);
  };
  dlg.oncancel = (e) => { e.preventDefault(); $('#c-cancel', dlg).click(); }; // Esc key

  /** Recipients present and - if an attachment is mentioned - attached? */
  const validate = async () => {
    if (!field('to').value.trim() && !field('cc').value.trim() && !field('bcc').value.trim()) { toast(t('needRecipient'), true); return false; }
    // Many open recipients, colleagues and outsiders together, "Reply all" to many.
    const sender = identity() || accountById(fromAcc()) || {};
    const fields = () => ({
      from: sender.email || '', fromText: sender.email ? (sender.name ? `${sender.name} <${sender.email}>` : sender.email) : '',
      to: field('to').value, cc: field('cc').value, bcc: field('bcc').value, replyAll: !!draft.replyAll
    });
    const warnings = SendChecks.check(fields(), state.settings.sendWarnings);
    if (warnings.length) {
      const go = await askSendWarnings(warnings, (kind) => {
        if (kind === 'openRecipients') {
          const next = SendChecks.moveToBcc(fields());
          for (const n of ['to', 'cc', 'bcc']) field(n).value = next[n];
        } else if (kind === 'replyAll') {
          field('to').value = draft.replyAll.sender || field('to').value;
          field('cc').value = '';
        }
        changed();
      });
      if (!go) return false;
    }
    // Encrypt, but a recipient's key is missing: send unencrypted or stop.
    if (securityChoice().encrypt) {
      await refreshCrypto(true);
      const p = cryptoState.plan;
      if (p && !p.encryptMethod) {
        const missing = (p.own.pgp ? p.pgp : p.smime).missing;
        if (!confirm(t('cryptoMissingAsk', { list: missing.join(', ') }))) return false;
        field('encrypt').checked = false;
        cryptoState.touchedEncrypt = true;
        showCrypto();
      }
    }
    if (!attachments.length && mentionsAttachment(editor, field('subject').value)) {
      const choice = await askForgottenAttachment();
      if (choice === 'attach') $('#c-attach', dlg).click();
      return choice === 'send';
    }
    return true;
  };
  let sending = false;
  const send = async () => {
    if (sending) return;
    sending = true;
    const go = await validate().finally(() => { sending = false; });
    if (!go) return;
    const btn = $('#c-send', dlg);
    btn.disabled = true;
    $('span', btn).textContent = t('sending');
    clearTimeout(saveTimer);
    autosave = false;
    await chain;
    const acc = fromAcc();
    const message = collect();
    if (saved) {
      if (saved.accountId === acc) message.draft = { folder: saved.folder, uid: saved.uid };
      else await api.deleteDraft(saved.accountId, saved).catch(() => {});
    }
    // "Undo send" (settings, off by default): the message is held back for
    // a few seconds in the core and can be taken back meanwhile.
    const hold = Number(state.settings.undoSend) || 0;
    let jobId = null;
    const ok = hold > 0
      ? await guard(() => api.scheduleSend(acc, message, Date.now() + hold * 1000, { undo: true }).then((id) => { jobId = id; return true; }))
      : await guard(() => api.send(acc, message).then(() => true));
    if (ok) {
      saved = null;
      dlg.close();
      if (jobId) showUndoSend(jobId, hold, message.subject);
      else toast(t('messageSent'));
      refreshCurrentDraftsView();
    } else {
      autosave = true;
      btn.disabled = false;
      $('span', btn).textContent = t('send');
    }
  };
  $('#c-send', dlg).onclick = send;
  $('#c-later', dlg).onclick = async () => {
    if (!(await validate())) return;
    const at = await chooseTime(t('sendLater'));
    if (!at) return;
    const acc = fromAcc();
    const ok = await guard(() => api.scheduleSend(acc, collect(), at).then(() => true));
    if (!ok) return;
    // The scheduled copy is kept by Mails; the draft is no longer needed.
    await finish(true);
    toast(t('scheduledFor', { time: fmtLong(new Date(at).toISOString()) }));
    loadScheduled();
  };
  dlg.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); send(); }
  });
  // #modal is shared with other dialogs: remove everything set up here.
  dlg.onclose = () => {
    // Timers of this composer must not fire into the next dialog of #modal.
    clearTimeout(saveTimer);
    clearTimeout(cryptoState.timer);
    delete dlg.dataset.kind;
    dlg.classList.remove('compose');
    dlg.oncancel = null;
    dlg.onclose = null;
    document.removeEventListener('selectionchange', onSelection);
  };

  // Plain text: drafts saved as plain text, or the format chosen in the
  // settings for new messages (replies and forwards included).
  if (draft.plain ?? state.settings.composeFormat === 'text') toPlain();

  dlg.showModal();
  refreshCrypto(true);
  if (draft.to || draft.draftRef) {
    editor.focus();
    // Cursor at the very beginning (above the quote).
    const range = document.createRange();
    range.setStart(editor, 0);
    range.collapse(true);
    window.getSelection().removeAllRanges();
    window.getSelection().addRange(range);
  } else {
    field('to').focus();
  }
}

/** Reload the list when it shows a Drafts folder (a draft was added or removed). */
function refreshCurrentDraftsView() {
  if (state.current?.role === 'drafts') loadMessages();
}
