'use strict';
/**
 * Start window of the portable mode (see src-tauri/src/portable.rs and
 * portable-window.js). Three forms in one page:
 *
 *  - create: first start - choose a master password (twice), or tick "no
 *    master password"; optionally take over an installed Mails;
 *  - unlock: every further start - enter the password;
 *  - forget: after "Forgot password?" - choose a new password, the stored
 *    passwords and tokens are removed.
 */
(async () => {
  const $ = (id) => document.getElementById(id);
  const st = await window.portableStart.state();
  if (!st) return;
  const t = window.I18N.translator(st.language);
  document.documentElement.lang = st.language;
  let mode = st.needs === 'create' ? 'create' : 'unlock';

  const show = (id, on) => $(id).classList.toggle('hidden', !on);
  const error = (text) => { $('ps-error').textContent = text || ''; show('ps-error', !!text); };

  function render() {
    const choosing = mode !== 'unlock';
    $('ps-title').textContent = t(mode === 'unlock' ? 'portableUnlockTitle' : mode === 'forget' ? 'portableForgetTitle' : 'portableCreateTitle');
    $('ps-intro').textContent = t(mode === 'unlock' ? 'portableUnlockText' : mode === 'forget' ? 'portableForgetText' : 'portableCreateText');
    $('ps-pw-label').textContent = t(choosing ? 'portableNewPassword' : 'portablePassword');
    $('ps-pw2-label').textContent = t('portableRepeat');
    $('ps-none-label').textContent = t('portableNoPassword');
    $('ps-take-label').textContent = t('portableTakeOver');
    $('ps-forget').textContent = t('portableForgot');
    $('ps-ok').textContent = t(mode === 'unlock' ? 'portableUnlock' : 'portableStart');
    $('ps-dir').textContent = t('portableDataIn', { dir: st.dir || '' });
    show('ps-pw2-row', choosing && !$('ps-none').checked);
    show('ps-pw-row', !(choosing && $('ps-none').checked));
    show('ps-none-row', choosing);
    show('ps-take-row', mode === 'create' && st.installed);
    show('ps-forget', mode === 'unlock');
    error('');
    $('ps-pw').focus();
  }

  $('ps-none').onchange = () => {
    render();
    if ($('ps-none').checked) error(t('portableNoPasswordWarn'));
  };
  $('ps-forget').onclick = () => {
    if (!confirm(t('portableForgetConfirm'))) return;
    mode = 'forget';
    $('ps-pw').value = '';
    render();
  };
  $('ps-form').onsubmit = async (e) => {
    e.preventDefault();
    const none = mode !== 'unlock' && $('ps-none').checked;
    const password = none ? '' : $('ps-pw').value;
    if (!none) {
      if (!password) { error(t('portableEmpty')); return; }
      if (mode !== 'unlock' && password !== $('ps-pw2').value) { error(t('portableMismatch')); return; }
      if (mode !== 'unlock' && password.length < 8) { error(t('portableShort')); return; }
    }
    $('ps-ok').disabled = true;
    const res = await window.portableStart.submit({ mode, password, takeOver: $('ps-take').checked });
    $('ps-ok').disabled = false;
    if (res?.ok) return; // the window closes itself
    error(res?.error === 'wrong' ? t('portableWrong') : `${t('portableFailed')} ${res?.detail || ''}`);
    $('ps-pw').select();
  };
  render();
})();
