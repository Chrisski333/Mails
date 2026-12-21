'use strict';
/**
 * Message rendering shared by the main window (app.js) and the separate
 * message windows (message.js): `window.MailRender`.
 *
 *  - body():   sanitised HTML document for the sandboxed iframe, with
 *              tracking protection and phishing hints applied
 *  - senderInfo(): sender verification (SPF/DKIM/DMARC) and warnings
 *  - printDocument(): stand-alone page for printing / saving as PDF
 *
 * Everything runs on an inert document created by DOMParser from HTML that
 * DOMPurify has already sanitised; no script of the message is ever run.
 */
(function (root) {
  /* ---------------------------------------------------------------- */
  /* Tracking protection                                                */
  /* ---------------------------------------------------------------- */

  /** URL parameters that only identify the reader or the campaign. */
  const TRACKING_PARAMS = new Set([
    'fbclid', 'gclid', 'gclsrc', 'dclid', 'gbraid', 'wbraid', 'msclkid', 'yclid', 'twclid', 'ttclid', 'li_fat_id', 'epik',
    'mc_cid', 'mc_eid', '_hsenc', '_hsmi', '__hssc', '__hstc', '__hsfp', 'hsctatracking', 'mkt_tok', 'igshid',
    'oly_anon_id', 'oly_enc_id', 'vero_conv', 'vero_id', 'wickedid', '_openstat', 'ml_subscriber', 'ml_subscriber_hash',
    'rb_clickid', 's_cid', 'sc_cid', 'ns_mchannel', 'ns_source', 'ns_campaign', 'ns_linkname', 'ns_fee', 'trk', 'trkcampaign'
  ]);
  const isTrackingParam = (name) => /^utm_/i.test(name) || TRACKING_PARAMS.has(name.toLowerCase());

  /** Servers of read-receipt / open-tracking services. */
  const TRACKER_HOSTS = [
    'mailtrack.io', 'getnotify.com', 'bananatag.com', 't.yesware.com', 'app.yesware.com', 'track.mixmax.com',
    'r.superhuman.com', 'mailfoogae.appspot.com', 'awstrack.me', 'pixel.app.returnpath.net', 't.sidekickopen',
    'mltrk.io', 'emltrk.com', 'trk.klclick.com', 'open.convertkit-mail.com', 'pixel.watch', 'track.customer.io'
  ];
  /** Typical paths of "message opened" pixels of newsletter services. */
  const TRACKER_PATH = /\/(track\/open|wf\/open|open\.aspx|open\.php|e\/o\/|trk\/open|tracking\/open|pixel(\.gif|\.png)?(?=[?#]|$)|beacon(\.gif)?(?=[?#]|$)|o\.gif|open\.gif)/i;

  /** Is this <img> a tracking pixel (tiny, hidden or from a tracking service)? */
  function isTracker(img) {
    const src = img.getAttribute('src') || '';
    if (!/^https?:/i.test(src)) return false;
    const w = parseInt(img.getAttribute('width'), 10);
    const h = parseInt(img.getAttribute('height'), 10);
    if ((w <= 3 && h <= 3) || w === 0 || h === 0) return true;
    const style = (img.getAttribute('style') || '').replace(/\s+/g, '').toLowerCase();
    if (/display:none|visibility:hidden|opacity:0(?![.\d])|(^|;)(max-)?(width|height):[01]px/.test(style)) return true;
    try {
      const u = new URL(src);
      if (TRACKER_HOSTS.some((t) => u.hostname === t || u.hostname.endsWith('.' + t) || u.hostname.startsWith(t + '.'))) return true;
      return TRACKER_PATH.test(u.pathname);
    } catch { return false; }
  }

  /** Remove tracking parameters from a link; returns the cleaned URL or null. */
  function cleanUrl(href) {
    let u;
    try { u = new URL(href); } catch { return null; }
    const names = [...u.searchParams.keys()].filter(isTrackingParam);
    if (!names.length) return null;
    for (const n of names) u.searchParams.delete(n);
    return u.toString();
  }

  /* ---------------------------------------------------------------- */
  /* Phishing hints                                                     */
  /* ---------------------------------------------------------------- */

  /** Second-level labels of country domains such as co.uk or com.au. */
  const SECOND_LEVEL = new Set(['co', 'com', 'org', 'net', 'gov', 'ac', 'edu', 'or', 'ne', 'go', 'gv', 'ltd', 'plc']);

  /** Registrable domain ("example.co.uk" for "mail.example.co.uk"). */
  function baseDomain(host) {
    const parts = String(host || '').toLowerCase().replace(/\.$/, '').split('.');
    if (parts.length <= 2) return parts.join('.');
    const n = parts.length;
    const keep = parts[n - 1].length === 2 && SECOND_LEVEL.has(parts[n - 2]) ? 3 : 2;
    return parts.slice(-keep).join('.');
  }

  /**
   * Host name shown as link text, or '':
   *  - the whole text is an address ("www.bank.com", "https://bank.com/x"), or
   *  - the text contains exactly one full web address with "https://" or
   *    "www." ("Sign in at https://www.bank.com now").
   * Plain words with a dot ("Version 3.2") are no host names.
   */
  function shownHost(text) {
    const s = String(text || '').trim();
    const whole = s.match(/^(?:https?:\/\/)?((?:[a-z0-9-]+\.)+[a-z]{2,})(?::\d+)?(?:[/?#]\S*)?$/i);
    if (whole) return whole[1];
    const inside = [...s.matchAll(/(?:^|[\s(<"'])(?:https?:\/\/|www\.)((?:[a-z0-9-]+\.)*[a-z0-9-]+\.[a-z]{2,})(?=[\s:/?#)>"',.;!]|$)/gi)];
    if (inside.length !== 1) return '';
    const m = inside[0][0].match(/(?:https?:\/\/)?((?:www\.)?(?:[a-z0-9-]+\.)*[a-z0-9-]+\.[a-z]{2,})$/i);
    return m ? m[1] : '';
  }

  /**
   * Why a link is suspicious, or '':
   *  - 'mismatch': the text shows another domain than the link leads to
   *  - 'punycode': the target uses look-alike international characters
   *  - 'ip':       the target is a bare IP address
   *  - 'userinfo': the address hides its real host behind a name and "@"
   *                ("https://www.bank.com@evil.example/"): browsers go to
   *                the part after the "@"
   */
  function linkWarning(a, href) {
    let target;
    try { target = new URL(href); } catch { return ''; }
    if (target.username || target.password) return 'userinfo';
    const shown = shownHost(a.textContent);
    if (shown && baseDomain(shown) !== baseDomain(target.hostname)) return 'mismatch';
    if (/(^|\.)xn--/i.test(target.hostname)) return 'punycode';
    if (/^\d+\.\d+\.\d+\.\d+$|^\[/.test(target.hostname)) return 'ip';
    return '';
  }

  /**
   * What the link status bar shows for the address under the mouse
   * (reported by the message frame, see wireFrame): the real target, its
   * host (highlighted in the bar) and, for links render.js marked as
   * suspicious, the reason and the host the text pretends.
   * @param {string} url
   * @returns {{target:string, host:string, reason:string, shown:string}|null}
   */
  function describeLink(url) {
    const s = String(url || '');
    if (/^mails-warn:/i.test(s)) {
      const q = new URLSearchParams(s.slice(s.indexOf('?') + 1));
      const target = q.get('url') || '';
      let host = '';
      try { host = new URL(target).hostname; } catch { return null; }
      return { target, host, reason: q.get('reason') || '', shown: q.get('shown') || '' };
    }
    if (/^mailto:/i.test(s)) {
      let address = s.slice(7).split('?')[0];
      try { address = decodeURIComponent(address); } catch { /* shown as it is */ }
      return { target: s, host: address, reason: '', shown: '' };
    }
    if (!/^https?:/i.test(s)) return null;
    try { return { target: s, host: new URL(s).hostname, reason: '', shown: '' }; } catch { return null; }
  }

  /**
   * Fill the link status bar of a reading pane: the real target of the
   * link under the mouse with its host in bold; for a suspicious link a
   * warning first. Built from text nodes only (the address comes from the
   * message and must never become markup).
   * @param {HTMLElement} bar  #link-status
   * @param {string} url       address reported by the core ('' = none)
   * @param {Function} t       translation function
   * @param {HTMLElement} [below] element the bar stays above (attachment row)
   */
  function showLinkStatus(bar, url, t, below) {
    const d = describeLink(url);
    if (!bar) return;
    if (!d) { bar.classList.add('hidden'); bar.textContent = ''; return; }
    bar.textContent = '';
    bar.classList.toggle('warn', !!d.reason);
    if (d.reason) {
      const keys = { mismatch: 'linkStatusMismatch', punycode: 'linkStatusPunycode', ip: 'linkStatusIp', userinfo: 'linkStatusUserinfo' };
      const w = document.createElement('strong');
      w.className = 'ls-warn';
      w.textContent = `\u26A0\uFE0E ${t(keys[d.reason] || 'linkWarnTitle', { shown: d.shown, host: d.host })} `;
      bar.append(w);
    }
    // "https://" + bold host + rest, so the eye finds the real website.
    const i = d.target.indexOf(d.host);
    const target = document.createElement('span');
    target.className = 'ls-target';
    if (i >= 0 && d.host) {
      const host = document.createElement('b');
      host.textContent = d.host;
      const rest = d.target.slice(i + d.host.length);
      target.append(d.target.slice(0, i), host, rest.length > 300 ? `${rest.slice(0, 300)}…` : rest);
    } else target.textContent = d.target;
    bar.append(target);
    bar.style.bottom = `${(below && below.offsetHeight ? below.offsetHeight : 0) + 6}px`;
    bar.classList.remove('hidden');
  }

  /* ---------------------------------------------------------------- */
  /* Link detection                                                     */
  /* ---------------------------------------------------------------- */

  /**
   * Web and e-mail addresses written as plain text: "https://…", "http://…",
   * "www.…" and "name@example.com". Bare domains without "www." ("example.com")
   * are left alone, like in Thunderbird and Apple Mail: too many ordinary
   * words contain a dot (file names, version numbers).
   */
  const LINK_PATTERN = /\b(?:https?:\/\/|www\.)[^\s<>"'`\u00a0\u200b]+|\b[a-z0-9][a-z0-9._%+-]*@(?:[a-z0-9-]+\.)+[a-z]{2,}\b/gi;

  /** Elements whose text is never turned into links. */
  const NO_LINKS = new Set(['A', 'STYLE', 'SCRIPT', 'TEXTAREA', 'TITLE', 'BUTTON', 'SELECT', 'OPTION', 'SVG', 'MATH', 'HEAD']);

  /**
   * Remove punctuation that ends a sentence rather than the address:
   * "See https://example.com/page." -> without the full stop. A closing
   * bracket stays when the address has the opening one ("…/Foo_(bar)").
   */
  function trimLink(url) {
    let u = url;
    for (;;) {
      const last = u.slice(-1);
      if (/[.,;:!?'"*]/.test(last)) { u = u.slice(0, -1); continue; }
      const pairs = { ')': '(', ']': '[', '}': '{', '>': '<' };
      if (pairs[last]) {
        const opens = u.split(pairs[last]).length - 1;
        const closes = u.split(last).length - 1;
        if (closes > opens) { u = u.slice(0, -1); continue; }
      }
      return u;
    }
  }

  /**
   * The link target for an address found in the text, or '' when it is no
   * usable address. "www." gets "https://" (as browsers do today).
   */
  function linkTarget(found) {
    if (/^[^/:]+@/.test(found) && !/^www\./i.test(found)) return `mailto:${found}`;
    const href = /^www\./i.test(found) ? `https://${found}` : found;
    try {
      const u = new URL(href);
      if (!/^https?:$/.test(u.protocol) || !u.hostname.includes('.')) return '';
      return href;
    } catch { return ''; }
  }

  /**
   * Turn plain-text web and e-mail addresses of a document into links.
   * Only text outside existing links is changed; the text itself stays as
   * it is (only wrapped in <a>). Runs on the inert, sanitised document.
   * @param {Document} doc
   * @returns {number} number of links created
   */
  function linkify(doc) {
    if (!doc.body) return 0;
    const texts = [];
    const walker = doc.createTreeWalker(doc.body, 4 /* NodeFilter.SHOW_TEXT */);
    for (let n = walker.nextNode(); n; n = walker.nextNode()) {
      if (!/[@.]/.test(n.nodeValue)) continue;
      let skip = false;
      for (let p = n.parentNode; p && p !== doc.body; p = p.parentNode) {
        if (NO_LINKS.has(String(p.nodeName).toUpperCase())) { skip = true; break; }
      }
      if (!skip) texts.push(n);
    }
    let made = 0;
    for (const node of texts) {
      const value = node.nodeValue;
      const parts = [];
      let at = 0;
      for (const m of value.matchAll(LINK_PATTERN)) {
        const found = trimLink(m[0]);
        const href = linkTarget(found);
        if (!href) continue;
        if (m.index > at) parts.push(doc.createTextNode(value.slice(at, m.index)));
        const a = doc.createElement('a');
        a.setAttribute('href', href);
        a.textContent = found;
        parts.push(a);
        at = m.index + found.length;
        made++;
      }
      if (!parts.length) continue;
      if (at < value.length) parts.push(doc.createTextNode(value.slice(at)));
      node.replaceWith(...parts);
    }
    return made;
  }

  /* ---------------------------------------------------------------- */
  /* Message body                                                       */
  /* ---------------------------------------------------------------- */

  const BASE_STYLE = `body{font-family:system-ui,sans-serif;font-size:14px;color:#111;margin:16px;word-wrap:break-word}
    img{max-width:100%;height:auto}a{color:#0066cc}
    blockquote{margin:0 0 0 4px;padding-left:10px;border-left:3px solid #9bb7e0;color:#334}
    a.mails-warn{color:#b00020;text-decoration:underline dashed}a.mails-warn::before{content:"\\26A0\\FE0E\\00A0"}`;

  const escText = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

  /**
   * Prepare a message body.
   * @param {object} m parsed message ({html, text})
   * @param {{protect:boolean, warnLinks:boolean}} opts protect: tracking
   *        protection; warnLinks: route suspicious links through a question
   * @returns {{head:string, body:string, hasRemote:boolean, trackers:number, cleaned:number, warnings:number}}
   */
  function prepare(m, { protect = true, warnLinks = true } = {}) {
    const purify = root.DOMPurify;
    const clean = m.html
      ? purify.sanitize(m.html, { WHOLE_DOCUMENT: true, FORBID_TAGS: ['form', 'input', 'button'] })
      : `<html><body><pre style="white-space:pre-wrap;font-family:inherit">${escText(m.text)}</pre></body></html>`;
    const doc = new DOMParser().parseFromString(clean, 'text/html');
    // Addresses written as plain text become clickable (and are then
    // checked like every other link below).
    const linked = linkify(doc);
    let trackers = 0;
    let cleaned = 0;
    let warnings = 0;

    if (protect) {
      for (const img of [...doc.querySelectorAll('img')]) {
        if (isTracker(img)) { img.remove(); trackers++; }
      }
    }
    for (const a of doc.querySelectorAll('a[href]')) {
      let href = a.getAttribute('href').trim();
      if (!/^https?:/i.test(href)) continue;
      if (protect) {
        const better = cleanUrl(href);
        if (better) { href = better; a.setAttribute('href', href); cleaned++; }
      }
      // Hovering a link shows where it really leads.
      if (!a.getAttribute('title')) a.setAttribute('title', href);
      const reason = linkWarning(a, href);
      if (reason) {
        warnings++;
        a.classList.add('mails-warn');
        if (!warnLinks) continue;
        // Opened through Mails, which asks before following it (main.js).
        a.setAttribute('href', `mails-warn:?reason=${reason}&shown=${encodeURIComponent(shownHost(a.textContent))}&url=${encodeURIComponent(href)}`);
      }
    }
    const body = doc.body ? doc.body.innerHTML : '';
    const head = [...doc.head.querySelectorAll('style')].map((s) => s.outerHTML).join('');
    const hasRemote = /(src|background)\s*=\s*["']?\s*https?:|url\(\s*["']?https?:/i.test(head + body);
    return { head, body, hasRemote, trackers, cleaned, warnings, linked };
  }

  /** Content-Security-Policy for a rendered message. */
  function csp(remoteAllowed) {
    const imgSrc = remoteAllowed ? 'data: https: http:' : 'data:';
    return `default-src 'none'; img-src ${imgSrc}; style-src 'unsafe-inline' ${remoteAllowed ? 'https:' : ''}; font-src data:; form-action 'none'`;
  }

  /**
   * Complete document for the message iframe (srcdoc).
   * @returns {{html:string, hasRemote:boolean, trackers:number, cleaned:number, warnings:number}}
   */
  function body(m, opts = {}) {
    const p = prepare(m, opts);
    const html = `<!DOCTYPE html><html><head><meta charset="utf-8">
      <meta http-equiv="Content-Security-Policy" content="${csp(opts.remoteAllowed)}"><base target="_blank">
      <style>${BASE_STYLE}</style>${p.head}</head><body>${p.body}</body></html>`;
    return { ...p, html };
  }

  /* ---------------------------------------------------------------- */
  /* Sender                                                             */
  /* ---------------------------------------------------------------- */

  /**
   * Sender verification and warnings for the message header.
   * @param {object} m parsed message ({from, auth})
   * @param {Function} t translation function
   * @returns {{badge:''|'pass'|'fail', badgeText:string, badgeTitle:string, spoof:boolean}}
   */
  function senderInfo(m, t) {
    const from = (m.from || [])[0] || {};
    const domain = String(from.address || '').split('@')[1] || '';
    const a = m.auth;
    const out = { badge: '', badgeText: '', badgeTitle: '', spoof: false };
    if (a && a.verdict) {
      out.badge = a.verdict;
      out.badgeText = a.verdict === 'pass' ? t('senderVerified', { domain }) : t('senderNotVerified');
      out.badgeTitle = `SPF: ${a.spf || '–'} · DKIM: ${a.dkim || '–'} · DMARC: ${a.dmarc || '–'}` + (a.server ? ` (${a.server})` : '');
    }
    // "PayPal <service@paypal.com>" <evil@example.net>: the display name
    // contains another address than the real one.
    const inName = String(from.name || '').match(/[\w.+-]+@[\w-]+(\.[\w-]+)+/);
    if (inName && inName[0].toLowerCase() !== String(from.address || '').toLowerCase()) out.spoof = true;
    // First contact from a domain that looks like a known one (main/lookalike.js).
    const l = m.lookalike;
    const reasons = { homoglyph: 'lookalikeHomoglyph', typo: 'lookalikeTypo', tld: 'lookalikeTld', contains: 'lookalikeContains' };
    out.lookalike = l && reasons[l.reason] ? `${t(reasons[l.reason], { domain: l.domain, similar: l.similar })} ${t('lookalikeAdvice')}` : '';
    return out;
  }

  /* ---------------------------------------------------------------- */
  /* Encryption and signature                                           */
  /* ---------------------------------------------------------------- */

  /** Fingerprint in groups of four ("ABCD 1234 …"). */
  const formatFingerprint = (fp) => String(fp || '').toUpperCase().replace(/(.{4})/g, '$1 ').trim();

  /**
   * What the reading pane shows about encryption and signature
   * (main/mailcrypt.js describes the message in `m.security`).
   * @param {object} m parsed message
   * @param {Function} t translation function
   * @returns {{chips:Array<{cls:string, icon:string, text:string, title:string, signature?:object}>, error:string}}
   *   cls: 'enc' | 'good' | 'ok' | 'warn' | 'bad' | 'neutral'
   */
  function securityInfo(m, t) {
    const s = m && m.security;
    const out = { chips: [], error: '' };
    if (!s) return out;
    if (s.error) {
      const keys = { noKey: 'secNoKey', decryptFailed: 'secDecryptFailed', unsupported: 'secUnsupported' };
      out.error = t(keys[s.error] || 'secDecryptFailed');
    } else if (s.encrypted) {
      out.chips.push({ cls: 'enc', icon: 'lock', text: t(s.encrypted === 'smime' ? 'secEncryptedSmime' : 'secEncryptedPgp'), title: t('secEncryptedTip') });
    }
    const g = s.signature;
    if (g) {
      const who = (g.emails && g.emails[0]) || g.label || '';
      const lines = [];
      if (g.fingerprint) lines.push(t('secFingerprint', { fp: formatFingerprint(g.fingerprint) }));
      if (g.issuer) lines.push(t('secIssuer', { issuer: g.issuer }));
      let chip;
      if (g.status === 'good') {
        if (!g.fromMatch && !g.own) chip = { cls: 'warn', icon: 'seal', text: t('secSignedOther', { who }) };
        else if (g.type === 'smime' && !g.trusted && !g.verified) {
          chip = { cls: 'warn', icon: 'seal', text: t('secSignedUntrusted', { who }) };
          lines.push(t(g.reason === 'expired' ? 'secCertExpired' : 'secCertUntrustedTip'));
        } else if (g.verified) chip = { cls: 'good', icon: 'verified', text: t('secSignedVerified', { who }) };
        else {
          chip = { cls: 'ok', icon: 'seal', text: t('secSigned', { who }) };
          lines.push(t('secNotVerifiedTip'));
        }
      } else if (g.status === 'bad' && g.reason === 'revoked') {
        // The certificate was declared invalid by its authority (key
        // stolen, ...): whoever has the key may have signed.
        chip = { cls: 'bad', icon: 'warning', text: t('secSignedRevoked', { who }) };
        lines.push(t('secCertRevokedTip'));
      } else if (g.status === 'bad') {
        chip = { cls: 'bad', icon: 'warning', text: t('secSignatureBad') };
      } else {
        chip = { cls: 'neutral', icon: 'seal', text: t('secSignatureUnknown', { id: String(g.keyId || '').toUpperCase() || '?' }) };
        lines.push(t('secUnknownKeyTip'));
      }
      chip.title = lines.join('\n');
      chip.signature = g;
      out.chips.push(chip);
    }
    return out;
  }

  /* ---------------------------------------------------------------- */
  /* Printing                                                           */
  /* ---------------------------------------------------------------- */

  /**
   * Stand-alone page with the message header and body, for printing and
   * PDF export (rendered by the core in a hidden window).
   * @param {object} m parsed message
   * @param {{remoteAllowed:boolean, protect:boolean, t:Function, fmtAddrs:Function, fmtDate:Function, lang:string}} o
   */
  function printDocument(m, o) {
    const p = prepare(m, { protect: o.protect, warnLinks: false });
    const row = (label, value) => (value ? `<tr><th>${escText(label)}</th><td>${escText(value)}</td></tr>` : '');
    const atts = (m.attachments || []).map((a) => a.filename).join(', ');
    return `<!DOCTYPE html><html lang="${escText(o.lang || 'en')}"><head><meta charset="utf-8">
      <meta http-equiv="Content-Security-Policy" content="${csp(o.remoteAllowed)}">
      <title>${escText(m.subject || o.t('noSubject'))}</title>
      <style>${BASE_STYLE}
        body{margin:0}h1{font-size:18px;margin:0 0 8px}
        table.mails-head{border-collapse:collapse;margin-bottom:12px;font-size:12px}
        table.mails-head th{text-align:left;color:#555;font-weight:600;padding:1px 12px 1px 0;vertical-align:top}
        hr.mails-sep{border:0;border-top:1px solid #bbb;margin:0 0 14px}
        a.mails-warn::before{content:""}</style>${p.head}</head>
      <body><h1>${escText(m.subject || o.t('noSubject'))}</h1>
      <table class="mails-head">${row(o.t('from'), o.fmtAddrs(m.from))}${row(o.t('to'), o.fmtAddrs(m.to))}${row(o.t('cc'), o.fmtAddrs(m.cc))}
        ${row(o.t('date'), o.fmtDate(m.date))}${row(o.t('attachments'), atts)}</table>
      <hr class="mails-sep">${p.body}</body></html>`;
  }

  /**
   * Show a message body in a FRESH iframe that replaces the old one.
   *
   * A new iframe element gets a new browsing context every time, so nothing
   * of the previous message (scroll position, half-loaded images, selection)
   * can leak into the next one.
   *
   * The frame is sandboxed WITHOUT scripts ("allow-same-origin" only): no
   * code in a message ever runs. Same origin lets this window read the
   * selection (quote only the marked text), show where a link really leads
   * while the pointer rests on it (status bar, describeLink) and catch link
   * clicks, which are opened by the core (browser, composer or the warning
   * for suspicious links) - never inside the frame.
   *
   * @param {HTMLIFrameElement} old the iframe shown so far
   * @param {string} html complete document (body())
   * @param {(html:string) => Promise<string>} [prepare] adds the document's
   *   own Content-Security-Policy (bridge.js viewBody)
   * @returns {HTMLIFrameElement} the new iframe
   */
  function showInFrame(old, html, prepare) {
    const fresh = old.cloneNode(false);
    fresh.removeAttribute('srcdoc');
    fresh.removeAttribute('src');
    old.replaceWith(fresh);
    fresh.addEventListener('load', () => wireFrame(fresh));
    // Without a policy the message is not shown at all: an empty frame is
    // safer than one that could load remote content the user did not allow.
    Promise.resolve().then(() => (prepare ? prepare(html) : html)).then((doc) => {
      if (fresh.isConnected && typeof doc === 'string') fresh.srcdoc = doc;
    }, () => {});
    return fresh;
  }

  /** Link hover, link clicks and keyboard focus inside a message frame. */
  function wireFrame(frame) {
    let doc;
    try { doc = frame.contentDocument; } catch { return; }
    if (!doc) return;
    const api = window.mails;
    const linkOf = (node) => (node && node.closest ? node.closest('a[href], area[href]') : null);
    const hover = (url) => api && api.linkHover && api.linkHover(url);
    doc.addEventListener('mouseover', (e) => { const a = linkOf(e.target); hover(a ? a.href : ''); });
    doc.addEventListener('mouseout', (e) => { if (linkOf(e.target) && !linkOf(e.relatedTarget)) hover(''); });
    doc.addEventListener('focusin', (e) => { const a = linkOf(e.target); hover(a ? a.href : ''); });
    doc.addEventListener('click', (e) => {
      const a = linkOf(e.target);
      if (!a) return;
      e.preventDefault();
      const href = a.getAttribute('href') || '';
      // In-page anchors (#section) stay in the message.
      if (href.startsWith('#')) {
        const target = doc.getElementById(href.slice(1)) || doc.getElementsByName(href.slice(1))[0];
        if (target) target.scrollIntoView();
        return;
      }
      if (api && api.openLink) api.openLink(a.href).catch(() => {});
    }, true);
    // Forms in messages never submit (the policy forbids it as well).
    doc.addEventListener('submit', (e) => e.preventDefault(), true);
    // Keyboard shortcuts typed while the frame has focus reach the window.
    doc.addEventListener('keydown', (e) => {
      const copy = new KeyboardEvent('keydown', e);
      if (!document.dispatchEvent(copy)) e.preventDefault();
    });
  }

  root.MailRender = { body, senderInfo, printDocument, cleanUrl, isTracker, linkWarning, baseDomain, shownHost, showInFrame, linkify, trimLink, linkTarget, describeLink, showLinkStatus, securityInfo, formatFingerprint };
})(typeof window !== 'undefined' ? window : globalThis);
