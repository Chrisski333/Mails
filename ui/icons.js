'use strict';
/**
 * Mails icon set.
 *
 * A small, self-made set of line icons drawn on a 24×24 grid with a 1.8px
 * stroke. They use `currentColor`, so they adapt automatically to the text
 * colour of the element they are placed in (e.g. white on the accent colour,
 * light grey in dark mode). No emoji or third-party icon fonts are used.
 *
 * Usage: `icon('reply')` returns an SVG string ready to be inserted into
 * markup produced by the application itself (never by message content).
 */
(function (root) {
  /** Path data per icon name. Multiple shapes are separated into an array. */
  const PATHS = {
    // Two sliders: advanced search (search dialog)
    tune: ['M4 7h9', 'M17 7h3', 'M15 5v4', 'M4 17h3', 'M11 17h9', 'M9 15v4'],
    // Two overlapping person cards: duplicate contacts
    duplicate: ['M8 4h10a2 2 0 0 1 2 2v10', 'M4 8h10a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2z', 'M10 13.5a1.5 1.5 0 1 0 0-3 1.5 1.5 0 0 0 0 3z', 'M7 18a3 3 0 0 1 6 0'],
    // Sheet with lines and a corner: message template
    template: ['M6 3h9l4 4v14H6z', 'M15 3v4h4', 'M9 11h7', 'M9 14h7', 'M9 17h4'],
    // Pencil on a sheet: compose a new message
    compose: ['M4 20h4l10.5-10.5a2.1 2.1 0 0 0-3-3L5 17v3z', 'M13.5 7.5l3 3', 'M12 20h8'],
    // Circular arrow: get new mail
    refresh: ['M20 11a8 8 0 1 0-2.3 5.7', 'M20 5v6h-6'],
    // Cloud with an up arrow: send an attachment as a link
    cloud: ['M7 18a4.5 4.5 0 0 1-.6-9 6 6 0 0 1 11.6 1.5A3.8 3.8 0 0 1 17.5 18', 'M12 20v-7', 'M9.5 15.5L12 13l2.5 2.5'],
    // Question mark in a circle: help
    help: ['M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z', 'M9.5 9.5a2.5 2.5 0 1 1 3.5 2.3c-.6.3-1 .9-1 1.6v.6', 'M12 17h.01'],
    // Plus sign: add
    add: ['M12 5v14', 'M5 12h14'],
    // Gear: settings
    settings: [
      'M12 15.2a3.2 3.2 0 1 0 0-6.4 3.2 3.2 0 0 0 0 6.4z',
      'M19.4 13.5l1.6 1.2-2 3.4-1.9-.7a7.6 7.6 0 0 1-2 1.2L14.8 21h-4l-.3-2.4a7.6 7.6 0 0 1-2-1.2l-1.9.7-2-3.4 1.6-1.2a7.4 7.4 0 0 1 0-2.4L4.6 9.9l2-3.4 1.9.7a7.6 7.6 0 0 1 2-1.2L10.8 3h4l.3 2.4a7.6 7.6 0 0 1 2 1.2l1.9-.7 2 3.4-1.6 1.2a7.4 7.4 0 0 1 0 2.4z'
    ],
    // Curved arrow left: reply
    reply: ['M9 7l-5 5 5 5', 'M4 12h10a6 6 0 0 1 6 6v1'],
    // Double curved arrow: reply all
    replyAll: ['M11 7l-5 5 5 5', 'M7 7l-5 5 5 5', 'M6 12h8a6 6 0 0 1 6 6v1'],
    // Curved arrow right: forward
    forward: ['M15 7l5 5-5 5', 'M20 12H10a6 6 0 0 0-6 6v1'],
    // Pennant flag
    flag: ['M5 21V4', 'M5 4h11l-2 4 2 4H5'],
    // Envelope with dot: mark as unread
    unread: ['M3 7h12', 'M3 7v11h16v-6', 'M3 7l8 6 4-3', 'M19.5 7.5a2.5 2.5 0 1 0 0-.01z'],
    // Waste bin: delete / trash folder
    trash: ['M4 7h16', 'M9 7V4h6v3', 'M6 7l1 13h10l1-13', 'M10 11v6', 'M14 11v6'],
    // Tray with arrow down: inbox
    inbox: ['M3 13h5l1.5 3h5l1.5-3h5', 'M3 13l3-8h12l3 8v6H3z', 'M12 4v6', 'M9.5 7.5L12 10l2.5-2.5'],
    // Paper plane: sent
    sent: ['M21 3L10 14', 'M21 3l-7 18-4-7-7-4z'],
    // Document with pencil line: drafts
    drafts: ['M14 3H6v18h12V7z', 'M14 3v4h4', 'M9 13h6', 'M9 17h4'],
    // Shield with exclamation: junk
    junk: ['M12 3l8 3v6c0 4.5-3.4 8-8 9-4.6-1-8-4.5-8-9V6z', 'M12 8v5', 'M12 16.5v.01'],
    // Box: archive
    archive: ['M3 4h18v4H3z', 'M5 8v12h14V8', 'M10 12h4'],
    // Folder
    folder: ['M3 6h6l2 2h10v11H3z'],
    // Stack of envelopes: all mail / unified inbox
    all: ['M3 8h18v12H3z', 'M3 8l9 6 9-6', 'M6 5h12'],
    unified: ['M3 9h14v11H3z', 'M3 9l7 5 7-5', 'M7 6h14v11'],
    // Paper clip: attachments
    attach: ['M20 11.5l-8.2 8.2a5 5 0 0 1-7.1-7.1l8.5-8.5a3.3 3.3 0 0 1 4.7 4.7l-8.4 8.4a1.7 1.7 0 0 1-2.4-2.4l7.7-7.7'],
    // Small pen: edit
    edit: ['M4 20h4L19 9l-4-4L4 16z'],
    // Cross: close / remove
    close: ['M6 6l12 12', 'M18 6L6 18'],
    // Magnifier: search
    search: ['M10.5 17a6.5 6.5 0 1 0 0-13 6.5 6.5 0 0 0 0 13z', 'M15.5 15.5L20 20'],
    // Sheet with a folded corner and an envelope flap: a message file (.eml)
    eml: ['M6 3h8l4 4v14H6z', 'M14 3v4h4', 'M9 12h6v5H9z', 'M9 12l3 2.5 3-2.5'],
    // Three stacked cards: account groups
    groups: ['M4 5h16v4H4z', 'M4 11h16v4H4z', 'M4 17h10'],
    // Arrow pointing up out of a tray: update
    update: ['M12 3v10', 'M8 7l4-4 4 4', 'M5 13v6h14v-6'],
    // Key: sign in
    key: ['M8 15a4 4 0 1 0 0-8 4 4 0 0 0 0 8z', 'M11 11h10', 'M18 11v3', 'M15 11v2'],
    // Down arrow into tray: save / download
    download: ['M12 4v11', 'M7.5 10.5L12 15l4.5-4.5', 'M4 19h16'],
    // Clock: send later, snooze ("remind me"), snoozed folder
    clock: ['M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z', 'M12 7v5l3 2'],
    // Text formatting (rich-text editor)
    bold: ['M7 4h6a4 4 0 0 1 0 8H7z', 'M7 12h7a4 4 0 0 1 0 8H7z'],
    italic: ['M10 4h8', 'M6 20h8', 'M14 4l-4 16'],
    underline: ['M7 4v7a5 5 0 0 0 10 0V4', 'M5 20h14'],
    strike: ['M5 12h14', 'M16.5 7.5C16 5.5 14.2 4 12 4 9.5 4 7.5 5.5 7.5 7.5c0 1.6 1 2.6 2.7 3.4', 'M8 16.5c.5 2 2.2 3.5 4.5 3.5 2.6 0 4.5-1.6 4.5-3.6 0-.8-.2-1.5-.7-2'],
    listUl: ['M9 6h11', 'M9 12h11', 'M9 18h11', 'M4.5 6v.01', 'M4.5 12v.01', 'M4.5 18v.01'],
    listOl: ['M10 6h10', 'M10 12h10', 'M10 18h10', 'M4 5l1.5-1v5', 'M3.5 14.5a1.5 1.5 0 1 1 2.3 1.2L3.5 19H6'],
    quote: ['M5 6v12', 'M9 8h10', 'M9 12h10', 'M9 16h6'],
    link: ['M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1', 'M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1'],
    clearFormat: ['M6 4h12', 'M12 4l-3 16', 'M15 14l6 6', 'M21 14l-6 6'],
    // Keyboard: shortcut overview
    keyboard: ['M3 6h18v12H3z', 'M7 10h.01', 'M11 10h.01', 'M15 10h.01', 'M7 14h10'],
    // Folder with plus: new folder
    folderAdd: ['M3 6h6l2 2h10v11H3z', 'M12 11v5', 'M9.5 13.5h5'],
    // Arrow into / out of a box: import / export
    import: ['M12 3v11', 'M8 10l4 4 4-4', 'M4 15v5h16v-5'],
    export: ['M12 14V3', 'M8 7l4-4 4 4', 'M4 15v5h16v-5'],
    // Eye: preview
    eye: ['M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12z', 'M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z'],
    // Checked envelope: mark as read
    read: ['M3 7h18v11H3z', 'M3 7l9 6 9-6'],
    // Chevron: thread disclosure
    chevron: ['M9 6l6 6-6 6'],
    // Chevron pointing down: arrow of a split button (more choices)
    caretDown: ['M7 10l5 5 5-5'],
    // Three dots: more actions
    more: ['M5 12h.01', 'M12 12h.01', 'M19 12h.01'],
    // Printer: print
    print: ['M7 9V3h10v6', 'M7 17H4v-8h16v8h-3', 'M7 14h10v7H7z'],
    // Sheet with folded corner and "PDF" bar: save as PDF
    pdf: ['M6 3h8l4 4v14H6z', 'M14 3v4h4', 'M9 13h6', 'M9 17h4'],
    // Window with arrow: open in a new window
    window: ['M14 4h6v6', 'M20 4l-8 8', 'M18 14v6H4V6h6'],
    // Shield: tracking protection
    shield: ['M12 3l8 3v6c0 4.5-3.4 8-8 9-4.6-1-8-4.5-8-9V6z', 'M9 12l2 2 4-4'],
    // Badge with check mark: verified sender
    verified: ['M12 3l2.4 1.8 3-.2.9 2.9 2.5 1.7-1 2.8 1 2.8-2.5 1.7-.9 2.9-3-.2L12 21l-2.4-1.8-3 .2-.9-2.9-2.5-1.7 1-2.8-1-2.8 2.5-1.7.9-2.9 3 .2z', 'M8.5 12l2.5 2.5 4.5-5'],
    // Closed padlock: encrypted message / encrypt
    lock: ['M6 11h12v10H6z', 'M8.5 11V7.5a3.5 3.5 0 0 1 7 0V11', 'M12 15v2.5'],
    // Open padlock: not encrypted
    unlock: ['M6 11h12v10H6z', 'M8.5 11V7.5a3.5 3.5 0 0 1 6.8-1.2', 'M12 15v2.5'],
    // Seal with ribbon: digital signature
    seal: ['M12 3a6 6 0 1 0 0 12 6 6 0 0 0 0-12z', 'M9.5 9l1.8 1.8L14.8 7.5', 'M8.5 14l-1.5 7 5-2.5 5 2.5-1.5-7'],
    // Triangle with exclamation mark: warning
    warning: ['M12 3l10 18H2z', 'M12 10v5', 'M12 18v.01'],
    // Box with arrow: backup / restore
    backup: ['M4 7h16v13H4z', 'M3 4h18v3H3z', 'M12 10v7', 'M9 14l3 3 3-3'],
    // Tray with arrow into it: not spam (back to the inbox)
    notJunk: ['M4 14h4l1.5 3h5l1.5-3h4', 'M4 14l2-9h12l2 9v6H4z', 'M12 7v6', 'M9 10l3 3 3-3'],
    // Folder with arrow: move to a folder
    move: ['M3 6h6l2 2h10v11H3z', 'M10 13.5h7', 'M14 10.5l3 3-3 3'],
    // Two stacked folders: search in all folders
    folders: ['M7 8h5l1.5 1.5H21V19H7z', 'M3 5h5l1.5 1.5H17', 'M3 5v11h4'],
    // Cloud with a slash: no connection
    offline: ['M7 18h10a4 4 0 0 0 .8-7.9A6 6 0 0 0 6.3 9 4.5 4.5 0 0 0 7 18z', 'M4 4l16 16'],
    // Exclamation mark: high priority
    priorityHigh: ['M12 4v10', 'M12 19v.01'],
    // Arrow down: low priority
    priorityLow: ['M12 5v14', 'M7 14l5 5 5-5'],
    // Open book with a person: address book
    contacts: ['M5 3h13a1 1 0 0 1 1 1v16a1 1 0 0 1-1 1H5z', 'M3 7h3', 'M3 12h3', 'M3 17h3', 'M12 11.5a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5z', 'M8 17c.6-2.2 2.1-3.3 4-3.3s3.4 1.1 4 3.3'],
    // Person with a plus: add to the address book
    personAdd: ['M10 11a4 4 0 1 0 0-8 4 4 0 0 0 0 8z', 'M3 21c.8-4 3.4-6 7-6 1.6 0 3 .4 4 1.1', 'M18 14v6', 'M15 17h6'],
    // Circle with a slash: block a sender
    block: ['M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z', 'M5.6 5.6l12.8 12.8'],
    // Arrow turning back: undo
    undo: ['M9 14L4 9l5-5', 'M4 9h10a6 6 0 0 1 0 12h-3'],
    // Funnel: rules / filters
    rules: ['M3 4h18l-7 8.5V19l-4 2v-8.5z'],
    // Sparkle: smart mailboxes
    smart: ['M12 3l1.8 5.2L19 10l-5.2 1.8L12 17l-1.8-5.2L5 10l5.2-1.8z', 'M19 15l.8 2.2L22 18l-2.2.8L19 21l-.8-2.2L16 18l2.2-.8z'],
    // Sun: today
    today: ['M12 16a4 4 0 1 0 0-8 4 4 0 0 0 0 8z', 'M12 2v2', 'M12 20v2', 'M4.9 4.9l1.4 1.4', 'M17.7 17.7l1.4 1.4', 'M2 12h2', 'M20 12h2', 'M4.9 19.1l1.4-1.4', 'M17.7 6.3l1.4-1.4'],
    // Envelope with check mark: read receipt
    receipt: ['M3 6h18v12H3z', 'M3 7l9 6 9-6', 'M14 17l2 2 4-4'],
    // Two arrows in a circle: synchronise
    sync: ['M4 12a8 8 0 0 1 13.7-5.7L20 8.5', 'M20 4v4.5h-4.5', 'M20 12a8 8 0 0 1-13.7 5.7L4 15.5', 'M4 20v-4.5h4.5'],
    // Broom: clean up old messages
    cleanup: ['M14 3l-4 8', 'M6 11h10l2 10H4z', 'M9 15v6', 'M13 15v6'],
    // Magnifier with a plus: saved search
    savedSearch: ['M10.5 17a6.5 6.5 0 1 0 0-13 6.5 6.5 0 0 0 0 13z', 'M15.5 15.5L21 21', 'M10.5 7.5v6', 'M7.5 10.5h6'],
    // Tag: a price-tag label (coloured tags on messages)
    tag: ['M3 4v7.2a1 1 0 0 0 .3.7l9 9a1 1 0 0 0 1.4 0l7.2-7.2a1 1 0 0 0 0-1.4l-9-9A1 1 0 0 0 11.2 3H4a1 1 0 0 0-1 1z', 'M7.5 7.5h.01'],
    // Check mark (a set tag in a menu)
    check: ['M5 12.5l4.5 4.5L19 7.5'],
    // Suitcase: away (out-of-office reply)
    away: ['M4 8h16v11H4z', 'M9 8V5.5A1.5 1.5 0 0 1 10.5 4h3A1.5 1.5 0 0 1 15 5.5V8', 'M4 13h16'],
    // Triangle: play audio or video
    play: ['M7 4.5v15l12-7.5z'],
    // Envelope with a minus sign: unsubscribe from a newsletter
    unsubscribe: ['M3 6h13v11H3z', 'M3 6l6.5 5.5L16 6', 'M17 15h5'],
    // Lines of falling length with an arrow: sort a list
    sort: ['M4 6h9', 'M4 12h6', 'M4 18h3', 'M17 5v14', 'M14 16l3 3 3-3'],
    // Arrows up and down: move an entry in a list
    arrowUp: ['M12 19V5', 'M6 11l6-6 6 6'],
    arrowDown: ['M12 5v14', 'M6 13l6 6 6-6'],
    // Arrows left and right: move a button in the toolbar (edit mode)
    arrowLeft: ['M19 12H5', 'M11 6l-6 6 6 6'],
    arrowRight: ['M5 12h14', 'M13 6l6 6-6 6'],
    // Vertical bar between two dots: a toolbar separator
    separator: ['M12 4v16', 'M6 12h.01', 'M18 12h.01'],
    // Funnel: quick filter of the message list
    filter: ['M4 5h16l-6 7.5V19l-4 2v-8.5z'],
    // Mask: masked (disposable) e-mail address
    mask: ['M3 8c3-1.5 6-1.5 9 0 3-1.5 6-1.5 9 0v3c0 4-3 7-6 7-1.6 0-2.4-1-3-2-.6 1-1.4 2-3 2-3 0-6-3-6-7z', 'M7 11.5h2.5', 'M14.5 11.5H17'],
    // USB stick: portable mode
    usb: ['M9 3h6v5H9z', 'M7 8h10v9a4 4 0 0 1-4 4h-2a4 4 0 0 1-4-4z', 'M11 5h.01', 'M13 5h.01'],
    // Picture: a framed landscape (insert an image into the text)
    image: ['M5 4h14a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1z', 'M8.5 10a1.5 1.5 0 1 0 0-3 1.5 1.5 0 0 0 0 3z', 'M20 15l-5-5L5 20'],
    // Grid: insert a table
    table: ['M4 5h16v14H4z', 'M4 10h16', 'M4 15h16', 'M10 5v14'],
    // Table with a plus at the bottom: add a row
    rowAdd: ['M4 4h16v9H4z', 'M4 8.5h16', 'M12 16v5', 'M9.5 18.5h5'],
    // Table with a plus at the side: add a column
    colAdd: ['M4 4h9v16H4z', 'M8.5 4v16', 'M16 12h5', 'M18.5 9.5v5'],
    // Table with a cross below: delete a row
    rowRemove: ['M4 4h16v9H4z', 'M4 8.5h16', 'M10 16.5l4 4', 'M14 16.5l-4 4'],
    // Table with a cross at the side: delete a column
    colRemove: ['M4 4h9v16H4z', 'M8.5 4v16', 'M16 10l4 4', 'M20 10l-4 4'],
    // Letter "T" in a frame: plain text (no formatting)
    plainText: ['M5 4h14a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1z', 'M8 8h8', 'M12 8v9'],
    // "abc" with a check mark: spelling
    spell: ['M3 13l2.5-7 2.5 7', 'M3.8 11h3.4', 'M10 6v7h2.2a1.8 1.8 0 0 0 0-3.6H10', 'M19 7.2a3 3 0 1 0 0 4.6', 'M9 18l2.5 2.5L17 15'],
    // Person: a contact
    person: ['M12 11a4 4 0 1 0 0-8 4 4 0 0 0 0 8z', 'M4 21c.8-4 3.8-6 8-6s7.2 2 8 6'],
    // Several persons: a contact list
    people: ['M9 11a4 4 0 1 0 0-8 4 4 0 0 0 0 8z', 'M2 21c.8-4 3.4-6 7-6s6.2 2 7 6', 'M16 3.3a4 4 0 0 1 0 7.4', 'M19 15.5c1.6.9 2.6 2.7 3 5.5']
  };

  /**
   * Build the SVG markup for an icon.
   * @param {string} name icon name (see PATHS)
   * @param {string} [cls] extra CSS class
   */
  function icon(name, cls = '') {
    const d = PATHS[name] || PATHS.folder;
    return `<svg class="icon ${cls}" viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor"
      stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">${d.map((p) => `<path d="${p}"/>`).join('')}</svg>`;
  }

  root.icon = icon;
})(window);
