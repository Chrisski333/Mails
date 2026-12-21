'use strict';
/**
 * Address book (user interface).
 *
 * Loaded before app.js; shares its globals (state, api, t, esc, $, guard,
 * toast, icon, contextMenu, ...) - nothing here runs before app.js started.
 *
 *  - openAddressBook(): the address book window: list with search, details
 *    and editing, import/export (vCard, CSV), taking over the contacts of an
 *    account and the synchronisation between installations;
 *  - attachAddressCompletion(input): suggestions from the address book in
 *    the To/Cc/Bcc fields of the composer;
 *  - addSendersToContacts(list) / blockSenders(list): actions on messages.
 *
 * The contacts themselves are kept by the core (src-tauri/src/contacts.rs).
 * Every value is inserted with esc() or textContent.
 */

const CONTACT_TYPES = ['home', 'work', 'mobile', 'other'];
const typeLabel = (type) => t({ home: 'typeHome', work: 'typeWork', mobile: 'typeMobile', other: 'typeOther' }[type] || 'typeOther');

/* ------------------------------------------------------------------ */
/* Contact photos and initials                                         */
/* ------------------------------------------------------------------ */

/**
 * Photos of the contacts by address (lower case), loaded from the main
 * process (contacts.photos) at the start and whenever the address book
 * changes. Only photos stored in the address book are shown: no picture
 * is ever fetched from the internet for a sender (services such as
 * Gravatar would learn whom one writes with).
 */
let contactPhotos = {};
async function loadContactPhotos() {
  contactPhotos = await api.contactPhotos().catch(() => contactPhotos) || {};
}

/**
 * The address book changed (here or in another window): load the photos
 * again and show them in the message list and the reading pane.
 */
async function contactPhotosChanged() {
  await loadContactPhotos();
  renderList();
  const m = state.selected;
  if (m && $('#msg-avatar')) $('#msg-avatar').replaceChildren(avatarEl(m.from?.[0] || {}, '', 'avatar-lg'));
}

/** Initials of a person: first letters of the first and last name, else of the address. */
function initialsOf(name, address) {
  const words = String(name || '').replace(/["'()[\]<>]/g, ' ').replace(/@.*$/, '').trim().split(/[\s,.]+/).filter((w) => /\p{L}|\d/u.test(w));
  if (words.length >= 2) return (firstLetter(words[0]) + firstLetter(words[words.length - 1])).toUpperCase();
  if (words.length === 1) return firstLetter(words[0]).toUpperCase();
  return firstLetter(String(address || '?')).toUpperCase();
}
/** First letter (a whole character, also outside the BMP). */
function firstLetter(word) {
  const m = /[\p{L}\d]/u.exec(word);
  return m ? m[0] : [...word][0] || '?';
}

/** A colour from the address (the same person always gets the same one). */
function avatarHue(key) {
  let h = 0;
  for (const ch of String(key || '').toLowerCase()) h = (h * 31 + ch.codePointAt(0)) >>> 0;
  return h % 360;
}

/**
 * The picture of a person: the contact photo or the initials on a
 * coloured circle. Returns an element; the colour is set through the DOM.
 * @param {{name?:string, address?:string}} person
 * @param {string} [photo] a photo data URL (else looked up by address)
 * @param {string} [cls] extra class: size ('avatar-lg', 'avatar-sm')
 */
function avatarEl(person, photo, cls = '') {
  const address = String(person?.address || '').toLowerCase();
  const url = photo || contactPhotos[address] || '';
  const el = document.createElement('span');
  el.className = `avatar ${cls}`.trim();
  el.setAttribute('aria-hidden', 'true');
  if (url && /^data:image\//.test(url)) {
    const img = document.createElement('img');
    img.src = url;
    img.alt = '';
    el.append(img);
  } else {
    el.textContent = initialsOf(person?.name, address);
    el.style.backgroundColor = `hsl(${avatarHue(address || person?.name)} 42% 46%)`;
  }
  return el;
}

/* ------------------------------------------------------------------ */
/* The address book window                                             */
/* ------------------------------------------------------------------ */

/** "today", "yesterday", "5 days ago", ... in the window's language. */
function relativeDays(date) {
  const days = Math.round((new Date().setHours(0, 0, 0, 0) - new Date(date).setHours(0, 0, 0, 0)) / 86400000);
  try {
    return new Intl.RelativeTimeFormat(document.documentElement.lang || undefined, { numeric: 'auto' }).format(-days, 'day');
  } catch { return ''; }
}

async function openAddressBook() {
  const dlg = $('#modal');
  if (dlg.open && dlg.dataset.kind === 'compose') { toast(t('composerOpen'), true); return; }
  let contacts = await guard(() => api.contacts()) || [];
  let selected = null; // uid of the shown contact
  let editing = null;  // copy of the contact being edited (or a new one)
  let filter = '';
  dlg.dataset.kind = 'contacts';
  dlg.classList.add('wide');
  dlg.innerHTML = `
    <div class="modal-head">${icon('contacts')} ${esc(t('addressBook'))}</div>
    <div class="modal-body ab">
      <div class="ab-side">
        <div class="row"><input id="ab-search" type="search" placeholder="${esc(t('searchContacts'))}">
          <button id="ab-new" class="icon-btn" title="${esc(t('newContact'))}">${icon('personAdd')}</button></div>
        <ul id="ab-list" class="ab-list"></ul>
        <div id="ab-count" class="hint"></div>
      </div>
      <div id="ab-detail" class="ab-detail"></div>
    </div>
    <div class="modal-foot">
      <button id="ab-import">${icon('import')}<span>${esc(t('importContacts'))}</span></button>
      <button id="ab-export">${icon('export')}<span>${esc(t('exportContacts'))}</span></button>
      <button id="ab-accounts">${icon('people')}<span>${esc(t('contactsFromAccounts'))}</span></button>
      <button id="ab-sync">${icon('sync')}<span>${esc(t('syncContacts'))}</span></button>
      <button id="ab-dups">${icon('duplicate')}<span>${esc(t('findDuplicates'))}</span></button>
      <span class="spacer"></span>
      <button id="ab-close" class="primary">${esc(t('close'))}</button>
    </div>`;

  const reload = async () => { contacts = await guard(() => api.contacts()) || contacts; renderList(); renderDetail(); };
  const matches = (c) => !filter || [c.name, c.org, ...c.emails.map((e) => e.value), ...c.phones.map((p) => p.value)]
    .some((v) => String(v || '').toLowerCase().includes(filter));

  const renderList = () => {
    const ul = $('#ab-list', dlg);
    ul.innerHTML = '';
    const shown = contacts.filter(matches);
    for (const c of shown) {
      const li = document.createElement('li');
      li.className = (c.uid === selected ? 'selected' : '') + (c.collected ? ' collected' : '');
      li.innerHTML = `<span class="ab-name"></span><span class="ab-mail muted"></span>`;
      $('.ab-name', li).textContent = c.name || c.emails[0]?.value || c.org || '…';
      $('.ab-mail', li).textContent = c.emails[0]?.value || c.phones[0]?.value || '';
      if (c.collected) li.title = t('collectedContact');
      li.classList.add('with-avatar');
      li.prepend(avatarEl({ name: c.name, address: c.emails[0]?.value || c.name }, c.photo, 'avatar-sm'));
      li.onclick = () => { selected = c.uid; editing = null; renderList(); renderDetail(); };
      li.addEventListener('contextmenu', (e) => contextMenu(e, [
        { icon: 'compose', label: t('newMessage'), action: () => writeTo(c), disabled: !c.emails.length },
        { icon: 'edit', label: t('edit'), action: () => { selected = c.uid; editing = structuredClone(c); renderList(); renderDetail(); } },
        '-',
        { icon: 'trash', label: t('delete'), danger: true, action: () => remove(c) }
      ]));
      ul.append(li);
    }
    $('#ab-count', dlg).textContent = t('nContacts', { n: contacts.length });
  };

  const writeTo = (c) => {
    dlg.close();
    openCompose({ to: c.emails.map((e) => fmtAddr({ name: c.name, address: e.value })).slice(0, 1).join(', ') });
  };

  const remove = async (c) => {
    if (!confirm(t('confirmDeleteContact', { name: c.name || c.emails[0]?.value || '' }))) return;
    if (await guard(() => api.deleteContacts([c.uid]).then(() => true))) {
      if (selected === c.uid) { selected = null; editing = null; }
      await reload();
    }
  };

  /** Details of the selected contact, or the edit form. */
  const renderDetail = () => {
    const box = $('#ab-detail', dlg);
    if (editing) return renderForm(box);
    const c = contacts.find((x) => x.uid === selected);
    if (!c) { box.innerHTML = `<p class="muted ab-empty">${esc(t(contacts.length ? 'chooseContact' : 'noContacts'))}</p>`; return undefined; }
    const line = (label, value, href) => (value ? `<div class="ab-line"><span class="muted">${esc(label)}</span><span>${href ? `<a href="#" data-mail="${esc(value)}">${esc(value)}</a>` : esc(value)}</span></div>` : '');
    const addr = (a) => [a.street, [a.zip, a.city].filter(Boolean).join(' '), a.region, a.country].filter(Boolean).join(', ');
    box.innerHTML = `<div class="ab-photo"><span class="ab-avatar"></span><div><h3>${esc(c.name || c.emails[0]?.value || '')}</h3>
      ${c.org || c.title ? `<div class="muted">${esc([c.title, c.org].filter(Boolean).join(' · '))}</div>` : ''}</div></div>
      <div class="ab-lines">
        ${c.emails.map((e) => line(typeLabel(e.type), e.value, true)).join('')}
        ${c.phones.map((p) => line(typeLabel(p.type), p.value)).join('')}
        ${c.addresses.map((a) => line(typeLabel(a.type), addr(a))).join('')}
        ${line(t('birthday'), c.birthday ? new Date(`${c.birthday}T12:00:00`).toLocaleDateString(document.documentElement.lang) : '')}
        ${line(t('website'), c.website)}
        ${line(t('categories'), c.categories.join(', '))}
      </div>
      ${c.notes ? `<p class="ab-notes"></p>` : ''}
      <div class="row">
        <button id="ab-write" ${c.emails.length ? '' : 'disabled'}>${icon('compose')}<span>${esc(t('newMessage'))}</span></button>
        <button id="ab-edit">${icon('edit')}<span>${esc(t('edit'))}</span></button>
        <button id="ab-del" class="danger">${icon('trash')}<span>${esc(t('delete'))}</span></button>
      </div>
      ${c.emails.length ? `<section class="ab-keys"><h4>${icon('key')}<span>${esc(t('contactKeys'))}</span>
        <button type="button" class="link ab-keys-manage">${esc(t('manageKeys'))}</button></h4><ul class="ab-keys-list"></ul></section>` : ''}
      ${c.emails.length ? `<section class="ab-history"><h4>${icon('clock')}<span>${esc(t('contactHistory'))}</span></h4>
        <p class="hint ab-history-info">${esc(t('loading'))}</p><ul class="ab-history-list"></ul></section>` : ''}`;
    if (c.notes) $('.ab-notes', box).textContent = c.notes;
    $('.ab-avatar', box).replaceWith(avatarEl({ name: c.name, address: c.emails[0]?.value || c.name }, c.photo, 'avatar-xl'));
    box.querySelectorAll('[data-mail]').forEach((a) => {
      a.onclick = (e) => { e.preventDefault(); dlg.close(); openCompose({ to: fmtAddr({ name: c.name, address: a.dataset.mail }) }); };
    });
    $('#ab-write', box).onclick = () => writeTo(c);
    $('#ab-edit', box).onclick = () => { editing = structuredClone(c); renderDetail(); };
    $('#ab-del', box).onclick = () => remove(c);
    if (c.emails.length) showHistory(box, c);
    // OpenPGP keys and S/MIME certificates of the contact's addresses (keys.js).
    if (c.emails.length) renderContactKeys($('.ab-keys', box), c.emails.map((e) => e.value).filter(Boolean)).catch(() => {});
    return undefined;
  };

  /**
   * History of the contact (point 46): the newest messages from and to
   * their addresses in all accounts, from the local cache, with the date
   * of the last contact. A click opens the message; "Show all" lists
   * them in the main window.
   */
  const showHistory = async (box, c) => {
    const addresses = c.emails.map((e) => e.value).filter(Boolean);
    const res = await api.contactHistory(state.accounts.map((a) => a.id), addresses).catch(() => null);
    // Another contact may be shown by now.
    if (selected !== c.uid || editing || !box.isConnected) return;
    const info = $('.ab-history-info', box);
    const ul = $('.ab-history-list', box);
    if (!res?.total) { info.textContent = t('noHistory'); return; }
    const lang = document.documentElement.lang;
    const last = new Date(res.last);
    info.textContent = t('historyInfo', {
      date: last.toLocaleDateString(lang, { day: 'numeric', month: 'long', year: 'numeric' }),
      ago: relativeDays(last), received: res.received, sent: res.sent
    });
    for (const m of res.messages.slice(0, 12)) {
      const li = document.createElement('li');
      li.title = t(m.incoming ? 'historyReceived' : 'historySent');
      li.innerHTML = `${icon(m.incoming ? 'inbox' : 'sent')}<span class="ab-h-subject"></span><span class="ab-h-meta muted"></span>`;
      $('.ab-h-subject', li).textContent = m.subject || t('noSubject');
      const acc = accountById(m.accountId);
      $('.ab-h-meta', li).textContent = `${new Date(m.date).toLocaleDateString(lang)}${state.accounts.length > 1 && acc ? ` · ${accountLabel(acc)}` : ''}`;
      li.onclick = () => openMessageWindow(m);
      ul.append(li);
    }
    if (res.total > 12) {
      const more = document.createElement('button');
      more.className = 'ab-more';
      more.textContent = t('historyShowAll', { n: res.total });
      more.onclick = () => { dlg.close(); openContactHistory(c.name || addresses[0], addresses); };
      ul.after(more);
    } else {
      const all = document.createElement('button');
      all.className = 'ab-more';
      all.textContent = t('historyInList');
      all.onclick = () => { dlg.close(); openContactHistory(c.name || addresses[0], addresses); };
      ul.after(all);
    }
  };

  /** Edit form; lists of addresses and phone numbers can grow. */
  const renderForm = (box) => {
    const c = editing;
    if (!c.emails.length) c.emails.push({ type: 'other', value: '' });
    if (!c.phones.length) c.phones.push({ type: 'mobile', value: '' });
    if (!c.addresses.length) c.addresses.push({ type: 'home', street: '', city: '', region: '', zip: '', country: '' });
    const typeSel = (list, i, types = CONTACT_TYPES) => `<select data-list="${list}" data-i="${i}" data-k="type">${types.map((x) =>
      `<option value="${x}" ${c[list][i].type === x ? 'selected' : ''}>${esc(typeLabel(x))}</option>`).join('')}</select>`;
    const input = (k, label, type = 'text') => `<label class="field">${esc(label)} <input data-k="${k}" type="${type}" value="${esc(c[k])}"></label>`;
    box.innerHTML = `<div class="ab-form">
      <div class="ab-photo"><span class="ab-avatar"></span><div class="buttons">
        <button type="button" id="ab-photo-pick">${icon('image')}<span>${esc(t('choosePhoto'))}</span></button>
        <button type="button" id="ab-photo-remove" ${c.photo ? '' : 'disabled'}>${icon('trash')}<span>${esc(t('removePhoto'))}</span></button></div></div>
      ${input('first', t('firstName'))}${input('last', t('lastName'))}${input('name', t('displayName'))}
      ${input('org', t('company'))}${input('title', t('jobTitle'))}
      <fieldset><legend>${esc(t('emailAddresses'))}</legend>${c.emails.map((e, i) => `<div class="row">${typeSel('emails', i, ['home', 'work', 'other'])}
        <input data-list="emails" data-i="${i}" data-k="value" type="email" value="${esc(e.value)}"></div>`).join('')}
        <button class="ab-more" data-add="emails">${icon('add')}<span>${esc(t('addField'))}</span></button></fieldset>
      <fieldset><legend>${esc(t('phoneNumbers'))}</legend>${c.phones.map((p, i) => `<div class="row">${typeSel('phones', i)}
        <input data-list="phones" data-i="${i}" data-k="value" type="tel" value="${esc(p.value)}"></div>`).join('')}
        <button class="ab-more" data-add="phones">${icon('add')}<span>${esc(t('addField'))}</span></button></fieldset>
      <fieldset><legend>${esc(t('postalAddress'))}</legend>${c.addresses.map((a, i) => `<div class="stack">${typeSel('addresses', i, ['home', 'work', 'other'])}
        <input data-list="addresses" data-i="${i}" data-k="street" placeholder="${esc(t('street'))}" value="${esc(a.street)}">
        <div class="row"><input data-list="addresses" data-i="${i}" data-k="zip" placeholder="${esc(t('zip'))}" value="${esc(a.zip)}" class="short">
          <input data-list="addresses" data-i="${i}" data-k="city" placeholder="${esc(t('city'))}" value="${esc(a.city)}"></div>
        <div class="row"><input data-list="addresses" data-i="${i}" data-k="region" placeholder="${esc(t('region'))}" value="${esc(a.region)}">
          <input data-list="addresses" data-i="${i}" data-k="country" placeholder="${esc(t('country'))}" value="${esc(a.country)}"></div></div>`).join('')}</fieldset>
      ${input('birthday', t('birthday'), 'date')}${input('website', t('website'), 'url')}
      <label class="field">${esc(t('categories'))} <input data-k="categories" value="${esc(c.categories.join(', '))}"></label>
      <label class="field">${esc(t('notes'))} <textarea data-k="notes" rows="3"></textarea></label>
      <div class="row"><span class="spacer"></span><button id="ab-cancel">${esc(t('cancel'))}</button>
        <button id="ab-save" class="primary">${esc(t('save'))}</button></div></div>`;
    $('[data-k="notes"]', box).value = c.notes || '';
    // Every input writes into the working copy.
    box.querySelectorAll('[data-k]').forEach((el) => {
      el.oninput = el.onchange = () => {
        const k = el.dataset.k;
        if (el.dataset.list) c[el.dataset.list][+el.dataset.i][k] = el.value;
        else if (k === 'categories') c.categories = el.value.split(',').map((x) => x.trim()).filter(Boolean);
        else c[k] = el.value;
      };
    });
    box.querySelectorAll('[data-add]').forEach((b) => {
      b.onclick = () => { c[b.dataset.add].push({ type: 'other', value: '' }); renderForm(box); };
    });
    // Photo: chosen from a file (made small by the core) or removed.
    const showPhoto = () => {
      $('.ab-avatar, .ab-photo > .avatar', box).replaceWith(avatarEl({ name: c.name || [c.first, c.last].filter(Boolean).join(' '), address: c.emails[0]?.value }, c.photo, 'avatar-xl'));
      $('#ab-photo-remove', box).disabled = !c.photo;
    };
    showPhoto();
    $('#ab-photo-pick', box).onclick = async () => {
      const photo = await guard(() => api.pickContactPhoto());
      if (photo) { c.photo = photo; showPhoto(); }
    };
    $('#ab-photo-remove', box).onclick = () => { c.photo = ''; showPhoto(); };
    $('#ab-cancel', box).onclick = () => { editing = null; renderDetail(); };
    $('#ab-save', box).onclick = async () => {
      const saved = await guard(() => api.saveContact(c));
      if (!saved) return;
      editing = null;
      selected = saved.uid;
      await reload();
    };
    $('[data-k="first"]', box).focus();
  };

  $('#ab-search', dlg).oninput = (e) => { filter = e.target.value.trim().toLowerCase(); renderList(); };
  $('#ab-new', dlg).onclick = () => {
    selected = null;
    editing = { uid: '', name: '', first: '', last: '', emails: [], phones: [], org: '', title: '', addresses: [], birthday: '', website: '', notes: '', categories: [], photo: '' };
    renderList();
    renderDetail();
  };
  $('#ab-import', dlg).onclick = async () => { if (await importContactsFile()) await reload(); };
  $('#ab-export', dlg).onclick = (e) => exportMenu(e);
  $('#ab-accounts', dlg).onclick = async () => { if (await contactsFromAccount()) await reload(); };
  $('#ab-sync', dlg).onclick = async () => { if (await syncContacts()) await reload(); };
  $('#ab-dups', dlg).onclick = () => showDuplicates();

  /**
   * Duplicates (point 38): groups of contacts that are probably the same
   * person (same address or phone number, same or almost the same name),
   * one group at a time, side by side. For each field with different
   * values the user picks one; addresses, phone numbers, postal addresses
   * and categories of all of them are kept. "Not duplicates" remembers
   * the decision.
   */
  let dupGroups = [];
  let dupIndex = 0;
  const showDuplicates = async () => {
    dupGroups = await guard(() => api.contactDuplicates()) || [];
    dupIndex = 0;
    selected = null;
    editing = null;
    renderList();
    renderDuplicates();
  };
  const renderDuplicates = () => {
    const box = $('#ab-detail', dlg);
    if (!dupGroups.length) {
      box.innerHTML = `<p class="muted ab-empty">${esc(t('noDuplicates'))}</p>`;
      return;
    }
    dupIndex = Math.min(dupIndex, dupGroups.length - 1);
    const group = dupGroups[dupIndex];
    // The contact entered by hand and with the most details first: it is kept.
    const filled = (c) => ['name', 'org', 'title', 'birthday', 'website', 'notes', 'photo'].filter((k) => c[k]).length + c.emails.length + c.phones.length;
    const people = group.uids.map((u) => contacts.find((c) => c.uid === u)).filter(Boolean)
      .sort((a, b) => Number(a.collected) - Number(b.collected) || filled(b) - filled(a));
    if (people.length < 2) { dupGroups.splice(dupIndex, 1); renderDuplicates(); return; }
    const fields = [['name', t('displayName')], ['first', t('firstName')], ['last', t('lastName')], ['org', t('company')],
      ['title', t('jobTitle')], ['birthday', t('birthday')], ['website', t('website')], ['photo', t('photo')]];
    const reasonText = group.reasons.map((r) => t({ email: 'dupSameEmail', phone: 'dupSamePhone', name: 'dupSimilarName' }[r])).join(' · ');
    const cell = (c, k) => (k === 'photo' ? '<span class="dup-photo"></span>' : esc(k === 'birthday' && c[k] ? new Date(`${c[k]}T12:00:00`).toLocaleDateString(document.documentElement.lang) : c[k]));
    const rows = fields.filter(([k]) => people.some((c) => c[k])).map(([k, label]) => {
      const values = new Set(people.map((c) => c[k] || ''));
      const first = people.find((c) => c[k]);
      return `<tr><th>${esc(label)}</th>${people.map((c) => `<td>${values.size > 1 && c[k]
        ? `<label class="check"><input type="radio" name="dup-${k}" value="${esc(c.uid)}" ${c === first ? 'checked' : ''}> <span>${cell(c, k)}</span></label>`
        : `<span class="${c[k] ? '' : 'muted'}">${c[k] ? cell(c, k) : '–'}</span>`}</td>`).join('')}</tr>`;
    }).join('');
    const listRow = (label, valuesOf) => `<tr><th>${esc(label)}</th>${people.map((c) => `<td>${valuesOf(c).map((v) => `<div>${esc(v)}</div>`).join('') || '<span class="muted">–</span>'}</td>`).join('')}</tr>`;
    box.innerHTML = `<h3>${esc(t('duplicatesTitle', { i: dupIndex + 1, n: dupGroups.length }))}</h3>
      <p class="hint">${esc(reasonText)}. ${esc(t('duplicatesHint'))}</p>
      <div class="dup-scroll"><table class="dup-table">
        <tr><th></th>${people.map((c) => `<th class="dup-head" data-uid="${esc(c.uid)}"><span class="dup-av"></span><span>${esc(c.name || c.emails[0]?.value || '…')}</span>${c.collected ? `<span class="muted"> · ${esc(t('collectedShort'))}</span>` : ''}</th>`).join('')}</tr>
        ${rows}
        ${listRow(t('emailAddresses'), (c) => c.emails.map((e) => e.value))}
        ${listRow(t('phoneNumbers'), (c) => c.phones.map((p) => p.value))}
        ${listRow(t('categories'), (c) => c.categories)}
      </table></div>
      <p class="hint">${esc(t('duplicatesListsHint'))}</p>
      <div class="row"><button id="dup-prev" ${dupIndex ? '' : 'disabled'}>${esc(t('previous'))}</button>
        <button id="dup-next" ${dupIndex < dupGroups.length - 1 ? '' : 'disabled'}>${esc(t('next'))}</button>
        <span class="spacer"></span>
        <button id="dup-distinct">${esc(t('notDuplicates'))}</button>
        <button id="dup-merge" class="primary">${icon('duplicate')}<span>${esc(t('mergeContacts'))}</span></button></div>`;
    // Photos (data URLs) through the DOM.
    box.querySelectorAll('.dup-head').forEach((th) => {
      const c = people.find((x) => x.uid === th.dataset.uid);
      $('.dup-av', th).replaceWith(avatarEl({ name: c.name, address: c.emails[0]?.value }, c.photo, 'avatar-sm'));
    });
    box.querySelectorAll('[name="dup-photo"]').forEach((r) => {
      const c = people.find((x) => x.uid === r.value);
      r.nextElementSibling.querySelector('.dup-photo')?.replaceWith(avatarEl({ name: c.name }, c.photo, 'avatar-lg'));
    });
    box.querySelectorAll('td .dup-photo').forEach((span) => {
      const uidOf = people[span.closest('td').cellIndex - 1]?.uid;
      const c = people.find((x) => x.uid === uidOf);
      if (c) span.replaceWith(avatarEl({ name: c.name }, c.photo, 'avatar-lg'));
    });
    $('#dup-prev', box).onclick = () => { dupIndex--; renderDuplicates(); };
    $('#dup-next', box).onclick = () => { dupIndex++; renderDuplicates(); };
    $('#dup-distinct', box).onclick = async () => {
      if (await guard(() => api.markContactsDistinct(people.map((c) => c.uid)).then(() => true))) {
        dupGroups.splice(dupIndex, 1);
        renderDuplicates();
      }
    };
    $('#dup-merge', box).onclick = async () => {
      const choice = {};
      for (const [k] of fields) {
        const r = box.querySelector(`[name="dup-${k}"]:checked`);
        if (r) choice[k] = r.value;
      }
      const merged = await guard(() => api.mergeContacts(people.map((c) => c.uid), choice));
      if (!merged) return;
      toast(t('contactsMerged', { name: merged.name || merged.emails[0]?.value || '' }));
      contacts = await guard(() => api.contacts()) || contacts;
      dupGroups.splice(dupIndex, 1);
      renderList();
      renderDuplicates();
    };
  };
  $('#ab-close', dlg).onclick = () => dlg.close();
  dlg.onclose = () => { delete dlg.dataset.kind; dlg.classList.remove('wide'); dlg.onclose = null; contactPhotosChanged(); };
  // A synchronisation in the background changed the address book.
  addressBookRefresh = () => { if (dlg.dataset.kind === 'contacts' && !editing) reload(); };
  renderList();
  renderDetail();
  dlg.showModal();
  $('#ab-search', dlg).focus();
}

/** Set while the address book is open (see api.onContactsChanged in app.js). */
let addressBookRefresh = () => {};

/** Choice of the export format. */
function exportMenu(e) {
  const r = e.currentTarget.getBoundingClientRect();
  contextMenu({ preventDefault() {}, target: e.currentTarget, clientX: r.left, clientY: r.top - 90 }, [
    { icon: 'contacts', label: t('exportVcard'), action: () => exportContactsFile('vcf') },
    { icon: 'contacts', label: t('exportCsv'), action: () => exportContactsFile('csv') }
  ]);
}

/** Import a vCard or CSV file; returns true when something changed. */
async function importContactsFile() {
  const res = await guard(() => api.importContacts());
  if (!res) return false;
  toast(t('contactsImported', { added: res.added, updated: res.updated }));
  return true;
}

/** Export the address book (vCard by default). */
async function exportContactsFile(format = 'vcf') {
  const n = await guard(() => api.exportContacts(format));
  if (n !== undefined && n !== false) toast(t('contactsExported', { n }));
}

/**
 * Take over the contacts of an account: the account's own address book
 * (Google, Microsoft, iCloud/CardDAV) or the people one wrote to.
 */
function contactsFromAccount() {
  return new Promise((resolve) => {
    const dlg = $('#picker');
    const usable = state.accounts.filter((a) => !needsSecret(a));
    dlg.innerHTML = `<div class="modal-head">${esc(t('contactsFromAccounts'))}</div>
      <div class="modal-body stack">
        <label class="field">${esc(t('account'))} <select id="ca-acc">${usable.map((a) =>
          `<option value="${esc(a.id)}">${esc(accountLabel(a))} – ${esc(a.email)}</option>`).join('')}</select></label>
        <label class="check"><input type="radio" name="ca-src" value="auto" checked> <span>${esc(t('contactsOfAccount'))}</span></label>
        <label class="check"><input type="radio" name="ca-src" value="sent"> <span>${esc(t('contactsFromSent'))}</span></label>
        <label class="check"><input type="radio" name="ca-src" value="link"> <span>${esc(t('contactsLinkTwoWay'))}</span></label>
        <label class="field" id="ca-url-row">${esc(t('carddavUrl'))} <input id="ca-url" placeholder="https://cloud.example.org/remote.php/dav/"></label>
        <label class="field hidden" id="ca-book-row">${esc(t('contactsBook'))} <select id="ca-book"></select></label>
        <p id="ca-hint" class="hint"></p>
        <div id="ca-links" class="stack"></div>
      </div>
      <div class="modal-foot"><span class="spacer"></span><button id="ca-cancel">${esc(t('cancel'))}</button>
        <button id="ca-ok" class="primary">${esc(t('takeOver'))}</button></div>`;
    const acc = () => accountById($('#ca-acc', dlg).value);
    const src = () => $('[name="ca-src"]:checked', dlg).value;
    const update = () => {
      const a = acc();
      const kind = !a ? '' : a.oauthProvider === 'google' ? 'google' : a.oauthProvider === 'microsoft' ? 'microsoft' : a.provider === 'icloud' ? 'icloud' : 'carddav';
      $('#ca-url-row', dlg).classList.toggle('hidden', src() === 'sent' || kind !== 'carddav');
      $('#ca-book-row', dlg).classList.add('hidden');
      $('#ca-book', dlg).innerHTML = '';
      $('#ca-hint', dlg).textContent = src() === 'sent' ? t('contactsSentHint')
        : t({ google: 'contactsGoogleHint', microsoft: 'contactsMicrosoftHint', icloud: 'contactsIcloudHint', carddav: 'contactsCarddavHint' }[kind] || 'contactsCarddavHint')
          + (src() === 'link' ? ` ${t('contactsLinkHint')}` : '');
      $('#ca-ok', dlg).textContent = t(src() === 'link' ? 'contactsLinkAction' : 'takeOver');
    };
    // The accounts whose address book is kept in sync, with the outcome of
    // the last synchronisation and a button to end the link.
    const showLinks = async () => {
      const links = (await guard(() => api.contactLinks())) || [];
      const box = $('#ca-links', dlg);
      if (!box) return;
      box.innerHTML = links.length ? `<div class="hint">${esc(t('contactsLinked'))}</div>${links.map((l) => `
        <div class="row" data-id="${esc(l.accountId)}"><span class="grow">${esc(l.name)} – ${esc(l.email)}<br><small class="${l.lastError ? 'error' : 'hint'}">${esc(linkStatus(l))}</small></span>
          <button class="ca-unlink">${esc(t('contactsUnlink'))}</button></div>`).join('')}` : '';
      box.querySelectorAll('.ca-unlink').forEach((b) => {
        b.onclick = async () => {
          if (await guard(() => api.unlinkContacts(b.closest('[data-id]').dataset.id))) showLinks();
        };
      });
    };
    $('#ca-acc', dlg).onchange = update;
    dlg.querySelectorAll('[name="ca-src"]').forEach((r) => { r.onchange = update; });
    let result = false;
    $('#ca-cancel', dlg).onclick = () => dlg.close();
    $('#ca-ok', dlg).onclick = async () => {
      const btn = $('#ca-ok', dlg);
      btn.disabled = true;
      toast(t('loading'));
      if (src() === 'link') {
        const res = await guard(() => api.linkContacts(acc().id, { url: $('#ca-url', dlg).value.trim(), book: $('#ca-book', dlg).value || '' }));
        btn.disabled = false;
        if (!res) return;
        if (res.books) {
          // Several address books on the server: the user chooses one.
          $('#ca-book', dlg).innerHTML = res.books.map((b) => `<option value="${esc(b.url)}">${esc(b.name || b.url)}</option>`).join('');
          $('#ca-book-row', dlg).classList.remove('hidden');
          toast(t('contactsChooseBook'));
          return;
        }
        toast(t('contactsLinkDone', res.stats || {}));
        result = true;
        dlg.close();
        return;
      }
      const res = await guard(() => api.contactsFromAccount(acc().id, { source: src(), url: $('#ca-url', dlg).value.trim() }));
      btn.disabled = false;
      if (!res) return;
      toast(t('contactsImported', { added: res.added, updated: res.updated }));
      result = true;
      dlg.close();
    };
    dlg.onclose = () => { dlg.onclose = null; resolve(result); };
    update();
    showLinks();
    dlg.showModal();
  });
}

/** One line about the last synchronisation of a linked address book. */
function linkStatus(l) {
  if (l.lastError) return `${t('contactsLinkError')}: ${window.I18N.errorText(t, { code: l.lastError, message: l.lastError })}`;
  if (!l.lastSync) return t('contactsLinkPending');
  return t('contactsLinkLast', { time: fmtLong(l.lastSync), ...(l.stats || { pulled: 0, pushed: 0 }) });
}

/**
 * Synchronise now: the address book in a mail folder (the account is
 * chosen in the settings) and the linked address books (two-way).
 */
async function syncContacts() {
  const links = (await guard(() => api.contactLinks())) || [];
  const folderSync = !!state.settings.contactsSync?.accountId;
  if (!folderSync && !links.length) { toast(t('syncChooseAccount'), true); return false; }
  toast(t('syncing'));
  let n = null;
  if (folderSync) {
    const res = await guard(() => api.syncContacts());
    if (!res) return false;
    n = res.contacts;
  }
  if (links.length) {
    const res = await guard(() => api.syncContactLinks());
    if (!res) return false;
    if (n === null) { toast(t('contactsLinksSynced', res)); return true; }
  }
  toast(t('contactsSynced', { n }));
  return true;
}

/* ------------------------------------------------------------------ */
/* Actions on messages                                                 */
/* ------------------------------------------------------------------ */

/** Unique senders of messages. */
function sendersOf(list) {
  const seen = new Map();
  for (const m of list) {
    const a = m.from || {};
    if (a.address && !seen.has(a.address.toLowerCase())) seen.set(a.address.toLowerCase(), { name: a.name || '', address: a.address });
  }
  return [...seen.values()];
}

/** "Add sender to address book". */
async function addSendersToContacts(list) {
  const people = sendersOf(list);
  if (!people.length) return;
  const res = await guard(() => api.addContacts(people));
  if (res) toast(res.added ? t('contactsAdded', { n: res.added }) : t('contactsKnown'));
}

/**
 * "Block sender": its address goes on the blocked list (settings), its
 * messages are moved to the trash - now and whenever new ones arrive
 * (see src-tauri/src/rules.rs).
 */
async function blockSenders(list) {
  const people = sendersOf(list);
  if (!people.length) return;
  if (!confirm(t('confirmBlock', { who: people.map((p) => p.address).join(', ') }))) return;
  const blockedSenders = [...new Set([...(state.settings.blockedSenders || []), ...people.map((p) => p.address.toLowerCase())])];
  state.settings = await guard(() => api.saveSettings({ blockedSenders })) || state.settings;
  const addresses = new Set(people.map((p) => p.address.toLowerCase()));
  const own = state.messages.filter((m) => addresses.has(String(m.from?.address || '').toLowerCase()));
  toast(t('senderBlocked', { n: people.length }));
  // All shown messages of the senders go to the trash (with "Undo").
  const keys = new Set(own.map(msgKey));
  state.sel = new Set(state.rows.filter((r) => r.messages.some((x) => keys.has(msgKey(x)))).map((r) => r.key));
  if (own.length) await messageAction('delete');
}

/* ------------------------------------------------------------------ */
/* Completion of addresses in the composer                             */
/* ------------------------------------------------------------------ */

/**
 * Suggestions from the address book below an address field. The part
 * after the last comma is completed; arrow keys choose, Enter or Tab take
 * the suggestion over.
 */
function attachAddressCompletion(input) {
  const box = document.createElement('ul');
  box.className = 'ac-list hidden';
  input.parentElement.style.position = 'relative';
  input.after(box);
  input.setAttribute('autocomplete', 'off');
  let items = [];
  let active = -1;
  let ticket = 0;
  const current = () => input.value.split(',').pop().trim();
  const close = () => { box.classList.add('hidden'); items = []; active = -1; };
  const take = (i) => {
    const s = items[i];
    if (!s) return;
    const parts = input.value.split(',');
    parts[parts.length - 1] = ` ${fmtAddr(s)}`;
    input.value = parts.join(',').replace(/^\s+/, '') + ', ';
    close();
    input.dispatchEvent(new Event('input'));
    input.focus();
  };
  const render = () => {
    box.innerHTML = '';
    items.forEach((s, i) => {
      const li = document.createElement('li');
      li.className = i === active ? 'active' : '';
      li.innerHTML = '<span class="ac-name"></span> <span class="muted"></span>';
      $('.ac-name', li).textContent = s.name || s.address;
      $('.muted', li).textContent = s.name ? s.address : '';
      li.onmousedown = (e) => { e.preventDefault(); take(i); };
      box.append(li);
    });
    box.classList.toggle('hidden', !items.length);
  };
  input.addEventListener('input', async (e) => {
    if (!e.isTrusted) return;
    const q = current();
    const my = ++ticket;
    if (q.length < 1) { close(); return; }
    const found = await api.suggestContacts(q).catch(() => []);
    if (my !== ticket) return;
    items = found;
    active = items.length ? 0 : -1;
    render();
  });
  input.addEventListener('keydown', (e) => {
    if (box.classList.contains('hidden')) return;
    if (e.key === 'ArrowDown') { e.preventDefault(); active = (active + 1) % items.length; render(); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); active = (active - 1 + items.length) % items.length; render(); }
    else if ((e.key === 'Enter' || e.key === 'Tab') && active >= 0) { e.preventDefault(); take(active); }
    else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(); }
  });
  input.addEventListener('blur', () => setTimeout(close, 150));
}
