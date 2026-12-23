# AUTEVICO Bureau Mails

A mail program for **Windows, macOS, Linux, iOS/iPadOS and Android**, inspired by Apple Mail and
Mozilla Thunderbird, built with [Tauri 2](https://tauri.app) and Rust. Short name: **Mails**.

Gmail, Outlook.com, Microsoft 365 / Exchange Online, iCloud, Fastmail (JMAP) and every IMAP or POP3
provider; with address book, rules, OpenPGP and S/MIME encryption. No calendar, no tasks.

## Features

- Three-pane layout (accounts & folders · message list · reading pane), light/dark theme
  in the AUTEVICO brand colours, with a custom icon set
- User interface in 15 languages: Czech, Danish, Dutch, English, French, German, Irish, Italian,
  Norwegian, Polish, Portuguese, Slovak, Spanish, Swedish and Welsh (follows the OS language or can be chosen in the settings)
- Own name per account (e.g. "Work", "Private") independent of the sender name;
  the order of the accounts in the sidebar can be changed by drag and drop
- Account groups (e.g. Private, Work, University); the switcher at the top of the sidebar shows
  one group or all accounts. A unified inbox appears as soon as a group (or the whole program)
  has at least two accounts
- **Conversation view** (Apple Mail style): replies are grouped into one row; the reading pane
  shows all messages of the conversation (can be switched off, key `T`)
- **Multi-selection** (Ctrl/Cmd and Shift click), **drag and drop** of messages onto folders and
  Thunderbird-like **keyboard shortcuts** (`F1` or `?` shows the list)
- **Folder management**: create, rename and delete folders and subfolders (right-click a folder or account)
- **Rich-text editor** (bold, italic, lists, quotes, links) with automatic **drafts** in the server's
  Drafts folder; drafts can be reopened and finished later
- **Quote only what matters**: mark a passage in a message and press Reply - only the marked text is
  quoted (as in Apple Mail and Thunderbird); without a selection the whole message is quoted
- **Pictures in the text**: insert them with the picture button, paste a screenshot or drop an image
  onto the text; click a picture to set 25/50/75/100 % or drag its corner to resize it. They are sent
  as inline parts of the message (Content-ID), so every mail program shows them
- **Tables**: insert with rows and columns; while the cursor is in a table, rows and columns can be
  added or deleted, `Tab` moves to the next cell (and adds a row after the last one); the plain-text
  part of the message shows the cells separated by `|`
- **Plain-text mode** per message ("Plain text" in the composer) or for all new messages (Settings →
  Format of new messages); such messages have no HTML part, and drafts saved as plain text reopen so
- **Spelling language** chosen in the composer: the spelling check of the system's web view
  (Windows: the languages installed in Windows; macOS and iOS: the system's spelling check; Linux:
  the Hunspell/Enchant dictionaries installed). No text leaves the computer
- **Send later** and **Remind me** (snooze): a message disappears into a "Snoozed" folder and returns
  to the inbox as unread at the chosen time
- **Undo send** (off by default; Settings → "Undo send"): a sent message is held back for 5, 10, 20
  or 30 seconds. A bar at the bottom left counts down and offers "Undo", which opens the message
  in the composer again. Held messages are kept on disk and are sent before Mails quits
- **Attachments** by drag and drop into the composer; **preview** of images and PDFs
- **Push**: new mail appears immediately (IMAP IDLE); accounts using the Microsoft Graph or Gmail
  API are asked every 30 seconds only *whether* something changed (a Gmail history id, two tiny Graph
  requests), the message list is only reloaded then; regular polling remains as a fallback
- **Microsoft Graph API** (Outlook.com, Microsoft 365) and **Gmail API** as alternatives to IMAP/SMTP
- **JMAP** (RFC 8620/8621): Fastmail signs in with an **API token** (Fastmail → Settings → Privacy &
  Security → Integrations → API tokens, scopes "Email" and "Email submission"); other JMAP servers
  with password or token. Folders, flags, tags (keywords), search, sending (the copy in "Sent" is
  stored by Mails), quota, change detection every 30 seconds and the out-of-office reply
  (VacationResponse) work like with the other account types
- **Default mail program** for `mailto:` links (Settings → "Use as default mail program")
- **Unread counter** on the Dock icon (macOS), taskbar overlay (Windows) or launcher (Linux),
  **tray icon** with an optional "keep running when the window is closed"
- **Import / export**: accounts from Thunderbird (without passwords), messages from mbox, `.eml`,
  Apple Mail `.emlx` and Apple Mail mailbox exports
- **Export folders and whole accounts** (right-click a folder or an account → "Export …"):
  as **mbox** (Thunderbird, Apple Mail and most mail programs; an account becomes one `.mbox` file
  per folder in a directory tree) or as **Outlook data file (.pst)** that Outlook opens with
  File → Open → Outlook data file. The PST keeps the folder structure, read / flagged / answered
  states, dates, recipients, HTML and text bodies, attachments and the original headers. The export
  can be cancelled; an unfinished file is removed. The PST writer is Mails's own (Unicode PST
  format as documented in Microsoft's MS-PST specification) and starts from Microsoft's empty
  Outlook data file from [outlook-pst-rs](https://github.com/microsoft/outlook-pst-rs) (MIT,
  `src/main/pst-template/`)
- **Drag and drop with the file manager**: drag messages from the list onto the desktop or into a
  folder of Finder / Explorer / Files - each becomes an `.eml` file (up to 100 at once). `.eml`,
  `.emlx` and mbox files dragged from the file manager onto a folder in the sidebar or onto the
  message list are imported into that folder. A double-clicked `.eml` file opens in a Mails
  window (Mails is registered as a viewer for `.eml`; choose it as default in the system's
  "Open with" dialog if wanted)
- **System search** (Settings → "Find messages with the system search", off by default; needs the local
  cache): Mails writes the cached messages (sender, recipients, subject, date and text, no
  attachments, not trash or spam) as small `.eml` files into a folder that **Spotlight** (macOS),
  **Windows Search** or a Linux desktop search (KDE Baloo, GNOME Tracker/LocalSearch) indexes.
  A hit opens the message in Mails. Folder: `~/Library/Application Support/com.autevico.bureau.mails/Spotlight`
  (macOS), `%USERPROFILE%\Mails Search` (Windows), `~/Documents/Mails Search` (Linux). The
  files are only readable by the user; switching the option off or clearing the cache deletes them.
  Note: anybody who can read your user files can read these excerpts, like the cache itself
- **Search operators** in the search field: `from:` `to:` `subject:` `body:` `has:attachment`
  `is:unread` `is:read` `is:flagged` `is:unflagged` `is:answered` `after:` / `before:` (dates as
  `2026-12-31`, `31.12.2026` or relative `7d`, `2w`, `3m`, `1y`) `larger:` / `smaller:` (`500K`, `2M`);
  quotes keep words together (`subject:"Q4 report"`). The **search dialog** (Edit → Advanced search,
  `Ctrl/Cmd+Shift+F`, or the button in the search field) fills in the same text. The search runs on
  the server (IMAP SEARCH, Gmail query, Graph `$search`/`$filter`, JMAP filter) or in the local cache
  for "all folders"; it can be saved as a smart mailbox. Limits: on IMAP `has:attachment` means
  "multipart/mixed message"; Microsoft Graph cannot search for `is:answered`
- **Templates and text snippets** (button "Templates" in the composer, File → Templates and text
  snippets): "Save as template" keeps the subject and the own text, "Save selection as text snippet"
  a selected passage. Placeholders `{name}`, `{firstname}`, `{myname}` and `{date}` are filled in when
  used. A snippet can have a shortcut: type it and press `Tab` to insert the snippet
- **Contact photos and initials**: the message list and the reading pane show the photo from the
  address book, otherwise coloured initials (View → "Contact photos in the message list"). Photos come
  only from the address book (chosen by hand, vCard import, Google and Microsoft contacts); Mails
  asks no online service such as Gravatar. Photos are reduced to 160 pixels
- **Duplicate contacts** (Address book → "Find duplicates"): entries with the same e-mail address
  or phone number or the same / almost the same name are shown side by side; choose the values to
  keep and merge them (addresses, phone numbers and categories of all entries are kept), or mark
  them as "not duplicates"
- **Automatic account setup** (autoconfig / Autodiscover): for addresses of unknown providers the
  account dialog looks up the server settings when the address is entered (or with "Detect settings
  automatically"), in this order: the provider's configuration file
  (`autoconfig.<domain>` / `.well-known/autoconfig`), Thunderbird's provider database (ISPDB, only
  the **domain** is sent, never the address), the domain's mail servers (MX: Google Workspace,
  Microsoft 365, iCloud and Fastmail are recognised), Microsoft **Autodiscover** (POX, also via the
  SRV record), DNS **SRV** records (RFC 6186/8314, JMAP) and finally common server names
  (`imap.`/`mail.`/`smtp.`). Only HTTPS is used, and only encrypted servers are accepted. The result
  is filled in and can be changed before the account is added
- **Import Outlook data files** (File → Import/Export → "Import Outlook data file (.pst)…"):
  reads `.pst` and `.ost` files (Unicode and ANSI) directly, without Outlook. Choose the target
  account, the name of a new folder and which folders to import; the folder structure is kept below
  the new folder, read / flagged / answered states and dates are kept, attachments, inline images
  and attached e-mails are included. Contacts can be added to the address book. Messages that are
  already in the target folder (same Message-ID) are skipped, so an interrupted import can simply be
  started again. Calendar items, tasks and notes are not imported. Uses
  [pst-extractor](https://github.com/epfromer/pst-extractor) (MIT)
- **Phishing hint at first contact**: when a message comes from an address that is not yet in the
  address book and its domain looks almost like the domain of a contact or of one of your own
  accounts (other alphabet characters such as Cyrillic "а", `rn` instead of `m`, one typo, a different
  ending such as `.co` instead of `.com`, or the known name inside a longer domain), the reading pane
  shows a warning. The check runs only on this computer. "I know this sender" adds the address to the
  address book; the hint can be switched off in the settings
- **Keep folders offline** (folder context menu → "Keep available offline"): all messages of the
  folder are downloaded completely, with attachments (up to 50 MB per message), and kept up to date
  every 10 minutes, so they can be read and searched without a connection. A small symbol next to the
  folder shows the state. Needs the local cache (settings: "offline cache"); not needed for POP3 accounts
- **Resizable panes**: drag the border between the sidebar, the message list and the reading pane
  to change their width (or height with the reading pane at the bottom). Double-click a border to
  reset it; with the keyboard, focus the border and use the arrow keys (Shift: larger steps, Home:
  reset). The sizes are remembered
- Built-in update function (Help → Check for Updates, or automatically)
- Account types: **Gmail**, **Outlook.com**, **Microsoft Exchange / Microsoft 365**,
  **Microsoft Exchange Server (on-premises, via IMAP/SMTP)**, **iCloud**, **Fastmail** and other
  **JMAP** servers (e.g. Stalwart, Cyrus), generic **IMAP** and **POP3**
- Sign-in with OAuth2 (PKCE; Microsoft in an own window, Gmail in the browser), or password / app password
- Read, reply, reply all, forward, flag, mark unread, move, archive, delete, search
- **Print** and **save as PDF** (button "…" in the reading pane, `Ctrl/Cmd+P`, `Ctrl/Cmd+Shift+P`)
- **Open a message in its own window** (double-click or `Enter`)
- **Context menu** on messages (right-click) with the actions of the reading pane: reply, open in
  window, read/unread, flag, remind me, archive, spam, move to folder, print, PDF, delete; for
  several selected messages the actions that apply to all of them
- **Mark as spam / Not spam** (toolbar, context menu, menu Message, `J` / `Shift+J`): spam goes to the
  spam folder of the account, "Not spam" moves it back to the folder it came from (else to the
  inbox). IMAP servers also get the keywords `$Junk`/`Junk` or `$NotJunk`/`NonJunk`, so server-side
  spam filters can learn from them
- **Account colours**: give every account its own colour (account settings → Colour). The folder
  icons of the account and its name in unified inboxes and search results use that colour; the
  selected folder keeps white icons.
- **Messages per load** per account (account settings: 25, 50, 100, 200 or all). The message list
  loads that many messages at a time; the "Load more" button is the last entry of the list, so it only
  appears once the list has been scrolled to its end
- **Separate background processes**: every account runs its connections, requests and downloads in
  its own process (a Gmail account downloads in a different process than an Outlook account or a
  second Gmail account), and the cache, the full-text search and import/export have one process
  each. A slow or hanging server or a crash affects only that process, never the window or the other
  accounts; a process that stopped is started again automatically
- **Collapsible sidebar** like Thunderbird: the arrow (or a click on the name) collapses the folder
  list of an account, folders with subfolders have their own arrow; the sections "Mailboxes" and
  "Tags" collapse the same way; collapsed entries show their unread messages and are remembered
- **Freely arranged sidebar**: the sections "Mailboxes" and "Tags" and every account can be dragged
  by their header to any place in the sidebar ("Move up"/"Move down" in their context menu works
  too); the entries of "Mailboxes" (unified inbox, smart mailboxes, saved searches, scheduled
  messages), the single tags and the **folders inside each account** (special folders such as Inbox
  or Trash as well as your own ones) can be reordered the same way. A subfolder moves among the
  subfolders of its parent and always stays below it; a folder takes its subfolders along. Moving an
  account also changes the order of the accounts in the unified inbox. Messages are still moved by
  dropping them onto a folder
- **Display** (View menu or Settings): **text size** (small, normal, large, very large; also used in
  message windows), a **compact message list** with one line per message, and the **reading pane**
  right of the list, below it, or switched off - then a click only selects a message (it stays
  unread) and Enter or a double-click opens it in its own window
- **Sorting and groups** (button above the message list): by date, sender (recipient in sent
  folders), subject or size, in both directions. "Show in groups" adds headings such as "Today",
  "Yesterday", "Last week", "Earlier this month", the months and years, the senders, subjects or size
  steps
- **Unsubscribe** from newsletters and mailing lists: messages with a `List-Unsubscribe` header show
  a bar with an "Unsubscribe" button. Mails uses the one-click method of RFC 8058 when the sender
  offers it (one POST request to the sender's https address, without cookies or other data), else it
  sends the unsubscribe e-mail from the address the message was sent to, or opens the sender's web
  page in the browser. Nothing happens without a confirmation. The bar can be closed with its X (for
  this message until Mails is restarted) or hidden for good for all messages of the newsletter
  ("Hide for this newsletter"; recognised by its `List-Id`, otherwise by the sender). The settings
  switch the bar off completely or show all hidden bars again
- **Attachments**: "Save all" saves every attachment of a message into a chosen folder (existing files
  are never replaced: `name (2).ext`). Previews for pictures, PDF, text files (`.txt`, `.csv`, `.log`,
  `.json`, source code, …), **audio** and **video** in the window. View → *Attachments in this folder*
  lists the attachments of all loaded messages of the folder (or unified inbox, smart mailbox or
  search) with filter, sorting, preview, saving of single, chosen or all attachments and a jump to
  the message
- **Out-of-office reply on the server** (context menu of an account → Out-of-office reply): stored
  on the server, so it also works while the computer is off - for Gmail in the Gmail settings, for
  Outlook.com / Microsoft 365 as automatic reply of the mailbox, for other IMAP accounts as a Sieve
  filter via ManageSieve (port 4190, STARTTLS; other filters of the active script are kept, only
  the marked Mails part is changed), for JMAP accounts (Fastmail) as VacationResponse.
  With dates the reply is only sent in that period. iCloud
  does not allow other programs to set it
- **Large attachments as links** like Thunderbird's Filelink (Settings → Large attachments as links):
  files are uploaded to **Nextcloud/ownCloud**, any **WebDAV** web space, **OneDrive** or **Google
  Drive** and the message contains download links instead. Above a chosen size (default 10 MB)
  Mails offers the upload when attaching; every attachment also has its own "Send as link"
  button. Passwords and sign-ins of the services are encrypted like those of the accounts; only
  encrypted (https) addresses are accepted
- **Local cache** (can be switched off and deleted in the settings): fast start with the folders and
  messages as last seen, **offline reading** and **full-text search**. The newest 50 messages of every
  folder (and every opened message) are kept on the computer, the server is asked right afterwards.
  The search looks in the current folder (server and cache) or, with the folder button in the
  search field, in all folders; accents are ignored. Without a connection Mails shows a note and
  keeps working with the cache. The cache is a SQLite database in the user data folder (only
  readable by the user); POP3 accounts keep their messages locally anyway
- **Forgotten attachment warning**: if the text mentions an attachment ("attached", "Anhang",
  "pièce jointe", … in all 15 languages) but no file is attached, Mails asks before sending;
  quoted and forwarded text is ignored
- **Backup and restore** of settings, accounts and groups (Settings or File → Import/Export), e.g. for
  a new computer. The file contains **no passwords or sign-ins**; restored accounts ask for them once
- Privacy: remote images blocked by default ("Load images" allows them for the shown message), HTML mails
  sanitised and shown in a script-free sandbox with a content policy of their own. The arrow next to
  "Load images" offers "Always load external content in messages from this sender"; the settings
  block external content for everybody again. The bar's X hides it for this message until restart
- **Tracking protection** (can be switched off in the settings): tracking pixels (tiny or hidden images,
  known read-receipt services) are removed even when remote images are loaded, and tracking
  parameters (`utm_*`, `fbclid`, `gclid`, `mc_eid`, …) are removed from links. A line above the
  message tells how many were removed
- **Phishing hints**: links whose text shows another domain than they lead to, look-alike
  international domains, bare IP addresses and addresses that hide their real host behind a user
  name (`https://www.bank.example@evil.example/`) are marked and open only after a warning that
  names the real destination. A warning appears when the sender name contains another address than
  the real sender
- **Link check**: hovering a link shows a status bar at the bottom of the reading pane with the real
  address and its host in bold - for suspicious links with the warning in front of it
- **Link detection**: web and e-mail addresses that are only plain text in a message
  (`https://…`, `www.…`, `name@example.org`) become clickable links. Final punctuation and
  unbalanced brackets are left out, bare domains (`example.org`) stay text, and the links go
  through the same check as all others
- **Dangerous attachments**: programs (`.exe`, `.js`, `.lnk`, `.scr`, `.msi`, …), files with a fake
  extension (`Rechnung.pdf.exe`, hidden right-to-left characters), programs with a harmless name
  (recognised by their content), ZIP archives with programs inside, Office files with macros, disk
  images (`.iso`, `.img`, `.vhd`) and web pages are marked in the attachment row and in the attachment
  overview. Saving them asks first; saved attachments get the operating system's "downloaded from
  the internet" mark (Windows: Mark of the Web, macOS: quarantine), so the system warns again before
  they are opened. This is a heuristic, not a virus scanner
- **Encryption and signatures with OpenPGP and S/MIME** (File → Encryption keys): create an OpenPGP
  key (Ed25519) per account or import an existing one (`.asc`, e.g. from GnuPG or Thunderbird), or
  import an S/MIME certificate (`.p12`/`.pfx` from a certificate authority). In the message window
  the switches *Encrypt* and *Sign* show what will happen ("Will be encrypted with OpenPGP",
  "No key for: …"); per account you choose whether to sign every message and whether to encrypt
  always, never or automatically when the keys of all recipients are known. Received messages show
  their state above the text (encrypted, signed by …, signature invalid, unknown key, certificate not
  trusted); a click shows the fingerprint, which can be marked as verified after comparing it with
  the sender. Keys of others come from signed messages, from **Autocrypt** headers (Mails sends
  its own key along in every message, can be switched off), from the recipient's mail server
  (**Web Key Directory**), optionally from keys.openpgp.org, from key attachments ("Import key") or
  from a file. The address book shows the keys of a contact. Encrypted drafts stay encrypted on the
  server; optionally the subject of encrypted messages is hidden ("...")
- **S/MIME with RSA and elliptic curves**: own certificates and those of recipients may use RSA or
  the curves P-256, P-384 and P-521 (ECDH key agreement, RFC 5753); Ed25519 certificates can sign.
  Messages are encrypted with AES-256-CBC (readable by every mail program); received messages
  encrypted with **AES-GCM** (`AuthEnvelopedData`, RFC 5083/5084), AES-CBC or 3DES, with RSA
  (PKCS #1 v1.5 or OAEP) or ECDH, are read. Backups of the own certificate (`.p12`) also work with
  EC keys
- **Certificate trust**: an S/MIME certificate is trusted when it leads to a certificate authority of
  the **operating system** - including company authorities your administrator installed there
  (Windows certificate store, macOS keychain, `/etc/ssl/certs` on Linux) - or to an authority you added
  for Mails only (File → Encryption keys → **Certificate authorities**; only certificates of
  authorities are accepted, and only after a confirmation that shows the fingerprint). With
  "Check S/MIME certificates online" (Settings, on by default) Mails downloads missing
  intermediate certificates (Authority Information Access) and asks the authority whether the
  certificate was revoked: first by **OCSP**, otherwise with the **revocation list (CRL)**. Both
  answers must be signed by the authority (or its OCSP responder) and are cached until they expire
  (at most a day). A revoked certificate is shown in red ("Certificate of … revoked"); when the
  authority cannot be reached, the details say "could not be checked" and the signature keeps its
  other state. Note: an OCSP question tells the authority which certificate is being checked, and the
  addresses come from the sender's certificate, so opening a signed message can cause a request to
  them (like loading a picture); switch the option off to avoid any such request
- **Help** (Help → Mails Help): a description of the program and its functions in all 15
  languages, with a search field
- **Sender verification**: the SPF/DKIM/DMARC result of your own provider (topmost
  `Authentication-Results` header) is shown next to the sender ("Sender verified (domain)" or
  "Sender could not be verified"); headers further down are ignored because anyone can write them
- **Address book** (File → Address Book, `Ctrl/Cmd+Shift+B`, or the people button in the sidebar):
  contacts with several addresses, phone numbers, postal address, company, birthday, notes and
  categories. Addresses are completed while typing in To/Cc/Bcc; a sender can be added from the
  message (context menu or menu Message), and recipients of sent messages can be collected
  automatically (Settings). Import and export as **vCard** (`.vcf`, versions 2.1/3.0/4.0) and **CSV**
  (Outlook, Google and Thunderbird columns are recognised). Every contact shows its **history**: the
  date of the last contact, how many messages were received from and sent to the person, and the
  newest of them in all accounts (from the local cache, so it also works offline; trash and spam are
  left out); a click opens a message, "Show in the message list" lists them all. See
  [Address book](#address-book)
- **Smart mailboxes**: Unread, Flagged, Today and With attachments over all accounts of the shown
  group (can be switched off in the settings); any search can be **saved** as its own mailbox
  (button next to the search field; rename or delete by right-click)
- **Tags** in colours (Message → Tags, context menu, toolbar, keys `1`–`9`, `0` removes all): stored
  on the server, so they also appear in other mail programs and on other computers - as IMAP keywords
  on IMAP servers (the five standard tags use Thunderbird's `$label1`–`$label5`), as labels in Gmail
  (created when missing) and as categories in Outlook.com / Microsoft 365; POP3 accounts keep them on
  the computer. Every tag is also a mailbox in the sidebar, whose order can be changed by dragging
  (or "Move up"/"Move down" in its context menu; the keys `1`–`9` follow it); rules can set tags;
  names and colours are managed in Message → Manage Tags
- **Several main windows** (File → New Window, `Ctrl/Cmd+Shift+N`, or "Open in new window" on a folder,
  unified inbox, smart mailbox or tag): each window has its own folder, selection and search; changes
  made in one window (messages, settings, accounts, folders) appear in the others
- **Rules** (File → Rules): conditions on sender, recipient, subject, any header text, attachments
  or importance (all/any of them) with the actions move to a folder, mark read, flag, set a tag, move to the
  trash or mark as spam. Rules run on new messages of the inbox; "Apply now" runs them on the
  messages already there
- **Block sender** (context menu or menu Message): messages of a blocked address or `@domain` go to
  the trash now and in future; the list can be edited in the Rules window
- **Signatures and identities** per account (account settings → Signature and sender addresses): further
  sender addresses (aliases) with their own name and signature. Replies are sent from the address
  they were written to; the signature changes with the sender
- **Undo** of moving, deleting and marking as spam: the note at the bottom has an "Undo" button,
  `Ctrl/Cmd+Z` (Edit → Undo) works too
- **Importance** (X-Priority / Importance): messages of high importance have a mark in the list and a
  note in the reading pane; the composer can send with high or low importance. Messages with
  **attachments** have a paper-clip mark in the list
- **Deleting safely**: Mails asks before messages go to the trash (Delete key, toolbar, dragging
  onto the trash) and before they are deleted for good (deleting in the trash). Each warning has a
  "Don't ask again" box that switches off only that warning; both can be switched on and off in the
  settings. **"Empty trash"** in the context menu of a trash folder deletes everything in it for good,
  after the same warning as permanent deletion (IMAP, Gmail API, Microsoft Graph and POP3)
- **Clean-up**: the trash and spam folder of an account can be emptied automatically of messages
  older than a chosen number of days (account settings → Cleaning up and storage); IMAP servers with the QUOTA
  extension show how much of the mailbox is used
- **Read receipts** (RFC 8098): a receipt can be requested when sending. When a sender asks for
  one, Mails asks first (bar above the message); the settings offer "Ask each time", "Never send"
  and "Always send". Nothing is ever sent without that choice
- **Customizable reader toolbar** (like Firefox): right-click the toolbar above a message →
  "Customize toolbar…", then drag symbols between the toolbar, the "More actions" menu (…) and the unused
  symbols, reorder them and add separator lines (also by right-click: move left/right/up/down, remove).
  An empty "More actions" menu is only shown while editing; "Restore default" brings back the original layout
- **Quick filter bar** above the message list (Thunderbird-like): unread, flagged, with attachment,
  from people in the address book, with a tag (any or a chosen one); filters combine, View → Quick filter
  bar or the filter button shows or hides it
- **Warnings before sending**: many recipients openly in To/Cc (one click moves them to Bcc), "Reply all"
  to very many people (one click answers only the sender), and recipients outside the own organization
  when a message from your own domain goes to people inside and outside at once (Settings → Warnings
  before sending; threshold adjustable)
- **Masked addresses (Fastmail)**: disposable addresses through JMAP - right-click a Fastmail account →
  "Masked addresses…" to create, copy, switch off or delete them, or the mask button next to "From" in
  the composer to send from a new one (needs an API token with the "Masked Email" permission)
- **Portable version** for Windows and Linux: runs from a USB stick with all data next to the program,
  passwords protected by a master password (see [Portable version](#portable-version))
- Passwords, tokens and secret keys encrypted with the OS keychain (Keychain, DPAPI, libsecret/KWallet),
  in the portable version with a master password (scrypt + AES-256-GCM)
- Hardened setup: the program is written in Rust; the interface runs in the system's web view
  (WebView2, WebKit, WebKitGTK, Android System WebView) with a strict Content Security Policy, messages
  in sandboxed frames without scripts, and only the program's own pages may talk to the core (one
  command, every request checked); links always open in the system browser

## Downloads

See [Releases](../../releases):

| Platform | Package |
|---|---|
| Windows 10/11 | `Mails_<version>_x64-setup.exe` (installer), `.msi`, or `Mails_<version>_x64_portable.zip` |
| macOS 11 or newer (Intel & Apple Silicon) | `.dmg` (unsigned: right-click → Open on first start) |
| Debian / Ubuntu | `.deb` |
| Fedora / openSUSE | `.rpm` |
| Any Linux | `.AppImage` |
| Android 8 or newer | `.apk` (and `.aab` for the Play Store) |
| iOS / iPadOS 15 or newer | built with Xcode, see [Phones and tablets](#phones-and-tablets) |

## Phones and tablets

The same program runs on iPhone, iPad and Android. On a phone the window shows one column at a
time - mailboxes, message list, message - with back buttons and the system's back gesture; tablets
and wide windows show all three columns. Functions that need a desktop (several windows, the tray
icon, dragging messages out of the window, the system search index, the portable mode, the built-in
updater) are left out: the app stores update the phone apps.

- **Android**: the release contains an `.apk` to install directly and an `.aab` for the Play Store.
  The upload key for signing comes from repository secrets (see the release workflow).
- **iOS / iPadOS**: Apple only installs apps signed by an Apple developer account. Build on a Mac with
  Xcode: `npm ci`, `npx tauri ios init`, then `npx tauri ios build` (or `npx tauri ios dev` for a
  simulator or a connected device), with the developer team set in Xcode.
- Sign-in with Google and Microsoft returns to the app through a link into the app
  (see [OAuth2 setup](#oauth2-setup-gmail-outlookcom-microsoft-365)).

## Portable version

Mails runs from a USB stick or any folder and keeps everything next to the program:

1. Unpack `Mails_<version>_x64_portable.zip` (Windows) onto the stick, or copy the `.AppImage`
   (Linux, make it executable). The Windows archive already contains the folder `Mails-data`.
2. For the AppImage create an **empty folder `Mails-data`** next to it.
3. Start Mails. The start window asks for a **master password**; if Mails is also installed on
   this computer, its accounts, settings, address book and keys can be taken over.

Everything Mails stores (accounts, settings, address book, keys, cache) is then in `Mails-data`;
nothing is written to the user profile of the computer (the system's web view may keep its own
temporary files). Because the keychain of the operating system belongs to one computer, passwords,
tokens and secret keys are encrypted with the master password instead (scrypt key derivation,
AES-256-GCM); it is asked at every start and can be changed or removed in the settings. **A forgotten
master password cannot be recovered**: "Forgot password?" in the start window removes the stored
passwords (accounts, messages, contacts and settings stay) and Mails asks for each account's password
again. Without a master password, anybody holding the stick can read the mail passwords.

Without a `Mails-data` folder the same program behaves like an installed one. The portable program
does not update itself (download the new version from the release page).

## OAuth2 setup (Gmail, Outlook.com, Microsoft 365)

**Users of the official releases do not need to set anything up**, provided the maintainer has
configured the built-in client IDs as described below: "Sign in with browser" then simply works,
for any number of accounts.

How the built-in IDs are handled securely:

- The IDs are **not in the repository**. The release workflow reads them from the repository's
  *Actions variables/secrets* and compiles them into the program (`option_env!` in
  `src-tauri/src/oauth.rs`); they only exist inside the build.
- Desktop and phone apps are *public clients*: an ID inside an installed program can always be read,
  so it is not a secret. The sign-in is protected by PKCE (a one-time key per sign-in), the redirect
  and the consent page of Microsoft/Google. Microsoft needs no client secret; Google documents the
  "secret" of desktop clients as not confidential.
- Every ID is checked for the provider's format (GUID / `*.apps.googleusercontent.com`) before it is
  used.
- Order of precedence: your own ID in *Settings → OAuth2 applications* → environment variables at
  run time (`MAILS_MS_CLIENT_ID`, `MAILS_GOOGLE_CLIENT_ID`, `MAILS_GOOGLE_CLIENT_SECRET`) → built-in ID.

**For the maintainer** (once): register the applications as described below, then in GitHub
*Settings → Secrets and variables → Actions* create

| Name | Kind | Value |
|---|---|---|
| `MAILS_MS_CLIENT_ID` | Variable (or secret) | Application (client) ID from Microsoft Entra |
| `MAILS_GOOGLE_CLIENT_ID` | Variable (or secret) | Google OAuth client ID (Desktop app) |
| `MAILS_GOOGLE_CLIENT_SECRET` | Secret | Google client secret of that client |
| `MAILS_GOOGLE_ANDROID_CLIENT_ID` | Variable (or secret) | Google OAuth client ID (Android) |
| `MAILS_GOOGLE_IOS_CLIENT_ID` | Variable (or secret) | Google OAuth client ID (iOS) |

Variables and secrets must be created under *Repository* (not under an *Environment*), otherwise
the workflow does not see them. All are optional; without them users can still enter their own IDs.
Applications whose publisher is not verified may be blocked by the administrators of some work and
school accounts.

**Redirects** the registrations must allow:

| Where | Google | Microsoft |
|---|---|---|
| Windows, macOS, Linux | loopback `http://127.0.0.1:<port>` (automatic for "Desktop app" clients) | `http://localhost` |
| iOS / iPadOS | `com.googleusercontent.apps.<id>:/oauth2redirect` (automatic for "iOS" clients; bundle ID `com.autevico.bureau.mails`) | `com.autevico.bureau.mails://oauth` |
| Android | `com.googleusercontent.apps.<id>:/oauth2redirect` ("Android" client with package name `com.autevico.bureau.mails` and the SHA-1 of the signing key; enable *Custom URI scheme* in its advanced settings) | `com.autevico.bureau.mails://oauth` |

### Outlook.com, Hotmail, Live and Microsoft 365 / Exchange Online

- **Outlook.com / Hotmail / Live:** Microsoft switched off basic authentication for Outlook.com on
  16 September 2024. App passwords can still be created in the Microsoft account, but according to
  Microsoft's support staff they are no longer accepted for IMAP, POP and SMTP. Browser sign-in (OAuth2)
  is therefore recommended; app passwords remain selectable in case they work for your account.
- **IMAP must be switched on** in Outlook.com: *Settings → Mail → Forwarding and IMAP →
  "Let devices and apps use IMAP"*.
- If Outlook.com answers *"User is authenticated but not connected"*, the sign-in worked but the
  mailbox refused the session. Check the IMAP switch above, confirm the sign-in at
  [account.live.com/activity](https://account.live.com/activity) ("This was me") and make sure you
  chose the same account in the browser as entered in Mails. Mails retries once automatically
  and uses the address of the account actually chosen in the browser.
- **Microsoft 365 / Exchange Online:** basic authentication for IMAP was switched off in 2022, so
  only browser sign-in is offered.

The Microsoft sign-in opens in its own window of the program (Google keeps using the default
browser, because Google blocks embedded sign-in windows). The window starts with an empty session
and catches Microsoft's redirect to `http://localhost` itself; no local server and no port is
involved, so old Microsoft login cookies of the browser, security software or a proxy cannot
interfere. Closing the window cancels the sign-in. If a Microsoft page fails (e.g. a blank page
reading only *"Bad Request"*), Mails stops the sign-in at once and shows every step of it
(server, path, HTTP status, the names of the parameters and Microsoft's error fields; no codes,
addresses or other values) with a button to copy them for a bug report.

App registration for browser sign-in:

1. Open the [Microsoft Entra admin center](https://entra.microsoft.com) → *App registrations* → *New registration*.
2. *Supported account types*: **Accounts in any organizational directory and personal Microsoft accounts**.
3. *Redirect URI*: platform **Public client/native (mobile & desktop)**, value **`http://localhost`** (exactly this, without port or path).
4. After creating it: *Authentication* → *Allow public client flows* → **Yes**.
5. *API permissions* → *Add a permission* → *APIs my organization uses* → **Office 365 Exchange Online** →
   *Delegated*: `IMAP.AccessAsUser.All` and `SMTP.Send`; and from **Microsoft Graph** → *Delegated*:
   `offline_access`, `openid`, `email`, `Mail.ReadWrite` and `Mail.Send` (the last two are needed for
   the connection type "Microsoft Graph API").
6. For the optional extras also add from **Microsoft Graph** → *Delegated*: `MailboxSettings.ReadWrite`
   (out-of-office reply) and `Files.ReadWrite` (large attachments as OneDrive links). They are only
   requested when these features are used, in a sign-in of their own.
7. Copy the *Application (client) ID* into Mails or into the repository variable above.

**Microsoft Graph instead of IMAP:** in the account settings, *Connection* can be switched to
"Microsoft Graph API". Mails then uses HTTPS instead of IMAP/SMTP, which also works when
Outlook.com refuses IMAP sessions. Switching requires one new browser sign-in.

For Microsoft 365 work or school accounts, the administrator must allow IMAP and
"Authenticated SMTP" for the mailbox; otherwise the server answers "AUTHENTICATE failed".

### Gmail

Google Cloud Console → enable the Gmail API → *OAuth consent screen* → create an OAuth client of
type **Desktop app**, add the scope `https://mail.google.com/` and copy client ID and client secret.
For the phone apps create two more clients of type **iOS** (bundle ID `com.autevico.bureau.mails`)
and **Android** (package name `com.autevico.bureau.mails`, SHA-1 fingerprint of the signing key).
For the optional extras enable the **Google Drive API** and the **People API** as well and add the scopes
`https://www.googleapis.com/auth/gmail.settings.basic` (out-of-office reply),
`https://www.googleapis.com/auth/drive.file` (large attachments as Google Drive links; Mails only
sees the files it uploads itself) and `https://www.googleapis.com/auth/contacts` /
`contacts.readonly` / `contacts.other.readonly` (address book). They are only requested when these
features are used. Alternatively use an app password (requires 2-step verification).

**Test users / publishing status (cause of "Error 403: access_denied"):** a new OAuth app starts in
the *Testing* status. In that status Google only lets the accounts listed under
*Google Auth Platform → Audience → Test users* sign in; every other account gets
"Error 403: access_denied" on Google's own page, before Mails receives anything. Either add the
Gmail address you want to use as a test user, or click *Publish app* on the same page. Note that in
*Testing* the sign-in expires after 7 days and has to be repeated. A published but unverified app
works for personal use (up to 100 users): Google shows a "Google hasn't verified this app" warning,
which can be passed with *Advanced → Go to … (unsafe)*.

With browser sign-in, *Connection* can be set to "Gmail API" instead of IMAP/SMTP. Gmail labels are
shown as folders; moving a message replaces its label. No new sign-in is needed for switching.

## Address book

The address book is stored in `contacts.json` in the data folder (only readable by the user)
and is part of Mails; there is no separate contacts program.

**Take over contacts from accounts** (Address book → "From accounts"):

- **Gmail**: the Google contacts and "other contacts" through the Google People API. A one-time
  sign-in asks for read-only access (`contacts.readonly`, `contacts.other.readonly`); the permission
  is not kept. The Google Cloud project of the client ID needs the *People API* enabled.
- **Outlook.com / Microsoft 365**: the contacts through Microsoft Graph, with a one-time sign-in
  for `Contacts.Read` (added to the app registration as a delegated permission).
- **iCloud** and other servers with **CardDAV** (e.g. Nextcloud, Fastmail, mailbox.org): with the
  account's (app) password; iCloud is found automatically, for others the CardDAV address is asked.
  Only HTTPS addresses are accepted.
- **Every account**: the recipients of the messages in its Sent folder.

Existing contacts are completed rather than duplicated (matching e-mail address or name).

**Keep in sync with the phone** (Address book → "From accounts" → "Keep in sync (both
directions)"): the address book of a Google, Microsoft (Outlook.com, Microsoft 365) or CardDAV
account (iCloud, Nextcloud, Fastmail, mailbox.org, Posteo, …) stays linked to Mails. Changes
made in Mails are written to that address book - and so reach the phone - and changes made on
the phone appear in Mails: two minutes after start, every 30 minutes, 15 seconds after every
change in Mails and with "Synchronise".

- The first synchronisation links contacts with the same e-mail address instead of duplicating them.
- If both sides changed a contact, the newer change wins. A contact deleted on one side is deleted
  on the other, unless it was changed there meanwhile.
- Addresses Mails collected automatically from written mail are not sent to the server.
- Protection: if the server suddenly reports more than half of the linked contacts as deleted,
  nothing is changed and the address book shows a warning.
- CardDAV keeps everything Mails does not know (other programs' fields such as social profiles
  or labels) and synchronises photos. Google and Microsoft synchronise names, addresses, phone
  numbers, company, birthday, website and notes.
- Google asks once for the permission `contacts` (read and write) and Microsoft for
  `Contacts.ReadWrite` (add it to the app registration as a delegated permission; the Google
  scope must be allowed on the OAuth consent screen); the refresh token is stored encrypted like the account's password and is
  never part of a settings backup. "End link" removes it; the contacts stay in Mails.

**Synchronisation between installations** (Address book → "Synchronise"; account chosen in the
settings): Mails keeps the address book as one message with the subject "Mails address
book" in a folder "Mails" of the chosen mail account. Every installation that uses the same
account merges its changes (newest change wins, deletions are kept) and writes the result back;
Mails synchronises in the background every six hours and when asked. POP3 accounts cannot be
used for this. The message contains the contacts as readable JSON, so choose an account you trust.

## Updates

Mails checks the GitHub releases for new versions (can be turned off in the settings). The Windows
installer, the macOS app and the Linux AppImage download the new version, check its signature and
install it from within the program. The Debian/Fedora packages, the portable program and builds
without a signing key only report the new version and open the release page. Phone apps are updated
by their app store.

**For the maintainer:** signed updates need a key pair, made once with `npx tauri signer generate`.
Store the private key as secret `TAURI_SIGNING_PRIVATE_KEY` (and its password as
`TAURI_SIGNING_PRIVATE_KEY_PASSWORD`) and the public key as variable `MAILS_UPDATER_PUBKEY`; the release
workflow then also publishes `latest.json`, which the program reads.

## Development

The program is one Rust library (`src-tauri/src`, crate `mails_lib`) with a web interface (`ui/`).
The interface talks to the core through a single Tauri command: `ui/bridge.js` sends
`{ channel, args }`, `src-tauri/src/api.rs` dispatches it. Mail access (`mail/`: IMAP, POP3, SMTP,
Gmail API, Microsoft Graph, JMAP, local cache and full-text index), address book (`contacts/`),
encryption (`crypto/`, `keystore.rs`), OAuth (`oauth.rs`), PST import and export (`mail/pst/`) and
everything else run in the core; secrets never reach the interface.

Requirements: Rust 1.95 or newer (edition 2024), Node.js 22 or newer for the Tauri command line and the
interface tests, and the [Tauri prerequisites](https://tauri.app/start/prerequisites/) of your system
(WebView2 on Windows, Xcode on macOS, WebKitGTK 4.1 and libsecret on Linux; Android Studio with the
NDK for Android).

```bash
npm ci
npm run dev                # run the program
npm test                   # interface tests and core tests
npm run build              # installers for the current system
npx tauri android dev      # Android (emulator or device)
npx tauri ios dev          # iOS (simulator or device, on a Mac)
```

GitHub Actions test every push on Windows, macOS and Linux, compile the core for Android and iOS
and build an Android app. Releases are built for all platforms when a tag `v*` is pushed.

## Where is my data?

All account data, settings, the storage services for large attachments, the address book
(`contacts.json`), the encryption keys and the certificate authorities you trust (`keys.json`),
scheduled messages, the local cache and downloaded POP3 messages are stored in the per-user
application data folder - never in the program directory, except for the
[portable version](#portable-version), which keeps them in `Mails-data` next to the program:

| System | Folder |
|---|---|
| Windows | `%APPDATA%\com.autevico.bureau.mails` |
| macOS | `~/Library/Application Support/com.autevico.bureau.mails` |
| Linux | `~/.local/share/com.autevico.bureau.mails` |
| iOS, Android | the app's private storage |

Passwords, tokens and secret keys are encrypted with a key kept in the system's keychain (Keychain,
Windows Credential Manager, Secret Service/KWallet; on phones in a key file inside the app's private
storage, which other apps cannot read).

## Encryption: limits

- Mails itself encrypts S/MIME messages with AES-256-CBC, not AES-GCM, because many mail programs
  (e.g. older Outlook versions) cannot read GCM yet; GCM messages from others are read.
- Revocation is checked for S/MIME certificates only (OpenPGP has no central revocation service;
  revoked OpenPGP keys are recognised when the revocation is part of the key). Without a connection
  the revocation state is "could not be checked".
- Smartcards and security keys (YubiKey, OpenPGP card) are not supported; the secret keys are stored by
  Mails in `keys.json`, protected by the OS keychain.
- Encrypted messages are not searchable by their content, and the key IDs of all recipients
  (including Bcc) are visible in the encrypted message, as with every OpenPGP and S/MIME program.

## License

MIT. The empty Outlook data file used as the template for PST exports is Microsoft's (MIT, see
`src-tauri/src/mail/pst/Empty.pst.LICENSE`).
