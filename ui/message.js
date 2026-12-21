'use strict';
/**
 * A single message in a window of its own (message.html).
 *
 * Opened by a double-click or Enter in the message list of the main window.
 * The message is identified by the query string (account, folder, uid);
 * rendering, tracking protection and phishing hints are shared with the
 * main window (render.js). Reply and forward open the composer of the main
 * window, because drafts, accounts and "send later" live there.
 *
 * Same security rules as app.js: text from the message is only inserted
 * escaped or as textContent, the body runs in a sandboxed iframe.
 */

const api = window.mails;
let t = window.I18N.translator('en');
const $ = (sel, root = document) => root.querySelector(sel);

/** The message shown in this window. */
const params = new URLSearchParams(location.search);
const ref = {
  accountId: params.get('account'),
  folder: params.get('folder'),
  uid: (() => { try { return JSON.parse(params.get('uid')); } catch { return params.get('uid'); } })()
};
/**
 * An .eml file opened with Mails (main.js openEmlFile): its token. For
 * a file of the system search the window shows the message from its
 * account and falls back to the file when the message is gone.
 */
const fileToken = params.get('file');
/** Pseudo account of messages shown from a file (mail.js FILE_ACCOUNT). */
const FILE_ACCOUNT = '@file';

let settings = {};
let message = null;
let remoteAllowed = false;
/** Is the message in the account's spam folder? (decides Spam / Not spam) */
let inJunk = false;
/** Would deleting be permanent (in the trash, or the account has none)? */
let deletesForever = false;

/* --- Helpers (as in app.js) ------------------------------------------- */

const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const fmtAddr = (a) => (a?.name ? `${a.name} <${a.address}>` : a?.address || '');
const fmtAddrs = (list) => (list || []).map(fmtAddr).join(', ');
const fmtLong = (iso) => new Date(iso).toLocaleString(document.documentElement.lang);
const fmtSize = (n) => (n > 1048576 ? `${(n / 1048576).toFixed(1)} MB` : `${Math.max(1, Math.round(n / 1024))} KB`);
const protectOn = () => settings.trackingProtection !== false;

function toast(msg, isError = false) {
  const el = $('#toast');
  el.textContent = msg;
  el.className = isError ? 'error' : '';
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => el.classList.add('hidden'), isError ? 7000 : 3000);
}

async function guard(fn) {
  try { return await fn(); } catch (err) { toast(window.I18N.errorText(t, err), true); return undefined; }
}

/* --- Rendering ---------------------------------------------------------- */

/** Does the body use external content? (set by render(), for the note) */
let hasRemote = false;

/**
 * Note "External content blocked": not when the content is loaded or the
 * note was closed with its X for this message (until restart).
 */
function updateNotes() {
  const hidden = Notices.isHidden('remote', Notices.messageKey(message, ref));
  $('#remote-banner').classList.toggle('hidden', !hasRemote || remoteAllowed || hidden);
}

/** "Always load external content from this sender" (arrow of "Load images"). */
async function trustSender() {
  const from = Notices.senderOf(message);
  if (!from) return;
  const current = await api.getSettings();
  const saved = await guard(() => api.saveSettings({ remoteSenders: [...new Set([...(current.remoteSenders || []), from])] }));
  if (!saved) return;
  settings = saved;
  remoteAllowed = true;
  toast(t('remoteSenderSaved', { who: from }));
  render();
}

function render() {
  const m = message;
  document.title = m.subject || t('noSubject');
  $('#reader-empty').classList.add('hidden');
  $('#reader-content').classList.remove('hidden');
  $('#msg-subject').textContent = m.subject || t('noSubject');
  $('#msg-from').textContent = fmtAddrs(m.from);
  $('#msg-to').textContent = `${t('to')}: ${fmtAddrs(m.to)}` + (m.cc.length ? `   ${t('cc')}: ${fmtAddrs(m.cc)}` : '');
  $('#msg-date').textContent = fmtLong(m.date);

  // Sender verification and display-name warning
  const info = MailRender.senderInfo(m, t);
  const badge = $('#msg-check');
  badge.className = `sender-check ${info.badge}` + (info.badge ? '' : ' hidden');
  badge.innerHTML = info.badge ? `${icon(info.badge === 'pass' ? 'verified' : 'warning')}<span>${esc(info.badgeText)}</span>` : '';
  badge.title = info.badgeTitle;
  renderSenderWarnings(m, info);
  // A link status of the message shown before must not stay.
  MailRender.showLinkStatus($('#link-status'), '', t);
  // Encrypted / signed (keys.js).
  try { renderSecurity(m, ref); } catch (err) { console.error(err); }

  // Body with tracking protection and link checks
  const body = MailRender.body(m, { remoteAllowed, protect: protectOn() });
  const remote = remoteAllowed;
  MailRender.showInFrame($('#msg-body'), body.html, (html) => api.viewBody(html, remote));
  hasRemote = body.hasRemote;
  updateNotes();
  const parts = [];
  if (body.warnings) parts.push(t('suspiciousLinks', { n: body.warnings }));
  if (body.trackers) parts.push(t('trackersBlocked', { n: body.trackers }));
  if (body.cleaned) parts.push(t('linksCleaned', { n: body.cleaned }));
  const note = $('#msg-privacy');
  note.classList.toggle('hidden', !parts.length);
  note.classList.toggle('warn', !!body.warnings);
  note.innerHTML = parts.length ? `${icon(body.warnings ? 'warning' : 'shield')}<span>${esc(parts.join(' · '))}</span>` : '';

  // Attachments: previews and saving (attachments.js).
  renderAttachmentBox($('#msg-attachments'), ref, m.attachments);
}

/* --- Actions ------------------------------------------------------------ */

async function action(act) {
  if (!message) return;
  // A message shown from a file only offers printing and PDF.
  if (ref.accountId === FILE_ACCOUNT && !['print', 'savePdf'].includes(act)) return;
  switch (act) {
    case 'reply':
    case 'replyAll':
    case 'forward':
      // A reply quotes only the text marked in the message, if any.
      await guard(async () => api.composeFor(act, ref.accountId, ref.folder, ref.uid,
        act === 'forward' ? null : await api.bodySelection($('#msg-body')?.getAttribute('src') || '').catch(() => null)));
      break;
    case 'delete': {
      // Warning first (unless switched off): to the trash, or for good
      // when the message already is in the trash or there is none.
      const kind = deletesForever ? 'delete' : 'trash';
      const subject = message.subject || t('noSubject');
      const ok = await Notices.confirmRemoval(kind, {
        settings,
        text: t(kind === 'trash' ? 'confirmTrashOne' : 'confirmDeleteOne', { subject }),
        onSettings: (s) => { settings = s; }
      });
      if (ok && await guard(() => api.remove(ref.accountId, ref.folder, ref.uid).then(() => true))) window.close();
      break;
    }
    // Spam / not spam: the message leaves this folder, so the window closes
    // (the main window refreshes its list when a message window closes).
    case 'junk':
    case 'notJunk': {
      if ((act === 'junk') === inJunk) break;
      const info = { messageId: message.messageId };
      const call = act === 'junk' ? () => api.markSpam(ref.accountId, ref.folder, ref.uid, info) : () => api.notSpam(ref.accountId, ref.folder, ref.uid, info);
      if (await guard(() => call().then(() => true))) window.close();
      break;
    }
    case 'print':
    case 'savePdf': {
      const html = MailRender.printDocument(message, {
        remoteAllowed, protect: protectOn(), t, fmtAddrs, fmtDate: fmtLong, lang: document.documentElement.lang
      });
      const done = await guard(() => api.printMessage(html, act === 'savePdf' ? 'pdf' : 'print', message.subject || t('noSubject')));
      if (done && act === 'savePdf') toast(t('pdfSaved'));
      break;
    }
    // Address book / blocked senders (same as in the main window).
    case 'addSender': {
      const from = message.from?.[0];
      if (!from?.address) break;
      const res = await guard(() => api.addContacts([{ name: from.name || '', address: from.address }]));
      if (res) toast(res.added ? t('contactsAdded', { n: res.added }) : t('contactsKnown'));
      break;
    }
    case 'block': {
      const address = String(message.from?.[0]?.address || '').toLowerCase();
      if (!address || !confirm(t('confirmBlock', { who: address }))) break;
      const current = await api.getSettings();
      await guard(() => api.saveSettings({ blockedSenders: [...new Set([...(current.blockedSenders || []), address])] }));
      if (await guard(() => api.remove(ref.accountId, ref.folder, ref.uid).then(() => true))) window.close();
      break;
    }
    default: break;
  }
}

/* --- Start --------------------------------------------------------------- */

async function init() {
  const info = await api.info();
  settings = await api.getSettings();
  await Notices.load();
  const lang = window.I18N.resolveLanguage(settings.language, info.locale);
  t = window.I18N.translator(lang);
  document.documentElement.lang = lang;
  document.body.classList.add(info.platform);
  // The text size of the main window applies here as well (styles.css).
  document.body.classList.add(`fs-${settings.fontSize || 'normal'}`);
  document.querySelectorAll('[data-icon]').forEach((el) => { el.innerHTML = icon(el.dataset.icon); });
  document.querySelectorAll('[data-i18n]').forEach((el) => { el.textContent = t(el.dataset.i18n); });
  document.querySelectorAll('[data-i18n-title]').forEach((el) => { el.title = t(el.dataset.i18nTitle); });

  document.querySelectorAll('.toolbar [data-act]').forEach((b) => { b.onclick = () => action(b.dataset.act); });
  $('#btn-load-remote').onclick = () => { remoteAllowed = true; render(); };
  $('#btn-remote-more').onclick = (e) => Notices.dropdown(e.currentTarget, [{ label: t('remoteAlwaysSender'), action: trustSender }]);
  // The X hides the note for this message until Mails restarts.
  $('#btn-remote-close').onclick = () => { Notices.hide('remote', Notices.messageKey(message, ref)); updateNotes(); };
  // Commands of the native menu (print, reply, ...) when this window has focus.
  api.onMenu((cmd) => action(cmd));
  // Link check: real target of the link under the mouse (render.js).
  api.onLinkHover((url) => MailRender.showLinkStatus($('#link-status'), url, t, $('#msg-attachments')));
  document.addEventListener('keydown', (e) => {
    if ($('#picker').open || document.getElementById('confirm-removal')?.open) return;
    if (e.key === 'Escape') window.close();
    if (e.key === 'Delete') action('delete');
  });

  if (ref.accountId === FILE_ACCOUNT) {
    message = await guard(() => api.get(ref.accountId, '', ref.uid));
  } else {
    message = await api.get(ref.accountId, ref.folder, ref.uid).catch(() => null);
    // The message left its folder (moved, deleted): show the file instead.
    if (!message && fileToken) {
      Object.assign(ref, { accountId: FILE_ACCOUNT, folder: '', uid: fileToken });
      message = await guard(() => api.get(ref.accountId, '', ref.uid));
    } else if (!message) {
      message = await guard(() => api.get(ref.accountId, ref.folder, ref.uid));
    }
  }
  if (!message) { $('#reader-empty').textContent = t('messageGone'); return; }
  if (ref.accountId === FILE_ACCOUNT) {
    // A file: it can be read, printed and saved, but it belongs to no
    // account, so it cannot be answered, moved or deleted from here.
    document.querySelectorAll('.toolbar [data-act]').forEach((b) => {
      if (!['print', 'savePdf'].includes(b.dataset.act)) b.classList.add('hidden');
    });
    $('#file-note').classList.remove('hidden');
    remoteAllowed = Notices.remoteAllowedFor(message, settings);
    render();
    return;
  }
  // External content: allowed for all messages, or for this sender.
  remoteAllowed = Notices.remoteAllowedFor(message, settings);
  render();
  // Spam or Not spam, depending on the folder (cached folder list first).
  const folders = await api.cachedFolders(ref.accountId).catch(() => null) || await api.folders(ref.accountId).catch(() => []);
  inJunk = folders.find((f) => f.role === 'junk')?.path === ref.folder;
  const trash = folders.find((f) => f.role === 'trash');
  deletesForever = folders.length > 0 && (!trash || trash.path === ref.folder);
  $(`[data-act="${inJunk ? 'notJunk' : 'junk'}"]`).classList.remove('hidden');
}

init();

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

/** Load the message again (after a key was marked as verified). */
async function reopenCurrentMessage() {
  const again = await api.get(ref.accountId, ref.folder, ref.uid, { markSeen: false }).catch(() => null);
  if (again) { message = again; render(); }
}
