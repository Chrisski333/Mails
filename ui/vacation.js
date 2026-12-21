'use strict';
/**
 * Out-of-office reply of an account (user interface, point 22 of the
 * feature list). The reply is stored on the mail server by the main
 * process (src-tauri/src/vacation.rs): as Gmail vacation responder, as
 * automatic replies of Outlook.com / Microsoft 365, or as Sieve rule on
 * other IMAP and POP3 servers. It is sent while Mails is not running.
 *
 * Loaded before app.js; shares its globals (state, api, t, esc, $, guard,
 * toast, icon, accountLabel, ...).
 */

/** Hints below the form, by the way the reply is stored. */
const VACATION_HINTS = { google: 'vacationHintGoogle', microsoft: 'vacationHintMicrosoft', jmap: 'vacationHintJmap', sieve: 'vacationHintSieve' };

/** Open the dialog for an account (from its context menu). */
async function openVacationDialog(acc) {
  const dlg = $('#modal');
  dlg.innerHTML = `<div class="modal-head">${icon('away')} ${esc(t('vacationOf', { name: accountLabel(acc) }))}</div>
    <div class="modal-body vacation"><p class="hint">${esc(t('vacationLoading'))}</p></div>
    <div class="modal-foot"><span class="spacer"></span><button id="v-cancel">${esc(t('cancel'))}</button></div>`;
  $('#v-cancel', dlg).onclick = () => dlg.close();
  dlg.showModal();
  let server = acc.sieve?.host ? { host: acc.sieve.host, port: acc.sieve.port } : null;
  // Read the current reply; a Sieve server that cannot be reached still
  // shows the form, with the server fields to correct it.
  const load = async () => {
    try {
      return { data: await api.getVacation(acc.id, server) };
    } catch (err) {
      return { error: err };
    }
  };
  let { data, error } = await load();
  if (!dlg.open) return;
  if (error?.code === 'VACATION_UNSUPPORTED') {
    $('.modal-body', dlg).innerHTML = `<p>${esc(t(acc.provider === 'icloud' ? 'vacationIcloud' : 'vacationUnsupported'))}</p>`;
    return;
  }
  if (error && !/^SIEVE_/.test(error.code || '')) {
    $('.modal-body', dlg).innerHTML = `<p class="error-text">${esc(errorText(error))}</p>`;
    return;
  }
  const form = data || { method: 'sieve', server: { host: acc.sieve?.host || acc.incoming?.host || '', port: acc.sieve?.port || 4190 }, enabled: false, start: '', end: '', subject: '', message: '' };
  const sieveMode = form.method === 'sieve';
  dlg.innerHTML = `<div class="modal-head">${icon('away')} ${esc(t('vacationOf', { name: accountLabel(acc) }))}</div>
    <div class="modal-body vacation">
      ${error ? `<p class="error-text">${esc(errorText(error))}</p>` : ''}
      <label class="check"><input type="checkbox" name="enabled" ${form.enabled ? 'checked' : ''}> ${esc(t('vacationEnabled'))}</label>
      <div class="vacation-dates">
        <label class="field">${esc(t('vacationFrom'))} <input type="date" name="start" value="${esc(form.start)}"></label>
        <label class="field">${esc(t('vacationUntil'))} <input type="date" name="end" value="${esc(form.end)}"></label>
      </div>
      <p class="hint">${esc(t('vacationDatesHint'))}</p>
      ${form.method === 'microsoft' ? '' : `<label class="field">${esc(t('subject'))} <input name="subject" value="${esc(form.subject)}" placeholder="${esc(t('vacationSubjectPh'))}"></label>`}
      <label class="vacation-text">${esc(t('vacationText'))}<textarea name="message" rows="8" placeholder="${esc(t('vacationTextPh'))}">${esc(form.message)}</textarea></label>
      ${sieveMode ? `<details ${error ? 'open' : ''}><summary>${esc(t('vacationServer'))}</summary>
        <div class="vacation-server"><label class="field">${esc(t('serverHost'))} <input name="host" value="${esc(form.server?.host || '')}"></label>
        <label class="field">${esc(t('port'))} <input name="port" type="number" min="1" max="65535" value="${esc(form.server?.port || 4190)}"></label>
        <button id="v-retry">${esc(t('vacationConnect'))}</button></div></details>` : ''}
      <p class="hint">${esc(t(VACATION_HINTS[form.method] || 'vacationHintSieve'))}</p>
    </div>
    <div class="modal-foot"><span class="spacer"></span><button id="v-cancel">${esc(t('cancel'))}</button>
      <button id="v-save" class="primary">${esc(t('save'))}</button></div>`;
  const f = (n) => $(`[name="${n}"]`, dlg);
  const serverOf = () => (sieveMode ? { host: f('host').value.trim(), port: Number(f('port').value) || 4190 } : null);
  $('#v-cancel', dlg).onclick = () => dlg.close();
  $('#v-retry', dlg)?.addEventListener('click', async () => {
    server = serverOf();
    dlg.close();
    // Reopen with the other server (it is stored when saving works).
    openVacationDialogWith(acc, server);
  });
  $('#v-save', dlg).onclick = async () => {
    const btn = $('#v-save', dlg);
    btn.disabled = true;
    const value = {
      enabled: f('enabled').checked,
      start: f('start').value,
      end: f('end').value,
      subject: f('subject')?.value || '',
      message: f('message').value
    };
    const ok = await guard(() => api.setVacation(acc.id, value, serverOf()));
    btn.disabled = false;
    if (!ok) return;
    dlg.close();
    toast(t(value.enabled ? 'vacationOn' : 'vacationOff'));
    // A new Sieve server is part of the account now.
    if (sieveMode) state.accounts = await guard(api.listAccounts) || state.accounts;
  };
}

/** The dialog again, with another Sieve server than the stored one. */
function openVacationDialogWith(acc, server) {
  openVacationDialog({ ...acc, sieve: server });
}
