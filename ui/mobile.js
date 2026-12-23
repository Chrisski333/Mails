'use strict';
/**
 * One-column layout for phones (and narrow windows).
 *
 * On a wide screen the main window shows three columns side by side:
 * mailboxes, message list and reading pane. A phone has room for one, so
 * there the window shows one column at a time, like the mail apps of iOS
 * and Android:
 *
 *   mailboxes  --(tap a mailbox)-->  message list  --(tap a message)-->  message
 *
 * The back buttons (and the back gesture / back button of Android, through
 * the browser history) go the other way. Which column is shown is kept in
 * the `data-view` attribute of <body> ("side", "list" or "reader"); the
 * style sheet hides the others while the window is narrow
 * (`body.narrow`). On a wide window nothing changes.
 *
 * app.js tells this module when a mailbox or a message was opened
 * (Mobile.showList / Mobile.showReader); everything else happens here.
 */
(function (root) {
  /** Width below which one column is shown (CSS pixels). */
  const NARROW = 760;
  const query = root.matchMedia(`(max-width: ${NARROW}px)`);
  const order = ['side', 'list', 'reader'];

  /** Is the one-column layout in use? */
  function narrow() {
    return query.matches;
  }

  /** Set while a back button undoes its own history entry. */
  let ownBack = false;

  /**
   * Show a column. A step forward adds an entry to the browser history, so
   * the system's back gesture leads back; a step back by a button takes
   * that entry away again (when there is one).
   */
  function show(view, fromHistory = false) {
    const body = document.body;
    const before = body.dataset.view || 'list';
    if (before === view) return;
    body.dataset.view = view;
    if (!narrow() || fromHistory) return;
    if (order.indexOf(view) > order.indexOf(before)) history.pushState({ view }, '');
    else if (history.state && history.state.view) {
      ownBack = true;
      history.back();
    }
  }

  /** Back one column (back buttons). */
  function back() {
    const view = document.body.dataset.view;
    if (view === 'reader') show('list');
    else if (view === 'list') show('side');
  }

  /** The system's back (Android back button, back gesture): one column back. */
  function systemBack() {
    if (ownBack) {
      ownBack = false;
      return;
    }
    const view = document.body.dataset.view;
    show(view === 'reader' ? 'list' : 'side', true);
  }

  function apply() {
    document.body.classList.toggle('narrow', narrow());
  }

  function init() {
    document.body.dataset.view = document.body.dataset.view || 'list';
    apply();
    query.addEventListener('change', apply);
    // The system's back (Android back button, iOS edge swipe in the web view).
    root.addEventListener('popstate', systemBack);
    document.getElementById('btn-back-side')?.addEventListener('click', back);
    document.getElementById('btn-back-list')?.addEventListener('click', back);
    for (const el of document.querySelectorAll('.mobile-back')) el.addEventListener('click', back);
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();

  root.Mobile = {
    narrow,
    /** A mailbox was opened: its list comes into view. */
    showList: () => show('list'),
    /** A message was opened: the reading pane comes into view. */
    showReader: () => show('reader'),
    back
  };
})(window);
