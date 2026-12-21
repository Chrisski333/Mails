/**
 * Warnings before sending (point 10 of the suggestions):
 *
 *  - openRecipients: many recipients see each other in "To" and "Cc"
 *    (their addresses are given away; often "Bcc" was meant, e.g. for an
 *    invitation to a club). From `threshold` addresses on (default 10).
 *  - external: the message goes to colleagues of the own domain AND to
 *    people outside it. That mixture is where an internal discussion most
 *    often reaches an outsider by mistake. Messages that go only outside
 *    (the normal case for most people) are not questioned, nor are senders
 *    with an address of a public mail service (gmail.com, web.de, ...),
 *    whose "domain" is shared by millions of strangers.
 *  - replyAll: "Reply all" to many people (from `threshold` recipients);
 *    often only the sender was meant.
 *
 * Pure functions on the address fields, shared by the composer
 * (renderer/compose.js) and the unit tests.
 */
(function (root) {
  'use strict';

  /** Public mail services: their users share a domain without belonging together. */
  const PUBLIC_DOMAINS = new Set([
    'gmail.com', 'googlemail.com', 'msn.com', 'icloud.com', 'me.com', 'mac.com', 'ymail.com', 'web.de', 't-online.de', 'freenet.de', 'arcor.de', 'mail.de', 'posteo.de',
    'posteo.net', 'mailbox.org', 'proton.me', 'protonmail.com', 'pm.me', 'tutanota.com', 'tuta.io', 'fastmail.com', 'fastmail.fm',
    'zoho.com', 'yandex.com', 'yandex.ru', 'mail.ru', 'orange.fr', 'free.fr', 'laposte.net', 'libero.it', 'virgilio.it',
    'seznam.cz', 'centrum.cz', 'wp.pl', 'o2.pl', 'onet.pl', 'interia.pl', 'azet.sk', 'zoznam.sk', 'bluewin.ch', 'online.no',
    'telia.com', 'ziggo.nl', 'kpnmail.nl', 'xs4all.nl', 'eircom.net', 'btinternet.com', 'sapo.pt', 'terra.es', 'hey.com'
  ]);

  /** Services with one domain per country (outlook.com, gmx.net, yahoo.co.uk, ...). */
  const PUBLIC_FAMILIES = /^(outlook|hotmail|live|yahoo|gmx|aol)\.[a-z]{2,3}(\.[a-z]{2})?$/;
  const isPublic = (domain) => PUBLIC_DOMAINS.has(domain) || PUBLIC_FAMILIES.test(domain);

  /** Defaults of the settings (settings.sendWarnings). */
  const DEFAULTS = { openRecipients: true, external: true, replyAll: true, threshold: 10 };

  /** Settings as given, completed and checked. */
  function settingsOf(raw) {
    const s = raw && typeof raw === 'object' ? raw : {};
    const n = Math.round(Number(s.threshold));
    return {
      openRecipients: s.openRecipients !== false,
      external: s.external !== false,
      replyAll: s.replyAll !== false,
      threshold: Number.isFinite(n) && n >= 2 && n <= 500 ? n : DEFAULTS.threshold
    };
  }

  /**
   * Addresses of a recipient field ("Anna <anna@x.org>, b@y.org; ...").
   * Commas inside quotes ("Doe, John" <j@x.org>) do not separate.
   * @returns {{text:string, address:string}[]} address in lower case
   */
  function parseField(value) {
    const out = [];
    let cur = '';
    let quoted = false;
    let angle = false;
    const push = () => {
      const text = cur.trim();
      cur = '';
      if (!text) return;
      const m = /<([^<>\s]+@[^<>\s]+)>/.exec(text) || /([^\s<>"',;]+@[^\s<>"',;]+)/.exec(text);
      out.push({ text, address: m ? m[1].toLowerCase() : '' });
    };
    for (const ch of String(value || '')) {
      if (ch === '"') quoted = !quoted;
      else if (ch === '<' && !quoted) angle = true;
      else if (ch === '>' && !quoted) angle = false;
      if ((ch === ',' || ch === ';') && !quoted && !angle) push();
      else cur += ch;
    }
    push();
    return out;
  }

  const domainOf = (address) => String(address || '').split('@')[1]?.toLowerCase() || '';
  /** Same organisation: same domain, or one a subdomain of the other (mail.firma.de / firma.de). */
  const sameOrg = (a, b) => a === b || a.endsWith(`.${b}`) || b.endsWith(`.${a}`);

  /**
   * The warnings for a message.
   * @param {object} msg { from: address, to, cc, bcc: field values, replyAll: boolean }
   * @param {object} settings settings.sendWarnings
   * @returns {object[]} [{ kind: 'openRecipients', count } | { kind: 'external', domains: [...], addresses: [...] }
   *          | { kind: 'replyAll', count }]
   */
  function check(msg, settings) {
    const s = settingsOf(settings);
    const to = parseField(msg.to);
    const cc = parseField(msg.cc);
    const bcc = parseField(msg.bcc);
    const own = String(msg.from || '').toLowerCase();
    const open = [...to, ...cc].filter((r) => r.address && r.address !== own);
    const all = [...open, ...bcc.filter((r) => r.address && r.address !== own)];
    const unique = (list) => [...new Set(list.map((r) => r.address))];
    const warnings = [];
    if (msg.replyAll && s.replyAll && unique(all).length >= s.threshold) {
      warnings.push({ kind: 'replyAll', count: unique(all).length });
    }
    if (s.openRecipients && unique(open).length >= s.threshold) {
      warnings.push({ kind: 'openRecipients', count: unique(open).length });
    }
    const ownDomain = domainOf(own);
    if (s.external && ownDomain && !isPublic(ownDomain)) {
      const addresses = unique(all);
      const inside = addresses.filter((a) => sameOrg(domainOf(a), ownDomain));
      const outside = addresses.filter((a) => !sameOrg(domainOf(a), ownDomain));
      if (inside.length && outside.length) {
        warnings.push({ kind: 'external', domains: [...new Set(outside.map(domainOf))].sort(), addresses: outside });
      }
    }
    return warnings;
  }

  /**
   * "Move to Bcc": every open recipient becomes a blind copy; "To" keeps
   * the sender's own address (many servers refuse a message without "To").
   * @returns {{to:string, cc:string, bcc:string}}
   */
  function moveToBcc(msg) {
    const seen = new Set();
    const bcc = [...parseField(msg.bcc), ...parseField(msg.to), ...parseField(msg.cc)]
      .filter((r) => r.address !== String(msg.from || '').toLowerCase())
      .filter((r) => { const k = r.address || r.text; if (seen.has(k)) return false; seen.add(k); return true; });
    return { to: msg.fromText || msg.from || '', cc: '', bcc: bcc.map((r) => r.text).join(', ') };
  }

  const api = { PUBLIC_DOMAINS, isPublic, DEFAULTS, settingsOf, parseField, check, moveToBcc, domainOf };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.SendChecks = api;
})(typeof window !== 'undefined' ? window : globalThis);
