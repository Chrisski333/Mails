'use strict';
/**
 * Masked e-mail addresses of Fastmail (point 16 of the suggestions): a
 * disposable address per shop or website, created with one click through
 * JMAP (see src-tauri/src/backends/jmap.rs). Mail to it arrives in the normal
 * inbox; when the shop starts sending spam, the address is switched off
 * or deleted - the real address was never given away.
 *
 *  - Account context menu → "Masked addresses…": list (copy, switch
 *    off/on, delete) and "New address" for registering on a website (the
 *    new address is copied to the clipboard).
 *  - Composer: the mask button next to "From" creates a new address for
 *    the recipient's domain and sends the message from it (the address
 *    becomes a sender identity of the account, so replies to it are later
 *    sent from it as well).
 *
 * Loaded before app.js; shares its globals (state, api, t, esc, $, guard,
 * toast, icon, accountLabel, errorText, fmtLong).
 */

/** Accounts that may offer masked addresses (JMAP; the server decides). */
const maskedPossible = (acc) => acc?.protocol === 'jmap';

/** Open the list of masked addresses of an account. */
async function openMaskedDialog(acc) {
  const dlg = $('#modal');
  dlg.dataset.kind = 'masked';
  dlg.innerHTML = `<div class="modal-head">${icon('mask')} ${esc(t('maskedOf', { name: accountLabel(acc) }))}</div>
    <div class="modal-body masked">
      <p class="hint">${esc(t('maskedHint'))}</p>
      <div class="masked-new">
        <label class="field">${esc(t('maskedForDomain'))} <input name="forDomain" placeholder="https://shop.example"></label>
        <label class="field">${esc(t('maskedDescription'))} <input name="description" placeholder="${esc(t('maskedDescriptionPh'))}"></label>
        <button id="mk-create" class="primary">${icon('add')}<span>${esc(t('maskedCreate'))}</span></button>
      </div>
      <div id="mk-list"><p class="hint">${esc(t('loading'))}</p></div>
    </div>
    <div class="modal-foot"><span class="spacer"></span><button id="mk-close">${esc(t('close'))}</button></div>`;
  dlg.onclose = () => { delete dlg.dataset.kind; dlg.onclose = null; };
  $('#mk-close', dlg).onclick = () => dlg.close();
  dlg.showModal();

  const list = $('#mk-list', dlg);
  const show = (items) => {
    if (!items.length) { list.innerHTML = `<p class="hint">${esc(t('maskedNone'))}</p>`; return; }
    list.innerHTML = `<table class="masked-table"><tbody>${items.map((x) => `
      <tr data-id="${esc(x.id)}" class="${x.state === 'disabled' ? 'muted' : ''}">
        <td><strong>${esc(x.email)}</strong><br><small class="muted">${esc([x.forDomain, x.description].filter(Boolean).join(' – ') || t('maskedNoPurpose'))}</small></td>
        <td class="muted"><small>${esc(x.state === 'disabled' ? t('maskedDisabled') : x.state === 'pending' ? t('maskedPending') : t('maskedEnabled'))}${x.lastMessageAt ? `<br>${esc(t('maskedLast', { time: fmtLong(x.lastMessageAt) }))}` : ''}</small></td>
        <td class="acts">
          <button class="icon-btn" data-act="copy" title="${esc(t('maskedCopy'))}">${icon('duplicate')}</button>
          <button class="icon-btn" data-act="toggle" title="${esc(t(x.state === 'disabled' ? 'maskedEnable' : 'maskedDisable'))}">${icon(x.state === 'disabled' ? 'play' : 'block')}</button>
          <button class="icon-btn danger" data-act="delete" title="${esc(t('delete'))}">${icon('trash')}</button></td></tr>`).join('')}</tbody></table>`;
    list.querySelectorAll('tr[data-id]').forEach((tr) => {
      const x = items.find((i) => i.id === tr.dataset.id);
      $('[data-act="copy"]', tr).onclick = () => copyMasked(x.email);
      $('[data-act="toggle"]', tr).onclick = async () => {
        const next = x.state === 'disabled' ? 'enabled' : 'disabled';
        if (await guard(() => api.maskedSetState(acc.id, x.id, next))) { x.state = next; show(items); }
      };
      $('[data-act="delete"]', tr).onclick = async () => {
        if (!confirm(t('maskedDeleteConfirm', { email: x.email }))) return;
        if (await guard(() => api.maskedSetState(acc.id, x.id, 'deleted', x.email))) {
          items.splice(items.indexOf(x), 1);
          show(items);
          state.accounts = await guard(api.listAccounts) || state.accounts;
        }
      };
    });
  };
  let items = [];
  try {
    items = await api.maskedList(acc.id);
    if (dlg.open) show(items);
  } catch (err) {
    if (dlg.open) list.innerHTML = `<p class="error-text">${esc(errorText(err))}</p>`;
    $('#mk-create', dlg).disabled = err.code === 'MASKED_UNSUPPORTED';
  }
  $('#mk-create', dlg).onclick = async () => {
    const btn = $('#mk-create', dlg);
    btn.disabled = true;
    const info = { forDomain: $('[name="forDomain"]', dlg).value.trim(), description: $('[name="description"]', dlg).value.trim() };
    const made = await guard(() => api.maskedCreate(acc.id, info));
    btn.disabled = false;
    if (!made) return;
    items.unshift(made);
    show(items);
    $('[name="forDomain"]', dlg).value = '';
    $('[name="description"]', dlg).value = '';
    copyMasked(made.email);
  };
}

/** Copy an address to the clipboard and say so. */
async function copyMasked(email) {
  if (await guard(() => api.copyText(email))) toast(t('maskedCopied', { email }));
}

/**
 * Composer: a new masked address for this message, as sender. `forDomain`
 * is the website of the first recipient's domain (Fastmail shows it next
 * to the address), the description the subject.
 * @returns {Promise<{email: string, identity: string} | null>}
 */
async function createMaskedSender(accountId, firstRecipient, subject) {
  const domain = String(firstRecipient || '').split('@')[1]?.replace(/[>\s].*$/, '').toLowerCase() || '';
  const made = await guard(() => api.maskedCreate(accountId, { forDomain: domain ? `https://${domain}` : '', description: subject || '' }, { asIdentity: true }));
  if (!made) return null;
  state.accounts = await guard(api.listAccounts) || state.accounts;
  toast(t('maskedSenderCreated', { email: made.email }));
  return made;
}
