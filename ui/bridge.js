'use strict';
/**
 * AUTEVICO Bureau Mails - bridge between the web interface and the Rust core.
 *
 * Every page loads this script first. It publishes `window.mails`, the one
 * object through which the interface talks to the core: each method sends a
 * request over Tauri's IPC to the single Rust command `api`, which dispatches
 * on the channel name (src-tauri/src/api.rs). Events from the core (new mail,
 * progress, menu commands ...) arrive through Tauri's event system.
 *
 * Errors are rethrown as plain objects {name:'MailsError', message, code,
 * vars}: `code` names a translatable text (shared/i18n.js), `vars` fills its
 * placeholders - the interface shows them in the user's language.
 *
 * The page never gets Tauri's raw APIs beyond what this file uses: the
 * capability file (src-tauri/capabilities/default.json) only grants the
 * core commands, so a compromised page could do no more than the interface
 * itself can.
 */
(function () {
  const tauri = window.__TAURI__;
  const core = tauri && tauri.core;
  // Events are received through the own window: then an event the core
  // sends to one window only (e.g. a menu command) reaches just that window,
  // and events sent to all windows still arrive everywhere.
  const events = tauri && tauri.webviewWindow && tauri.webviewWindow.getCurrentWebviewWindow();

  /**
   * Send one request to the core and unwrap the answer.
   * @param {string} channel e.g. 'mail:list'
   * @param  {...any} args JSON-serialisable arguments (undefined becomes null)
   */
  async function call(channel, ...args) {
    if (!core) throw { name: 'MailsError', message: 'The core is not reachable.', code: '', vars: null };
    try {
      return await core.invoke('api', { channel, args: args.map((a) => (a === undefined ? null : a)) });
    } catch (err) {
      const e = err && typeof err === 'object' ? err : { message: String(err) };
      throw { name: 'MailsError', message: String(e.message || e), code: e.code || '', vars: e.vars || null };
    }
  }

  /** Subscribe to an event of the core; the callback gets its payload. */
  function on(name, cb) {
    if (!events) return;
    events.listen(name, (e) => cb(e.payload)).catch(() => {});
  }

  /**
   * Hand files the user dropped onto the window (File objects) to the core.
   * A web page never learns where a dropped file lives, so its bytes are sent
   * once as a raw IPC body; the core keeps them in a private temporary folder
   * and answers with that path, which every other request can then use.
   * @param {FileList|File[]} files
   * @returns {Promise<string[]>} paths in the core's temporary folder
   */
  async function storeFiles(files) {
    const paths = [];
    for (const file of Array.from(files || [])) {
      const bytes = new Uint8Array(await file.arrayBuffer());
      const path = await core.invoke('store_file', bytes, {
        headers: { 'x-file-name': encodeURIComponent(file.name || 'file') }
      });
      if (path) paths.push(path);
    }
    return paths;
  }

  const hover = [];

  /**
   * Content-Security-Policy put into each message document. The message
   * frame is sandboxed without scripts; this policy additionally keeps
   * remote images, styles and fonts out until the user allows them.
   */
  function bodyPolicy(remote) {
    return [
      "default-src 'none'",
      `img-src data: ${remote ? 'https: http:' : ''}`.trim(),
      `style-src 'unsafe-inline'${remote ? ' https:' : ''}`,
      'font-src data:',
      "form-action 'none'",
      "base-uri 'none'"
    ].join('; ');
  }

  window.mails = {
    info: () => call('app:info'),
    guessProvider: (email) => call('app:guessProvider', email),
    discoverAccount: (email) => call('app:discoverAccount', email),
    notify: (title, body) => call('app:notify', title, body),
    openExternal: (url) => call('app:openExternal', url),
    setDefaultMail: () => call('app:setDefaultMail'),
    pendingMailto: () => call('app:pendingMailto'),
    setBadge: (count, overlay) => call('app:badge', count, overlay),
    portableChangePassword: (password) => call('portable:changePassword', password),
    getSettings: () => call('settings:get'),
    saveSettings: (s) => call('settings:save', s),
    listAccounts: () => call('accounts:list'),
    maskedList: (id) => call('masked:list', id),
    copyText: (text) => call('clipboard:write', text),
    maskedCreate: (id, info, opts) => call('masked:create', id, info, opts),
    maskedSetState: (id, maskedId, value, email) => call('masked:setState', id, maskedId, value, email),
    saveAccount: (a) => call('accounts:save', a),
    deleteAccount: (id) => call('accounts:delete', id),
    testAccount: (id) => call('accounts:test', id),
    setAccountGroups: (mapping) => call('accounts:setGroups', mapping),
    reorderAccounts: (ids) => call('accounts:reorder', ids),
    oauthSignIn: (provider, email, api) => call('accounts:oauth', provider, email, api),
    thunderbirdProfiles: () => call('accounts:thunderbirdProfiles'),
    importThunderbird: (profilePath) => call('accounts:importThunderbird', profilePath),
    folders: (id) => call('mail:folders', id),
    list: (id, folder, page, query) => call('mail:list', id, folder, page, query),
    get: (id, folder, uid, opts) => call('mail:get', id, folder, uid, opts),
    contactHistory: (accountIds, addresses) => call('mail:contactHistory', accountIds, addresses),
    setFlags: (id, folder, uid, flags) => call('mail:flags', id, folder, uid, flags),
    setTags: (id, folder, uid, add, remove) => call('mail:tags', id, folder, uid, add, remove),
    move: (id, folder, uid, target) => call('mail:move', id, folder, uid, target),
    remove: (id, folder, uid) => call('mail:delete', id, folder, uid),
    emptyTrash: (id, folder) => call('mail:emptyTrash', id, folder),
    hiddenNotes: () => call('notes:hidden'),
    hideNote: (key) => call('notes:hide', key),
    clearNotes: (prefix) => call('notes:clear', prefix),
    send: (id, message) => call('mail:send', id, message),
    saveDraft: (id, message, previous) => call('mail:saveDraft', id, message, previous),
    deleteDraft: (id, draft) => call('mail:deleteDraft', id, draft),
    draftAttachments: (id, folder, uid) => call('mail:draftAttachments', id, folder, uid),
    createFolder: (id, parent, name) => call('mail:createFolder', id, parent, name),
    renameFolder: (id, folder, name) => call('mail:renameFolder', id, folder, name),
    deleteFolder: (id, folder) => call('mail:deleteFolder', id, folder),
    exportFolder: (id, folder, name, format) => call('mail:exportFolder', id, folder, name, format),
    exportAccount: (id, name, format) => call('mail:exportAccount', id, name, format),
    exportCancel: () => call('mail:exportCancel'),
    importMessages: (id, folder, asFolder) => call('mail:importMessages', id, folder, asFolder),
    setOfflineFolder: (id, folder, on) => call('mail:setOfflineFolder', id, folder, on),
    offlineStatus: (id) => call('mail:offlineStatus', id),
    pickPst: () => call('pst:pick'),
    importPst: (accountId, plan) => call('pst:import', accountId, plan),
    cancelPst: () => call('pst:cancel'),
    closePst: () => call('pst:close'),
    saveAttachment: (id, folder, uid, index) => call('mail:saveAttachment', id, folder, uid, index),
    previewAttachment: (id, folder, uid, index) => call('mail:previewAttachment', id, folder, uid, index),
    saveAllAttachments: (id, folder, uid) => call('mail:saveAllAttachments', id, folder, uid),
    confirmRisk: (level, detail) => call('attachments:confirmRisk', level, detail),
    attachmentList: (items) => call('mail:attachmentList', items),
    saveAttachmentsTo: (items) => call('mail:saveAttachmentsTo', items),
    pickFiles: () => call('dialog:pickFiles'),
    filelinks: () => call('filelink:list'),
    saveFilelink: (service, secret) => call('filelink:save', service, secret),
    deleteFilelink: (id) => call('filelink:delete', id),
    uploadFilelink: (id, path) => call('filelink:upload', id, path),
    getVacation: (id, server) => call('vacation:get', id, server),
    setVacation: (id, form, server) => call('vacation:set', id, form, server),
    unsubscribe: (id, folder, uid) => call('mail:unsubscribe', id, folder, uid),
    pickImages: () => call('dialog:pickImages'),
    spellLanguages: () => call('spell:languages'),
    setSpellLanguages: (codes) => call('spell:set', codes),
    markSpam: (id, folder, uid, info) => call('mail:spam', id, folder, uid, info),
    notSpam: (id, folder, uid, info) => call('mail:notSpam', id, folder, uid, info),
    undoMove: (id, folder, uid, target, messageId) => call('mail:restore', id, folder, uid, target, messageId),
    answerReceipt: (id, folder, uid, send, texts) => call('mail:receipt', id, folder, uid, send, texts),
    smartList: (ids, kind, since, tag) => call('mail:smart', ids, kind, since, tag),
    openMainWindow: (view) => call('window:openMain', view),
    applyRules: (id) => call('rules:apply', id),
    cleanup: (id) => call('mail:cleanup', id),
    quota: (id) => call('mail:quota', id),
    contacts: () => call('contacts:list'),
    saveContact: (c) => call('contacts:save', c),
    deleteContacts: (uids) => call('contacts:delete', uids),
    suggestContacts: (text) => call('contacts:suggest', text),
    contactByEmail: (address) => call('contacts:byEmail', address),
    contactPhotos: () => call('contacts:photos'),
    contactDuplicates: () => call('contacts:duplicates'),
    mergeContacts: (uids, choice) => call('contacts:merge', uids, choice),
    markContactsDistinct: (uids) => call('contacts:distinct', uids),
    pickContactPhoto: () => call('contacts:pickPhoto'),
    addContacts: (people) => call('contacts:add', people),
    importContacts: () => call('contacts:import'),
    exportContacts: (format, uids) => call('contacts:export', format, uids),
    contactsFromAccount: (id, opts) => call('contacts:fromAccount', id, opts),
    syncContacts: () => call('contacts:sync'),
    linkContacts: (id, opts) => call('contacts:link', id, opts),
    unlinkContacts: (id) => call('contacts:unlink', id),
    contactLinks: () => call('contacts:links'),
    syncContactLinks: () => call('contacts:syncLinks'),
    cachedFolders: (id) => call('cache:folders', id),
    cachedList: (id, folder) => call('cache:list', id, folder),
    searchAll: (ids, query) => call('cache:search', ids, query),
    cacheStats: () => call('cache:stats'),
    clearCache: () => call('cache:clear'),
    systemSearchInfo: () => call('syssearch:info'),
    updateSystemSearch: () => call('syssearch:update'),
    openSystemSearchFolder: () => call('syssearch:open'),
    printMessage: (html, mode, title) => call('mail:print', html, mode, title),
    openMessageWindow: (id, folder, uid) => call('window:openMessage', id, folder, uid),
    composeFor: (kind, id, folder, uid, selection) => call('window:compose', kind, id, folder, uid, selection),
    backup: () => call('backup:export'),
    restore: () => call('backup:import'),
    scheduleSend: (id, message, at, opts) => call('schedule:send', id, message, at, opts),
    takeBackSend: (jobId) => call('schedule:takeBack', jobId),
    snooze: (id, folder, uid, at, info) => call('schedule:snooze', id, folder, uid, at, info),
    scheduledList: () => call('schedule:list'),
    cancelScheduled: (jobId) => call('schedule:cancel', jobId),
    checkUpdates: () => call('update:check'),
    downloadUpdate: () => call('update:download'),
    installUpdate: () => call('update:install'),
    cryptoOverview: (accountId) => call('crypto:overview', accountId),
    cryptoGenerate: (accountId) => call('crypto:generate', accountId),
    cryptoSetPrefs: (accountId, prefs) => call('crypto:setPrefs', accountId, prefs),
    cryptoRemoveOwn: (id) => call('crypto:removeOwn', id),
    cryptoPickOwn: () => call('crypto:pickOwn'),
    cryptoImportOwn: (accountId, token, password) => call('crypto:importOwn', accountId, token, password),
    cryptoExportPublic: (id) => call('crypto:exportPublic', id),
    cryptoExportSecret: (id, passphrase) => call('crypto:exportSecret', id, passphrase),
    cryptoPeers: (emails) => call('crypto:peers', emails),
    cryptoImportPeers: () => call('crypto:importPeers'),
    cryptoAuthorities: () => call('crypto:authorities'),
    cryptoPickAuthority: () => call('crypto:pickAuthority'),
    cryptoTrustAuthority: (token) => call('crypto:trustAuthority', token),
    cryptoRemoveAuthority: (fingerprint) => call('crypto:removeAuthority', fingerprint),
    cryptoRemovePeer: (email, type) => call('crypto:removePeer', email, type),
    cryptoVerifyPeer: (email, type, verified) => call('crypto:verifyPeer', email, type, verified),
    cryptoPlan: (accountId, recipients, lookup) => call('crypto:plan', accountId, recipients, lookup),
    cryptoImportAttachmentKey: (id, folder, uid, index) => call('crypto:importAttachmentKey', id, folder, uid, index),

    /* ---- messages shown in a frame ---- */

    /**
     * Prepare a message document for the reading frame (render.js
     * showInFrame): the policy above goes first into its head, before any
     * markup of the message could take effect.
     */
    viewBody: async (html, remote) => {
      const meta = `<meta http-equiv="Content-Security-Policy" content="${bodyPolicy(remote)}">` +
        '<meta name="referrer" content="no-referrer">';
      const doc = String(html);
      return /<head[^>]*>/i.test(doc) ? doc.replace(/<head[^>]*>/i, (m) => m + meta) : meta + doc;
    },
    /** Text the user marked in the message frame ({html, text}) or null. */
    bodySelection: async () => {
      const frame = document.querySelector('#msg-body');
      let sel = null;
      try { sel = frame && frame.contentDocument && frame.contentDocument.getSelection(); } catch { sel = null; }
      if (!sel || sel.isCollapsed || !sel.rangeCount || !sel.toString().trim()) return null;
      const box = document.createElement('div');
      for (let i = 0; i < sel.rangeCount; i++) box.appendChild(sel.getRangeAt(i).cloneContents());
      return { html: box.innerHTML.slice(0, 2000000), text: sel.toString().slice(0, 1000000) };
    },
    /** A link in a message was clicked: browser, composer or warning. */
    openLink: (url) => call('app:openLink', url),
    /** Pointer moved onto (url) or off ('') a link in a message frame. */
    linkHover: (url) => { for (const cb of hover) cb(String(url || '')); },
    onLinkHover: (cb) => { hover.push(cb); },

    /** Messages are dragged out of the list: the core starts a native file drag. */
    dragMessages: (refs) => { call('drag:messages', refs).catch(() => {}); },

    /* ---- files dropped onto the window ---- */

    importDropped: async (id, folder, files) => call('mail:importDropped', id, folder, await storeFiles(files)),
    droppedFiles: async (files) => call('files:info', await storeFiles(files)),

    /* ---- events of the core ---- */

    onOfflineProgress: (cb) => on('offline:progress', cb),
    onFilelinkProgress: (cb) => on('filelink:progress', cb),
    onContactLinks: (cb) => on('contacts:links', () => cb()),
    onContactsChanged: (cb) => on('contacts:changed', () => cb()),
    onUpdate: (cb) => on('update', cb),
    onMailChanged: (cb) => on('mail:changed', cb),
    onStateChanged: (cb) => on('state:changed', () => cb()),
    onOffline: (cb) => on('mail:offline', cb),
    onScheduled: (cb) => on('scheduled', cb),
    onMailto: (cb) => on('mailto', cb),
    onComposeFor: (cb) => on('composeFor', cb),
    onProgress: (cb) => on('progress', cb),
    onPstProgress: (cb) => on('pst:progress', cb),
    onMenu: (cb) => on('menu', cb),

    /** Which platform the interface runs on: windows, macos, linux, ios, android. */
    platform: () => call('app:platform')
  };

  /*
   * The window follows the page: its title is the document's title (the
   * folder shown, the message's subject), and window.close() closes it.
   */
  const win = tauri && tauri.window && tauri.window.getCurrentWindow();
  if (win) {
    const syncTitle = () => { if (document.title) win.setTitle(document.title).catch(() => {}); };
    const watchTitle = () => {
      syncTitle();
      const head = document.head || document.documentElement;
      new MutationObserver(syncTitle).observe(head, { subtree: true, childList: true, characterData: true });
    };
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', watchTitle);
    else watchTitle();
    window.close = () => { win.close().catch(() => {}); };
  }

  /* The portable start window (portable.html) needs only two requests. */
  window.portableStart = {
    state: () => call('portable:state'),
    submit: (req) => call('portable:submit', req)
  };
})();
