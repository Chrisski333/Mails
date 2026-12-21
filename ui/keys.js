'use strict';
/**
 * Encryption and signatures in the windows (point 19):
 *  - renderSecurity():       the line below the sender in the reading pane
 *                            ("Encrypted", "Signed by …", errors, attached keys)
 *  - showSignatureDetails(): fingerprint, issuer, "mark as verified"
 *  - openEncryptionDialog(): own keys per account (create, import, export,
 *                            backup, delete), preferences, and the keys of
 *                            other people
 *  - renderContactKeys():    the keys of a contact in the address book
 *
 * Loaded by the main window and the message windows before app.js /
 * message.js; uses their globals ($, t, esc, icon, guard, toast, api) only
 * when called. Keys never reach this window: only descriptions
 * (fingerprints, addresses, dates) come from the core.
 */

/** "OpenPGP" / "S/MIME" */
const KEY_TYPE_NAMES = { pgp: 'OpenPGP', smime: 'S/MIME' };

/** Readable date (or ''). */
function keyDate(iso) {
  return iso ? new Date(iso).toLocaleDateString(document.documentElement.lang || undefined) : '';
}

/**
 * The security line of the reading pane.
 * @param {object} m the message (getMessage)
 * @param {{accountId, folder, uid}} ref where it is (to import an attached key)
 */
function renderSecurity(m, ref) {
  const box = $('#msg-security');
  if (!box) return;
  const info = MailRender.securityInfo(m, t);
  box.innerHTML = '';
  if (info.chips.length) {
    const row = document.createElement('div');
    row.className = 'sec-chips';
    for (const c of info.chips) {
      const chip = document.createElement('button');
      chip.type = 'button';
      chip.className = `sec-chip ${c.cls}`;
      chip.title = c.title || '';
      chip.innerHTML = `${icon(c.icon)}<span></span>`;
      chip.querySelector('span').textContent = c.text;
      if (c.signature) chip.onclick = () => showSignatureDetails(c.signature, () => reloadCurrentMessage());
      else chip.tabIndex = -1;
      row.append(chip);
    }
    box.append(row);
  }
  if (info.error) {
    const err = document.createElement('div');
    err.className = 'sec-error';
    err.setAttribute('role', 'alert');
    err.innerHTML = `${icon('lock')}<span></span>`;
    err.querySelector('span').textContent = info.error;
    // The main window can open the key dialog (to import the right key).
    if (!document.body.classList.contains('message-window')) {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'link';
      b.textContent = t('encryptionKeys');
      b.onclick = () => openEncryptionDialog(ref.accountId);
      err.append(b);
    }
    box.append(err);
  }
  // Public keys attached to the message: offer to take them over.
  for (const k of (m.keys || []).filter((x) => !x.known)) {
    const line = document.createElement('div');
    line.className = 'sec-key';
    line.innerHTML = `${icon('key')}<span></span>`;
    line.querySelector('span').textContent = t('keyAttached', { who: k.emails.join(', ') || k.label, fp: MailRender.formatFingerprint(k.fingerprint) });
    const b = document.createElement('button');
    b.type = 'button';
    b.textContent = t('keyImport');
    b.onclick = () => guard(async () => {
      const res = await api.cryptoImportAttachmentKey(ref.accountId, ref.folder, ref.uid, k.index);
      if (!res) return;
      toast(t('keyImported', { who: [...new Set(res.map((r) => r.email))].join(', ') }));
      line.remove();
      box.classList.toggle('hidden', !box.children.length);
    });
    line.append(b);
    box.append(line);
  }
  box.classList.toggle('hidden', !box.children.length);
}

/** Show the open message again (after a key was marked as verified). */
function reloadCurrentMessage() {
  if (typeof reopenCurrentMessage === 'function') reopenCurrentMessage();
}

/**
 * Details of a signature: who, fingerprint, issuer, time - and for a key
 * that is not verified yet "I compared the fingerprint" (marks it verified).
 * @param {object} g signature description (mailcrypt.js)
 * @param {Function} [after] called after the key was marked
 */
function showSignatureDetails(g, after) {
  const dlg = $('#picker');
  const row = (label, value, cls = '') => (value ? `<div class="kd-row"><span class="muted">${esc(label)}</span><span class="${cls}">${esc(value)}</span></div>` : '');
  const status = g.status === 'good' ? t(g.verified ? 'sigStatusVerified' : 'sigStatusGood')
    : g.status === 'bad' ? t(g.reason === 'revoked' ? 'secCertRevokedTip' : 'secSignatureBad') : t('sigStatusUnknown');
  // S/MIME: was the certificate checked against its authority's
  // revocation information (OCSP / list)?
  const revocationKeys = { good: 'revocationGood', revoked: 'revocationRevoked', unknown: 'revocationUnknown', off: 'revocationOff' };
  const revocation = g.type === 'smime' && g.revocation && revocationKeys[g.revocation]
    ? t(revocationKeys[g.revocation], { date: g.revokedAt ? new Date(g.revokedAt).toLocaleDateString(document.documentElement.lang || undefined) : '?' })
    : '';
  // Only keys of others that were checked mathematically can be marked.
  const canMark = g.status === 'good' && !g.own && g.emails?.length && !(g.type === 'smime' && g.trusted);
  dlg.innerHTML = `<div class="modal-head">${icon('seal')} ${esc(t('signatureDetails'))}</div>
    <div class="modal-body key-details">
      ${row(t('sigStatus'), status)}
      ${row(t('sigType'), KEY_TYPE_NAMES[g.type] || '')}
      ${row(t('sigSigner'), [g.label, ...(g.emails || [])].filter((v, i, a) => v && a.indexOf(v) === i).join(' · '))}
      ${row(t('sigFingerprint'), g.fingerprint ? MailRender.formatFingerprint(g.fingerprint) : (g.keyId ? String(g.keyId).toUpperCase() : ''), 'mono')}
      ${row(t('sigIssuer'), g.issuer || '')}
      ${row(t('sigRevocation'), revocation, g.revocation === 'revoked' ? 'bad-text' : '')}
      ${row(t('sigTime'), g.signedAt ? new Date(g.signedAt).toLocaleString(document.documentElement.lang || undefined) : '')}
      ${g.status === 'unknown' ? `<p class="hint">${esc(t('secUnknownKeyTip'))}</p>` : ''}
      ${canMark ? `<label class="check"><input type="checkbox" id="kd-verified" ${g.verified ? 'checked' : ''}> ${esc(t(g.type === 'smime' ? 'sigMarkTrusted' : 'sigMarkVerified'))}</label>
        <p class="hint">${esc(t('sigVerifyHint'))}</p>` : ''}
    </div>
    <div class="modal-foot"><span class="spacer"></span><button id="kd-close" class="primary">${esc(t('close'))}</button></div>`;
  const box = $('#kd-verified', dlg);
  if (box) {
    box.onchange = () => guard(async () => {
      for (const email of g.emails) await api.cryptoVerifyPeer(email, g.type, box.checked);
      if (after) after();
    });
  }
  $('#kd-close', dlg).onclick = () => dlg.close();
  dlg.onclose = () => { dlg.onclose = null; dlg.innerHTML = ''; };
  dlg.showModal();
}

/**
 * The keys of a contact in the address book (below its addresses).
 * @param {HTMLElement} box the section to fill
 * @param {string[]} emails the contact's addresses
 */
async function renderContactKeys(box, emails) {
  const list = await api.cryptoPeers(emails).catch(() => null) || [];
  if (!box.isConnected) return;
  const rows = [];
  for (const p of list) {
    for (const type of ['pgp', 'smime']) {
      const k = p[type];
      if (!k) continue;
      rows.push(`<li><span class="key-type ${type}">${esc(KEY_TYPE_NAMES[type])}</span>
        <span class="mono" title="${esc(p.email)}">${esc(MailRender.formatFingerprint(k.fingerprint).slice(-19))}</span>
        <span class="muted">${esc(k.verified ? t('keyVerified') : t(`keySource_${k.source}`))}${k.expires ? ` · ${esc(t('keyExpires', { date: keyDate(k.expires) }))}` : ''}</span></li>`);
    }
  }
  $('.ab-keys-list', box).innerHTML = rows.length ? rows.join('') : `<li class="muted">${esc(t('noKeysForContact'))}</li>`;
  $('.ab-keys-manage', box).onclick = () => openEncryptionDialog(null, { tab: 'peers', filter: emails[0] || '' });
}

/* ------------------------------------------------------------------ */
/* The "Encryption" dialog                                             */
/* ------------------------------------------------------------------ */

/**
 * Own keys, preferences and the keys of others.
 * @param {string|null} accountId account shown first
 * @param {{tab?:'own'|'peers', filter?:string}} [opts]
 */
async function openEncryptionDialog(accountId = null, opts = {}) {
  if (!state.accounts.length) { toast(t('addAccountFirst'), true); return; }
  const dlg = $('#picker');
  if (dlg.open) dlg.close();
  let acc = accountId && state.accounts.some((a) => a.id === accountId) ? accountId : (state.current?.accountId || state.accounts[0].id);
  let tab = opts.tab || 'own';
  let filter = opts.filter || '';
  dlg.classList.add('keys-dialog');
  dlg.innerHTML = `<div class="modal-head">${icon('key')} ${esc(t('encryptionKeys'))}</div>
    <div class="tabs" role="tablist">
      <button role="tab" data-tab="own">${esc(t('ownKeys'))}</button>
      <button role="tab" data-tab="peers">${esc(t('peerKeys'))}</button>
      <button role="tab" data-tab="cas">${esc(t('authorities'))}</button>
    </div>
    <div class="modal-body keys-body"></div>
    <div class="modal-foot"><span id="k-status" class="hint"></span><span class="spacer"></span><button id="k-close" class="primary">${esc(t('close'))}</button></div>`;
  const body = $('.keys-body', dlg);
  const status = (text) => { $('#k-status', dlg).textContent = text || ''; };
  $('#k-close', dlg).onclick = () => dlg.close();
  dlg.onclose = () => { dlg.onclose = null; dlg.classList.remove('keys-dialog'); dlg.innerHTML = ''; };
  dlg.querySelectorAll('[data-tab]').forEach((b) => { b.onclick = () => { tab = b.dataset.tab; show(); }; });

  /** Tab "Own keys" for the chosen account. */
  const showOwn = async () => {
    const o = await guard(() => api.cryptoOverview(acc));
    if (!o || tab !== 'own') return;
    body.innerHTML = `
      <label class="field">${esc(t('account'))} <select id="k-account">${state.accounts.map((a) =>
        `<option value="${esc(a.id)}" ${a.id === acc ? 'selected' : ''}>${esc(accountLabel(a))}</option>`).join('')}</select></label>
      ${o.encryptionAvailable ? '' : `<p class="warn-note">${icon('warning')}<span>${esc(t('keysNoKeychain'))}</span></p>`}
      <ul class="key-list">${o.own.length ? o.own.map((k) => `
        <li data-id="${esc(k.id)}">
          <div class="key-main"><span class="key-type ${esc(k.type)}">${esc(KEY_TYPE_NAMES[k.type])}</span>
            <strong>${esc(k.label || k.emails.join(', '))}</strong>${k.active ? ` <span class="pill">${esc(t('keyActive'))}</span>` : ''}</div>
          <div class="mono">${esc(MailRender.formatFingerprint(k.fingerprint))}</div>
          <div class="muted">${esc([k.algorithm, k.emails.join(', '), t('keyCreated', { date: keyDate(k.created) }),
            k.expires ? t('keyExpires', { date: keyDate(k.expires) }) : ''].filter(Boolean).join(' · '))}</div>
          <div class="row">
            <button data-act="public">${icon('export')}<span>${esc(t('exportPublicKey'))}</span></button>
            <button data-act="secret">${icon('backup')}<span>${esc(t('backupSecretKey'))}</span></button>
            <button data-act="remove" class="danger icon-btn" title="${esc(t('delete'))}">${icon('trash')}</button>
          </div>
          <div class="inline-form hidden" data-form="secret">
            <input type="password" autocomplete="new-password" placeholder="${esc(t('backupPassphrase'))}" data-pass="1">
            <input type="password" autocomplete="new-password" placeholder="${esc(t('backupPassphraseRepeat'))}" data-pass="2">
            <button class="primary" data-act="secret-go">${esc(t('save'))}</button>
            <p class="hint">${esc(t('backupHint'))}</p>
          </div>
        </li>`).join('') : `<li class="muted">${esc(t('noOwnKeys'))}</li>`}</ul>
      <div class="row wrap">
        <button id="k-generate">${icon('key')}<span>${esc(t('generatePgpKey'))}</span></button>
        <button id="k-import-own">${icon('import')}<span>${esc(t('importOwnKey'))}</span></button>
      </div>
      <div class="inline-form hidden" id="k-pass-row">
        <span id="k-pass-label"></span>
        <input type="password" id="k-pass" autocomplete="off">
        <button class="primary" id="k-pass-go">${esc(t('importAction'))}</button>
      </div>
      <p class="hint">${esc(t('ownKeysHint'))}</p>
      <fieldset><legend>${esc(t('cryptoDefaults'))}</legend>
        <label class="check"><input type="checkbox" id="k-sign" ${o.prefs.sign ? 'checked' : ''}> ${esc(t('cryptoSignDefault'))}</label>
        <label class="field">${esc(t('cryptoEncryptDefault'))} <select id="k-encrypt">
          ${['auto', 'always', 'never'].map((v) => `<option value="${v}" ${o.prefs.encrypt === v ? 'selected' : ''}>${esc(t(`cryptoEncrypt_${v}`))}</option>`).join('')}</select></label>
        <label class="field">${esc(t('cryptoMethod'))} <select id="k-method">
          <option value="pgp" ${o.prefs.method === 'pgp' ? 'selected' : ''}>OpenPGP</option>
          <option value="smime" ${o.prefs.method === 'smime' ? 'selected' : ''}>S/MIME</option></select></label>
      </fieldset>`;
    $('#k-account', body).onchange = (e) => { acc = e.target.value; showOwn(); };
    const savePrefs = () => guard(() => api.cryptoSetPrefs(acc, {
      sign: $('#k-sign', body).checked, encrypt: $('#k-encrypt', body).value, method: $('#k-method', body).value
    }));
    ['#k-sign', '#k-encrypt', '#k-method'].forEach((s) => { $(s, body).onchange = savePrefs; });
    $('#k-generate', body).onclick = () => guard(async () => {
      status(t('generatingKey'));
      const k = await api.cryptoGenerate(acc).finally(() => status(''));
      if (k) { toast(t('keyGenerated', { fp: MailRender.formatFingerprint(k.fingerprint).slice(-19) })); showOwn(); }
    });
    // Import: OpenPGP secret key or S/MIME .p12; a password is asked only when needed.
    let picked = null;
    const tryImport = async (password) => {
      let res = null;
      try {
        res = await api.cryptoImportOwn(acc, picked.token, password);
      } catch (err) {
        if (['PGP_PASSPHRASE', 'SMIME_PASSWORD'].includes(err?.code)) {
          $('#k-pass-row', body).classList.remove('hidden');
          $('#k-pass-label', body).textContent = t(password ? 'wrongPassword' : 'keyFilePassword', { name: picked.name });
          $('#k-pass', body).value = '';
          $('#k-pass', body).focus();
          return;
        }
        guard(() => Promise.reject(err));
        return;
      }
      if (!res) return;
      $('#k-pass-row', body).classList.add('hidden');
      picked = null;
      toast(t('keyImportedOwn'));
      showOwn();
    };
    $('#k-import-own', body).onclick = () => guard(async () => {
      picked = await api.cryptoPickOwn();
      if (!picked) return;
      // S/MIME files always have a password; OpenPGP keys only sometimes.
      if (picked.kind === 'smime') {
        $('#k-pass-row', body).classList.remove('hidden');
        $('#k-pass-label', body).textContent = t('keyFilePassword', { name: picked.name });
        $('#k-pass', body).focus();
      } else await tryImport('');
    });
    $('#k-pass-go', body).onclick = () => { if (picked) tryImport($('#k-pass', body).value); };
    $('#k-pass', body).onkeydown = (e) => { if (e.key === 'Enter') { e.preventDefault(); $('#k-pass-go', body).click(); } };
    body.querySelectorAll('.key-list li[data-id]').forEach((li) => {
      const id = li.dataset.id;
      const k = o.own.find((x) => x.id === id);
      $('[data-act="public"]', li).onclick = () => guard(async () => { if (await api.cryptoExportPublic(id)) toast(t('keyExported')); });
      $('[data-act="secret"]', li).onclick = () => { $('[data-form="secret"]', li).classList.toggle('hidden'); $('[data-pass="1"]', li).focus(); };
      $('[data-act="secret-go"]', li).onclick = () => guard(async () => {
        const p1 = $('[data-pass="1"]', li).value;
        if (p1.length < 8) { toast(t('passphraseShort'), true); return; }
        if (p1 !== $('[data-pass="2"]', li).value) { toast(t('passphraseMismatch'), true); return; }
        if (await api.cryptoExportSecret(id, p1)) { toast(t('keyBackedUp')); $('[data-form="secret"]', li).classList.add('hidden'); }
      });
      $('[data-act="remove"]', li).onclick = () => guard(async () => {
        if (!confirm(t('removeOwnKeyConfirm', { name: k.label || k.emails.join(', ') }))) return;
        await api.cryptoRemoveOwn(id);
        showOwn();
      });
    });
  };

  /** Tab "Keys of others". */
  const showPeers = async () => {
    const list = await guard(() => api.cryptoPeers(null)) || [];
    if (tab !== 'peers') return;
    body.innerHTML = `<div class="row"><input type="search" id="k-filter" placeholder="${esc(t('filterKeys'))}" value="${esc(filter)}">
        <button id="k-import-peers">${icon('import')}<span>${esc(t('importPeerKeys'))}</span></button></div>
      <div class="att-scroll"><table class="att-table key-table"><thead><tr><th>${esc(t('email'))}</th><th>${esc(t('sigType'))}</th>
        <th>${esc(t('sigFingerprint'))}</th><th>${esc(t('keyOrigin'))}</th><th>${esc(t('keyValidUntil'))}</th><th>${esc(t('keyVerified'))}</th><th></th></tr></thead><tbody></tbody></table></div>
      <p class="hint">${esc(t('peerKeysHint'))}</p>`;
    const render = () => {
      const f = filter.trim().toLowerCase();
      const rows = [];
      for (const p of list) {
        if (f && !p.email.includes(f)) continue;
        for (const type of ['pgp', 'smime']) {
          const k = p[type];
          if (!k) continue;
          rows.push(`<tr data-email="${esc(p.email)}" data-type="${type}" class="${k.usable ? '' : 'muted'}">
            <td title="${esc(k.label || '')}">${esc(p.email)}</td><td><span class="key-type ${type}">${esc(KEY_TYPE_NAMES[type])}</span></td>
            <td class="mono" title="${esc(MailRender.formatFingerprint(k.fingerprint))}">${esc(MailRender.formatFingerprint(k.fingerprint).slice(-19))}</td>
            <td>${esc(t(`keySource_${k.source}`))}</td><td>${esc(keyDate(k.expires))}</td>
            <td><input type="checkbox" data-act="verify" ${k.verified ? 'checked' : ''} aria-label="${esc(t('keyVerified'))}"></td>
            <td><button class="icon-btn danger" data-act="remove" title="${esc(t('delete'))}">${icon('trash')}</button></td></tr>`);
        }
      }
      $('tbody', body).innerHTML = rows.join('') || `<tr><td colspan="7" class="muted">${esc(t('noPeerKeys'))}</td></tr>`;
      body.querySelectorAll('tbody tr[data-email]').forEach((tr) => {
        const { email, type } = tr.dataset;
        $('[data-act="verify"]', tr).onchange = (e) => guard(() => api.cryptoVerifyPeer(email, type, e.target.checked));
        $('[data-act="remove"]', tr).onclick = () => guard(async () => {
          if (!confirm(t('removePeerKeyConfirm', { email }))) return;
          await api.cryptoRemovePeer(email, type);
          showPeers();
        });
      });
    };
    $('#k-filter', body).oninput = (e) => { filter = e.target.value; render(); };
    $('#k-import-peers', body).onclick = () => guard(async () => {
      const res = await api.cryptoImportPeers();
      if (!res) return;
      toast(t('keyImported', { who: [...new Set(res.map((r) => r.email))].join(', ') }));
      showPeers();
    });
    render();
  };

  /**
   * Tab "Certificate authorities": authorities trusted in addition to
   * those of the operating system (e.g. a company's own authority).
   */
  const showAuthorities = async () => {
    const list = await guard(() => api.cryptoAuthorities()) || [];
    if (tab !== 'cas') return;
    body.innerHTML = `<div class="row"><span class="spacer"></span>
        <button id="k-add-ca">${icon('import')}<span>${esc(t('addAuthority'))}</span></button></div>
      <div class="att-scroll"><table class="att-table key-table"><thead><tr><th>${esc(t('authorityName'))}</th>
        <th>${esc(t('sigFingerprint'))}</th><th>${esc(t('keyValidUntil'))}</th><th></th></tr></thead><tbody>
        ${list.map((a) => `<tr data-fp="${esc(a.fingerprint)}"><td>${esc(a.label)}</td>
          <td class="mono" title="${esc(MailRender.formatFingerprint(a.fingerprint))}">${esc(MailRender.formatFingerprint(a.fingerprint).slice(-19))}</td>
          <td>${esc(keyDate(a.expires))}</td>
          <td><button class="icon-btn danger" data-act="remove" title="${esc(t('delete'))}">${icon('trash')}</button></td></tr>`).join('')
          || `<tr><td colspan="4" class="muted">${esc(t('noAuthorities'))}</td></tr>`}
      </tbody></table></div>
      <p class="hint">${esc(t('authoritiesHint'))}</p>`;
    body.querySelectorAll('tbody tr[data-fp]').forEach((tr) => {
      $('[data-act="remove"]', tr).onclick = () => guard(async () => {
        if (!confirm(t('removeAuthorityConfirm', { name: $('td', tr).textContent }))) return;
        await api.cryptoRemoveAuthority(tr.dataset.fp);
        showAuthorities();
      });
    });
    $('#k-add-ca', body).onclick = () => guard(async () => {
      const res = await api.cryptoPickAuthority();
      if (!res) return;
      // Trusting an authority means trusting every certificate it makes:
      // show exactly what would be trusted and ask.
      const names = res.authorities.map((a) => `${a.label}\n${MailRender.formatFingerprint(a.fingerprint)}`).join('\n\n');
      if (!confirm(t('trustAuthorityConfirm', { names }))) return;
      const added = await api.cryptoTrustAuthority(res.token);
      toast(t('authorityAdded', { count: added }));
      showAuthorities();
    });
  };

  const show = () => {
    dlg.querySelectorAll('[data-tab]').forEach((b) => b.setAttribute('aria-selected', String(b.dataset.tab === tab)));
    status('');
    return tab === 'own' ? showOwn() : tab === 'cas' ? showAuthorities() : showPeers();
  };
  dlg.showModal();
  await show();
}
