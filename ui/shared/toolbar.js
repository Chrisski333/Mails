/**
 * The customisable toolbar of the reading pane (like Firefox's "Customize
 * toolbar"): which actions are buttons in the toolbar, which are entries of
 * the "More actions" menu, in which order, and where separators stand.
 *
 * The layout is saved in the settings as
 *   readerToolbar: { bar: [id | 'sep', ...], more: [id | 'sep', ...], known: [id, ...] }
 * An action in neither list is unused (it lies in the palette of the
 * editor). `known` lists the actions that existed when the layout was
 * saved: an action added by a later version of Mails is put at its
 * default place instead of being treated as removed by the user.
 *
 * Plain data and pure functions, shared by the core (store.rs
 * cleans the saved layout with them), the window (renderer/toolbar.js) and
 * the unit tests.
 */
(function (root) {
  'use strict';

  /** Separator ("—" in the toolbar, a line in the menu); may occur any number of times. */
  const SEP = 'sep';

  /**
   * The actions. `act` is the action of app.js messageAction; `label` the
   * translation key; `text`: the button also shows its label (as "Reply"
   * always did); `danger`: shown in red. The spam action shows "Spam" or
   * "Not spam", depending on the folder of the message.
   */
  const ITEMS = [
    { id: 'reply', icon: 'reply', label: 'reply', text: true },
    { id: 'replyAll', icon: 'replyAll', label: 'replyAll' },
    { id: 'forward', icon: 'forward', label: 'forward' },
    { id: 'flag', icon: 'flag', label: 'flag' },
    { id: 'tag', icon: 'tag', label: 'tags' },
    { id: 'unread', icon: 'unread', label: 'markUnread' },
    { id: 'snooze', icon: 'clock', label: 'snooze' },
    { id: 'archive', icon: 'archive', label: 'archive' },
    { id: 'spam', icon: 'junk', label: 'markSpam' },
    { id: 'move', icon: 'move', label: 'moveToFolder' },
    { id: 'delete', icon: 'trash', label: 'delete', danger: true },
    { id: 'print', icon: 'print', label: 'print' },
    { id: 'savePdf', icon: 'pdf', label: 'savePdf' },
    { id: 'openWindow', icon: 'window', label: 'openInWindow' },
    { id: 'addSender', icon: 'personAdd', label: 'addToContacts' },
    { id: 'block', icon: 'block', label: 'blockSender' }
  ];
  const IDS = ITEMS.map((x) => x.id);

  /** The layout of Mails up to 3.3.2 (and after "Restore default"). */
  const DEFAULT = {
    bar: ['reply', 'replyAll', 'forward', 'flag', 'tag', 'unread', 'snooze', 'archive', 'spam', 'move', 'delete'],
    more: ['print', 'savePdf', SEP, 'openWindow', SEP, 'addSender', 'block']
  };

  /**
   * A clean layout from saved (or broken) data: known actions only, each
   * at most once; at most 50 separators; new actions at their default place.
   */
  function clean(raw) {
    const src = raw && typeof raw === 'object' ? raw : null;
    if (!src || (!Array.isArray(src.bar) && !Array.isArray(src.more))) {
      return { bar: [...DEFAULT.bar], more: [...DEFAULT.more], known: [...IDS] };
    }
    const seen = new Set();
    let seps = 0;
    const list = (a) => (Array.isArray(a) ? a : []).filter((id) => {
      if (id === SEP) return ++seps <= 50;
      if (typeof id !== 'string' || !IDS.includes(id) || seen.has(id)) return false;
      seen.add(id);
      return true;
    });
    const bar = list(src.bar);
    const more = list(src.more);
    const known = new Set((Array.isArray(src.known) ? src.known : IDS).filter((id) => IDS.includes(id)));
    // Actions this layout has never seen go where the default puts them.
    for (const id of IDS) {
      if (known.has(id) || seen.has(id)) continue;
      (DEFAULT.bar.includes(id) ? bar : more).push(id);
    }
    return { bar, more, known: [...IDS] };
  }

  /** Actions in neither list (the palette of the editor). */
  function unused(layout) {
    const used = new Set([...layout.bar, ...layout.more]);
    return IDS.filter((id) => !used.has(id));
  }

  /**
   * Separators as they are shown: none at the start or the end and never
   * two in a row (an empty group between them shows nothing).
   */
  function tidy(list) {
    const out = [];
    for (const id of list) {
      if (id === SEP && (!out.length || out[out.length - 1] === SEP)) continue;
      out.push(id);
    }
    while (out[out.length - 1] === SEP) out.pop();
    return out;
  }

  /**
   * Move an entry. `from`/`to` are 'bar', 'more' or 'palette'; `index` the
   * position in the source list (ignored for the palette), `at` the
   * position in the target list (end when missing). A separator dragged
   * from the palette is a new one; one dropped onto the palette is removed,
   * as is any action (it becomes unused).
   * @returns {object} the new layout (the old one is not changed)
   */
  function move(layout, { id, from, index, to, at }) {
    const next = { bar: [...layout.bar], more: [...layout.more], known: [...(layout.known || IDS)] };
    if (id !== SEP && !IDS.includes(id)) return next;
    let pos = at;
    if (from === 'bar' || from === 'more') {
      const src = next[from];
      const i = Number.isInteger(index) && src[index] === id ? index : src.indexOf(id);
      if (i < 0) return next;
      src.splice(i, 1);
      // Moving to the right in the same list: the gap left behind shifts it.
      if (from === to && Number.isInteger(pos) && pos > i) pos--;
    } else if (id !== SEP) {
      // From the palette: an action that is not unused cannot come from there.
      if (next.bar.includes(id) || next.more.includes(id)) return next;
    }
    if (to === 'bar' || to === 'more') {
      const dst = next[to];
      dst.splice(Number.isInteger(pos) ? Math.max(0, Math.min(pos, dst.length)) : dst.length, 0, id);
    }
    return clean(next);
  }

  const api = { SEP, ITEMS, IDS, DEFAULT, clean, unused, tidy, move };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.MailToolbar = api;
})(typeof window !== 'undefined' ? window : globalThis);
