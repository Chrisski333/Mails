/**
 * Quick filter bar above the message list (like Thunderbird's): with one
 * click show only unread or flagged messages, messages with attachments,
 * messages from people in the address book, or with a tag. Several
 * filters together must all hold.
 *
 *  - "Unread", "Flagged" and "Attachment" become search operators
 *    (is:unread, is:flagged, has:attachment, see shared/search-query.js)
 *    added to the search of the list. The server (or the local index)
 *    answers them, so the filter covers the whole folder, not only the
 *    messages loaded so far, and works together with a typed search.
 *  - "Contacts" and "Tag" are checked here, on the listed messages (the
 *    servers know neither the address book nor all tag variants).
 *  - The filters belong to the open mailbox: opening another one clears
 *    them. The bar can be hidden (button in the list header, View menu).
 *
 * Uses the globals of app.js (state, api, t, icon, esc, $, guard,
 * contextMenu, loadMessages, renderList) and tags.js (allTags, hasTag,
 * tagName, applyTagColors).
 */
const QuickFilter = (() => {
  /** Active filters of this window. `tag`: a tag id, '*' (any tag) or ''. */
  const active = { unread: false, flagged: false, attachment: false, contact: false, tag: '' };
  /** Addresses of the address book (lower case), loaded when needed. */
  let contactAddresses = null;

  /** Filters answered by the search (operator per filter). */
  const OPS = { unread: 'is:unread', flagged: 'is:flagged', attachment: 'has:attachment' };
  /** The chips of the bar: filter, icon, label. */
  const CHIPS = [
    ['unread', 'unread', 'quickUnread'],
    ['flagged', 'flag', 'quickFlagged'],
    ['attachment', 'attach', 'quickAttachment'],
    ['contact', 'contacts', 'quickContacts'],
    ['tag', 'tag', 'quickTag']
  ];

  const any = () => Object.values(active).some(Boolean);
  const visible = () => state.settings.quickFilterBar !== false;

  /** Search operators of the active filters ('' when none). */
  function ops() {
    return Object.keys(OPS).filter((k) => active[k]).map((k) => OPS[k]).join(' ');
  }

  /** Filters checked here: keep only the messages that pass them. */
  function apply(messages) {
    if (!active.contact && !active.tag) return messages;
    const tag = active.tag && active.tag !== '*' ? allTags().find((x) => x.id === active.tag) : null;
    return messages.filter((m) => {
      if (active.contact) {
        const from = String(m.from?.address || '').toLowerCase();
        if (!contactAddresses?.has(from)) return false;
      }
      if (active.tag === '*' && !(m.tags || []).length) return false;
      if (tag && !hasTag(m, tag)) return false;
      return true;
    });
  }

  /** Load (again) the addresses of the address book. */
  async function loadContacts() {
    const list = await guard(() => api.contacts()) || [];
    contactAddresses = new Set(list.flatMap((c) => (c.emails || []).map((e) => String(e.value || '').toLowerCase())));
  }

  /** The address book changed: the contact filter has to look again. */
  async function contactsChanged() {
    if (contactAddresses === null) return;
    await loadContacts();
    if (active.contact) renderList();
  }

  /** Show the bar (and the state of its chips). */
  function render() {
    const bar = $('#quick-filter');
    if (!bar) return;
    bar.classList.toggle('hidden', !visible());
    $('#btn-quick-filter')?.classList.toggle('active', visible() && any());
    $('#btn-quick-filter')?.setAttribute('aria-pressed', String(visible()));
    const tag = active.tag && active.tag !== '*' ? allTags().find((x) => x.id === active.tag) : null;
    bar.innerHTML = CHIPS.map(([key, ic, label]) => {
      const on = !!active[key];
      const text = key === 'tag' && on ? (tag ? tagName(tag) : t('quickAnyTag')) : t(label);
      const swatch = key === 'tag' && tag ? `<span class="tag-swatch" data-color="${esc(tag.color)}"></span>` : icon(ic);
      return `<button class="chip${on ? ' on' : ''}" data-filter="${key}" aria-pressed="${on}">${swatch}<span>${esc(text)}</span>${key === 'tag' ? icon('caretDown') : ''}</button>`;
    }).join('') + `<span class="spacer"></span><button class="icon-btn${any() ? '' : ' hidden'}" id="qf-clear" title="${esc(t('quickClear'))}">${icon('close')}</button>`;
    if (tag) applyTagColors(bar);
    bar.querySelectorAll('[data-filter]').forEach((b) => {
      b.onclick = (e) => (b.dataset.filter === 'tag' ? tagChoice(e, b) : toggle(b.dataset.filter));
    });
    $('#qf-clear', bar).onclick = () => clear(true);
  }

  /** Switch a filter on or off and show the list again. */
  async function toggle(key) {
    active[key] = !active[key];
    if (key === 'contact' && active.contact && contactAddresses === null) await loadContacts();
    changed(key in OPS);
  }

  /** The tag chip: a menu of the tags ("Any tag", each tag, "Off"). */
  function tagChoice(e, b) {
    const r = b.getBoundingClientRect();
    const pick = (id) => () => { active.tag = id; changed(false); };
    const items = [
      { icon: 'tag', label: t('quickAnyTag'), checked: active.tag === '*', action: pick('*') },
      ...allTags().map((tag) => ({ swatch: tag.color, label: tagName(tag), checked: active.tag === tag.id, action: pick(tag.id) }))
    ];
    if (active.tag) items.push('-', { icon: 'close', label: t('quickTagOff'), action: pick('') });
    contextMenu({ preventDefault() {}, target: b, clientX: r.left, clientY: r.bottom + 4 }, items);
  }

  /**
   * After a change: filters of the search load the list again (from the
   * server or the local index); the others only filter what is listed.
   */
  function changed(searchChanged) {
    render();
    if (searchChanged) loadMessages();
    else renderList();
  }

  /**
   * Clear all filters. `reload`: load the list again (when the search
   * filters were on); not needed when a new mailbox is opened anyway.
   */
  function clear(reload = false) {
    const hadOps = !!ops();
    const had = any();
    Object.assign(active, { unread: false, flagged: false, attachment: false, contact: false, tag: '' });
    render();
    if (reload && had) changed(hadOps);
  }

  /** Show or hide the bar (hiding also clears the filters). */
  async function setVisible(on) {
    const saved = await guard(() => api.saveSettings({ quickFilterBar: !!on }));
    if (saved) state.settings = saved;
    if (!on) clear(true);
    render();
  }

  return { ops, apply, render, clear, setVisible, toggle, contactsChanged, isActive: any, active };
})();
