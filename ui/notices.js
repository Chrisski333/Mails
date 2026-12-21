/**
 * Mails - warnings and hideable notes, shared by the main window
 * (app.js) and the message window (message.js).
 *
 *  - confirmRemoval(): the warning before messages are moved to the trash
 *    or deleted permanently (also "Empty trash"). It has a "Don't ask
 *    again" check box, off by default, which switches off only the kind of
 *    warning it is shown for (settings confirmTrash / confirmDelete; both
 *    can be switched on again in the settings).
 *  - Notes above a message (newsletter, blocked external content) can be
 *    closed with an X: that hides the note for this message until Mails
 *    is restarted. The list of closed notes is kept in the core, so
 *    it is shared by all windows and forgotten when the program ends.
 *  - remoteAllowedFor(): external content is loaded automatically when it
 *    is allowed in general or the sender is on the "always load" list.
 *  - dropdown(): the small menu under the arrow of a split button.
 *
 * Classic script: it uses the globals of the window it runs in
 * (`api`, `t`, `esc`, `$`), which both windows define.
 */
/* global api, t, esc */
'use strict';

// eslint-disable-next-line no-unused-vars
const Notices = (() => {
  /** Notes closed in this program run: '<kind>:<message key>'. */
  let hidden = new Set();

  /** Fetch the notes closed in other windows (call once at start). */
  async function load() {
    try { hidden = new Set(await api.hiddenNotes()); } catch { hidden = new Set(); }
  }

  /**
   * Key of a message for "hide this note": its Message-ID when it has one
   * (the same message in another folder or window), else its place.
   */
  function messageKey(m, ref) {
    return String(m?.messageId || `${ref.accountId}|${ref.folder}|${ref.uid}`).slice(0, 1000);
  }

  const isHidden = (kind, key) => hidden.has(`${kind}:${key}`);

  /** Close a note for this message until the program restarts. */
  function hide(kind, key) {
    hidden.add(`${kind}:${key}`);
    api.hideNote(`${kind}:${key}`).catch(() => {});
  }

  /** Lower-case address of the (first) sender, '' when there is none. */
  const senderOf = (m) => String(m?.from?.[0]?.address || '').trim().toLowerCase();

  /**
   * Load external content of this message automatically? Yes when it is
   * allowed for all messages, or for this sender ("always load").
   */
  function remoteAllowedFor(m, settings) {
    if (settings?.loadRemoteImages) return true;
    const from = senderOf(m);
    return !!from && (settings?.remoteSenders || []).includes(from);
  }

  /**
   * Is the newsletter note shown for this message? Not when the note is
   * switched off, the message cannot be unsubscribed from, was already
   * unsubscribed from, the note was closed for this message (until
   * restart) or hidden for the whole newsletter (for good).
   */
  function newsletterShown(m, ref, settings) {
    if (!m?.unsubscribe || m.unsubscribed) return false;
    if (settings?.newsletterNote === false) return false;
    if (m.listKey && (settings?.hiddenLists || []).includes(m.listKey)) return false;
    return !isHidden('newsletter', messageKey(m, ref));
  }

  /**
   * Ask before messages leave for the trash ('trash') or are deleted for
   * good ('delete'). Resolves to true when the user confirms (or the
   * warning is switched off). With "Don't ask again" ticked and confirmed,
   * that one kind of warning is switched off and `onSettings` receives
   * the saved settings.
   * @param {'trash'|'delete'} kind
   * @param {{settings: object, text: string, okLabel?: string, onSettings?: Function}} o
   */
  function confirmRemoval(kind, o) {
    const key = kind === 'trash' ? 'confirmTrash' : 'confirmDelete';
    if (o.settings?.[key] === false) return Promise.resolve(true);
    return new Promise((resolve) => {
      // A dialog of its own, so it can be shown on top of the others and
      // in the message window as well.
      let dlg = document.getElementById('confirm-removal');
      if (!dlg) {
        dlg = document.createElement('dialog');
        dlg.id = 'confirm-removal';
        document.body.appendChild(dlg);
      }
      const danger = kind === 'delete';
      dlg.className = danger ? 'confirm-dialog danger' : 'confirm-dialog';
      dlg.innerHTML = `<form method="dialog">
        <div class="modal-head">${esc(t(danger ? 'confirmDeleteTitle' : 'confirmTrashTitle'))}</div>
        <div class="modal-body">
          <p class="confirm-text">${esc(o.text)}</p>
          ${danger ? `<p class="confirm-warn">${esc(t('cannotUndo'))}</p>` : ''}
          <label class="check"><input type="checkbox" name="dontAsk"> ${esc(t('dontAskAgain'))}</label>
        </div>
        <div class="modal-foot">
          <button type="button" class="c-cancel">${esc(t('cancel'))}</button>
          <button type="submit" class="c-ok ${danger ? 'danger-btn' : 'primary'}">${esc(o.okLabel || t(danger ? 'deleteForever' : 'moveToTrash'))}</button>
        </div></form>`;
      let ok = false;
      dlg.querySelector('form').onsubmit = () => { ok = true; };
      dlg.querySelector('.c-cancel').onclick = () => dlg.close();
      dlg.onclose = async () => {
        if (ok && dlg.querySelector('[name="dontAsk"]').checked) {
          try {
            const saved = await api.saveSettings({ [key]: false });
            if (saved && o.onSettings) o.onSettings(saved);
          } catch { /* the warning simply stays on */ }
        }
        resolve(ok);
      };
      dlg.showModal();
      // Moving to the trash can be undone: Enter confirms. Deleting for
      // good cannot: the focus starts on "Cancel".
      dlg.querySelector(danger ? '.c-cancel' : '.c-ok').focus();
    });
  }

  /**
   * Small menu under a button (the arrow of "Load images"). Closes on a
   * click anywhere, Escape, or when an entry was chosen.
   * @param {HTMLElement} anchor
   * @param {Array<{label:string, action:Function}>} items
   */
  function dropdown(anchor, items) {
    document.getElementById('note-dropdown')?.remove();
    const menu = document.createElement('div');
    menu.id = 'note-dropdown';
    menu.setAttribute('role', 'menu');
    for (const it of items) {
      const b = document.createElement('button');
      b.type = 'button';
      b.setAttribute('role', 'menuitem');
      b.textContent = it.label;
      b.onclick = (e) => { e.stopPropagation(); close(); it.action(); };
      menu.appendChild(b);
    }
    document.body.appendChild(menu);
    const r = anchor.getBoundingClientRect();
    // Below the button, right edges aligned, but never outside the window.
    const width = menu.offsetWidth;
    menu.style.top = `${Math.round(r.bottom + 4)}px`;
    menu.style.left = `${Math.max(4, Math.min(window.innerWidth - width - 4, Math.round(r.right - width)))}px`;
    menu.querySelector('button')?.focus();
    function close() {
      menu.remove();
      document.removeEventListener('mousedown', outside, true);
      document.removeEventListener('keydown', onKey, true);
    }
    function outside(e) { if (!menu.contains(e.target)) close(); }
    function onKey(e) { if (e.key === 'Escape') { e.stopPropagation(); close(); } }
    // Registered after this click has ended, so it does not close at once.
    setTimeout(() => {
      document.addEventListener('mousedown', outside, true);
      document.addEventListener('keydown', onKey, true);
    });
  }

  return { load, messageKey, isHidden, hide, senderOf, remoteAllowedFor, newsletterShown, confirmRemoval, dropdown };
})();
