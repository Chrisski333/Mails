/*
 * Search operators ("advanced search").
 *
 * The search field understands, besides plain words, a few operators in the
 * style of Gmail and Thunderbird's quick search:
 *
 *   from:anna            sender (name or address) contains "anna"
 *   to:team@example.org  a recipient contains it
 *   subject:invoice      the subject contains it
 *   body:"exact words"   the text contains it
 *   has:attachment       messages with attachments
 *   is:unread / is:read / is:flagged / is:unflagged / is:answered
 *   after:2026-01-31     received on or after that day (also 31.01.2026,
 *                        2026/01/31, or relative: 7d, 2w, 3m, 1y ago)
 *   before:2026-02-01    received before that day (the day itself excluded)
 *   larger:2M  smaller:500K   size in bytes, K, M or G
 *
 * Values with spaces are written in quotes (subject:"monthly report"); a
 * quoted phrase without operator must occur as it is. Every condition must
 * hold (AND). Anything else that looks like "word:word" (a URL, a time) is
 * searched as plain text, so ordinary searches never change meaning.
 *
 * This file parses the query into a plain structure and translates it for
 * the different places that search:
 *   - toImap   ImapFlow's search object (IMAP SEARCH, RFC 3501/9051)
 *   - toGmail  Gmail's own search syntax (which has the same operators)
 *   - toJmap   a JMAP Email/query FilterOperator (RFC 8621)
 *   - toGraph  Microsoft Graph: $search (KQL) and/or $filter
 *   - matches  a check of one message summary, for places that filter
 *              themselves (POP3's local store, smart mailboxes, the cache)
 * The SQL for the local cache is built in cache.js from the same structure.
 *
 * Written as a small UMD module like i18n.js: in Node.js it is require()d,
 * in the window it is loaded with a <script> tag as window.SearchQuery.
 */
(function (root) {
  'use strict';

  /** Recognised operators (lower case) and what they fill. */
  const FIELDS = { from: 'from', to: 'to', subject: 'subject', body: 'body' };
  const IS = new Set(['unread', 'read', 'flagged', 'unflagged', 'answered', 'unanswered', 'starred', 'unstarred']);
  const HAS = new Set(['attachment', 'attachments']);

  /** Upper bounds keep absurd input from building absurd server queries. */
  const MAX_TERMS = 16;
  const MAX_TERM = 200;

  /** An empty parsed query. */
  function empty() {
    return { text: [], from: [], to: [], subject: [], body: [], attachment: false, is: {}, after: '', before: '', larger: 0, smaller: 0 };
  }

  /** "YYYY-MM-DD" of a local date. */
  function ymd(d) {
    const p = (n) => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
  }

  /**
   * A date value of after: / before: as "YYYY-MM-DD", or '' when it is
   * none. Accepted: 2026-01-31, 2026/01/31, 31.01.2026, 31.1.26 and
   * relative 7d, 2w, 3m, 1y (that long ago from `now`).
   */
  function parseDate(value, now = new Date()) {
    const v = String(value || '').trim();
    let m = /^(\d{4})[-/](\d{1,2})[-/](\d{1,2})$/.exec(v);
    let y; let mo; let d;
    if (m) { [, y, mo, d] = m.map(Number); }
    else if ((m = /^(\d{1,2})\.(\d{1,2})\.(\d{2}|\d{4})$/.exec(v))) {
      d = Number(m[1]); mo = Number(m[2]); y = Number(m[3]);
      if (y < 100) y += 2000;
    } else if ((m = /^(\d{1,4})([dwmy])$/i.exec(v))) {
      const n = Number(m[1]);
      const date = new Date(now.getFullYear(), now.getMonth(), now.getDate());
      const unit = m[2].toLowerCase();
      if (unit === 'd') date.setDate(date.getDate() - n);
      if (unit === 'w') date.setDate(date.getDate() - 7 * n);
      if (unit === 'm') date.setMonth(date.getMonth() - n);
      if (unit === 'y') date.setFullYear(date.getFullYear() - n);
      return ymd(date);
    } else {
      return '';
    }
    const date = new Date(y, mo - 1, d);
    // 31.02. and similar do not exist.
    if (date.getFullYear() !== y || date.getMonth() !== mo - 1 || date.getDate() !== d) return '';
    return ymd(date);
  }

  /** A size of larger: / smaller: in bytes (0 = none): 500, 500K, 2M, 1G. */
  function parseSize(value) {
    const m = /^(\d+(?:[.,]\d+)?)\s*([kmg]?)b?$/i.exec(String(value || '').trim());
    if (!m) return 0;
    const n = Number(m[1].replace(',', '.'));
    const f = { '': 1, k: 1024, m: 1024 ** 2, g: 1024 ** 3 }[m[2].toLowerCase()];
    return Math.round(n * f);
  }

  /**
   * Split the input into tokens: words, "quoted phrases" and key:value or
   * key:"quoted value" pairs.
   */
  function tokens(input) {
    const out = [];
    const re = /(?:([A-Za-z]+):)?(?:"([^"]*)"?|(\S+))/g;
    const s = String(input || '');
    let m;
    while ((m = re.exec(s)) && out.length < 64) {
      out.push({ key: m[1] ? m[1].toLowerCase() : '', value: (m[2] ?? m[3] ?? '').slice(0, MAX_TERM), quoted: m[2] != null, raw: m[0] });
    }
    return out;
  }

  /**
   * Parse what the user typed.
   * @param {string} input the search text
   * @param {Date} [now] reference for relative dates (tests)
   * @returns {{text:string[], from:string[], to:string[], subject:string[], body:string[],
   *   attachment:boolean, is:{seen?:boolean, flagged?:boolean, answered?:boolean},
   *   after:string, before:string, larger:number, smaller:number}}
   */
  function parse(input, now = new Date()) {
    const q = empty();
    for (const tk of tokens(input)) {
      const v = tk.value.trim();
      if (FIELDS[tk.key] && v) { q[FIELDS[tk.key]].push(v); continue; }
      if (tk.key === 'is' && IS.has(v.toLowerCase())) {
        const w = v.toLowerCase();
        if (w === 'unread') q.is.seen = false;
        if (w === 'read') q.is.seen = true;
        if (w === 'flagged' || w === 'starred') q.is.flagged = true;
        if (w === 'unflagged' || w === 'unstarred') q.is.flagged = false;
        if (w === 'answered') q.is.answered = true;
        if (w === 'unanswered') q.is.answered = false;
        continue;
      }
      if (tk.key === 'has' && HAS.has(v.toLowerCase())) { q.attachment = true; continue; }
      if ((tk.key === 'after' || tk.key === 'since') && parseDate(v, now)) { q.after = parseDate(v, now); continue; }
      if ((tk.key === 'before' || tk.key === 'until') && parseDate(v, now)) { q.before = parseDate(v, now); continue; }
      if (tk.key === 'larger' && parseSize(v)) { q.larger = parseSize(v); continue; }
      if (tk.key === 'smaller' && parseSize(v)) { q.smaller = parseSize(v); continue; }
      // No operator (or an unknown one, e.g. "http://…" or "10:30"): text.
      const text = tk.key ? tk.raw.replace(/"/g, '') : v;
      if (text) q.text.push(text);
    }
    for (const k of ['text', 'from', 'to', 'subject', 'body']) q[k] = q[k].slice(0, MAX_TERMS);
    return q;
  }

  /** Does the query contain anything at all? */
  function isEmpty(q) {
    return !q.text.length && !q.from.length && !q.to.length && !q.subject.length && !q.body.length &&
      !q.attachment && !Object.keys(q.is).length && !q.after && !q.before && !q.larger && !q.smaller;
  }

  /** Does the query use any operator (more than plain words)? */
  function hasOperators(q) {
    return !isEmpty({ ...q, text: [] });
  }

  /** Quote a value for a query text when it has spaces. */
  const quote = (v) => (/\s/.test(v) ? `"${v.replace(/"/g, '')}"` : v.replace(/"/g, ''));

  /** Turn a parsed query back into text (the search dialog fills the field with it). */
  function format(q) {
    const parts = [];
    for (const k of ['from', 'to', 'subject', 'body']) for (const v of q[k] || []) parts.push(`${k}:${quote(v)}`);
    if (q.attachment) parts.push('has:attachment');
    if (q.is?.seen === false) parts.push('is:unread');
    if (q.is?.seen === true) parts.push('is:read');
    if (q.is?.flagged === true) parts.push('is:flagged');
    if (q.is?.flagged === false) parts.push('is:unflagged');
    if (q.is?.answered === true) parts.push('is:answered');
    if (q.is?.answered === false) parts.push('is:unanswered');
    if (q.after) parts.push(`after:${q.after}`);
    if (q.before) parts.push(`before:${q.before}`);
    const size = (n) => (n % 1048576 === 0 ? `${n / 1048576}M` : n % 1024 === 0 ? `${n / 1024}K` : String(n));
    if (q.larger) parts.push(`larger:${size(q.larger)}`);
    if (q.smaller) parts.push(`smaller:${size(q.smaller)}`);
    for (const v of q.text || []) parts.push(quote(v));
    return parts.join(' ');
  }

  /** Start of a "YYYY-MM-DD" day in local time. */
  const dayStart = (s) => { const [y, m, d] = s.split('-').map(Number); return new Date(y, m - 1, d); };

  /* -------------------------------------------------------------- */
  /* Checking one message summary                                    */
  /* -------------------------------------------------------------- */

  const lower = (s) => String(s || '').toLowerCase();
  const addr = (a) => `${a?.name || ''} ${a?.address || ''}`;

  /**
   * Does a message summary match? Plain words look at subject, sender and
   * recipients; body: terms need the message text (`bodyText`), without it
   * they are not checked (the caller asked the server for them).
   * @param {object} m summary { subject, from, to, date, seen, flagged, answered, size, hasAttachments }
   * @param {object} q parsed query
   * @param {string} [bodyText] the text of the message, if known
   */
  function matches(m, q, bodyText) {
    const subject = lower(m.subject);
    const from = lower(addr(m.from));
    const to = lower([...(m.to || []), ...(m.cc || [])].map(addr).join(' '));
    const body = bodyText == null ? null : lower(bodyText);
    const all = `${subject} ${from} ${to} ${body || ''}`;
    if (!q.text.every((w) => all.includes(lower(w)))) return false;
    if (!q.from.every((w) => from.includes(lower(w)))) return false;
    if (!q.to.every((w) => to.includes(lower(w)))) return false;
    if (!q.subject.every((w) => subject.includes(lower(w)))) return false;
    if (body != null && !q.body.every((w) => body.includes(lower(w)))) return false;
    if (q.attachment && !m.hasAttachments) return false;
    for (const [k, v] of Object.entries(q.is)) if (!!m[k] !== v) return false;
    const date = new Date(m.date);
    if (q.after && !(date >= dayStart(q.after))) return false;
    if (q.before && !(date < dayStart(q.before))) return false;
    if (q.larger && !((m.size || 0) > q.larger)) return false;
    if (q.smaller && !((m.size || 0) < q.smaller)) return false;
    return true;
  }

  /* -------------------------------------------------------------- */
  /* IMAP                                                            */
  /* -------------------------------------------------------------- */

  /**
   * ImapFlow search object. ImapFlow takes one value per key; further
   * conditions with the same key are put into a nested single-element
   * `or`, which ImapFlow compiles to a parenthesised group - still an AND.
   * has:attachment asks for multipart/mixed messages (IMAP cannot ask for
   * attachments directly; this is what most clients do).
   */
  function toImap(q) {
    const conds = [];
    for (const w of q.text) conds.push({ or: [{ subject: w }, { from: w }, { to: w }, { body: w }] });
    for (const w of q.from) conds.push({ from: w });
    for (const w of q.to) conds.push({ to: w });
    for (const w of q.subject) conds.push({ subject: w });
    for (const w of q.body) conds.push({ body: w });
    if (q.attachment) conds.push({ header: { 'content-type': 'multipart/mixed' } });
    if (q.is.seen === true) conds.push({ seen: true });
    if (q.is.seen === false) conds.push({ unseen: true });
    if (q.is.flagged === true) conds.push({ flagged: true });
    if (q.is.flagged === false) conds.push({ unflagged: true });
    if (q.is.answered === true) conds.push({ answered: true });
    if (q.is.answered === false) conds.push({ unanswered: true });
    if (q.after) conds.push({ since: dayStart(q.after) });
    if (q.before) conds.push({ before: dayStart(q.before) });
    if (q.larger) conds.push({ larger: q.larger });
    if (q.smaller) conds.push({ smaller: q.smaller });
    if (!conds.length) return { all: true };
    // Merge into one object as long as keys do not collide; the rest goes
    // into a nested group.
    const build = (list) => {
      const obj = {};
      const rest = [];
      for (const c of list) {
        const k = Object.keys(c)[0];
        if (k in obj) rest.push(c); else obj[k] = c[k];
      }
      if (rest.length) {
        const inner = build(rest);
        if ('or' in obj) return { ...obj, not: { not: inner } };
        obj.or = [inner];
      }
      return obj;
    };
    return build(conds);
  }

  /* -------------------------------------------------------------- */
  /* Gmail                                                           */
  /* -------------------------------------------------------------- */

  /**
   * Gmail's search syntax (the q parameter of messages.list). Gmail knows
   * no "answered", so is:answered is left out there.
   */
  function toGmail(q) {
    const g = (v) => `(${quote(v)})`;
    const parts = [];
    for (const k of ['from', 'to', 'subject']) for (const v of q[k]) parts.push(`${k}:${g(v)}`);
    for (const v of q.body) parts.push(quote(v));
    if (q.attachment) parts.push('has:attachment');
    if (q.is.seen === false) parts.push('is:unread');
    if (q.is.seen === true) parts.push('is:read');
    if (q.is.flagged === true) parts.push('is:starred');
    if (q.is.flagged === false) parts.push('-is:starred');
    // Gmail's after: is inclusive of the day, before: exclusive, like here.
    if (q.after) parts.push(`after:${q.after.replace(/-/g, '/')}`);
    if (q.before) parts.push(`before:${q.before.replace(/-/g, '/')}`);
    if (q.larger) parts.push(`larger:${q.larger}`);
    if (q.smaller) parts.push(`smaller:${q.smaller}`);
    for (const v of q.text) parts.push(quote(v));
    return parts.join(' ');
  }

  /* -------------------------------------------------------------- */
  /* JMAP                                                            */
  /* -------------------------------------------------------------- */

  /** UTC timestamp of a local day start (JMAP UTCDate). */
  const utc = (s) => dayStart(s).toISOString().replace(/\.\d{3}Z$/, 'Z');

  /**
   * JMAP Email/query filter (RFC 8621 section 4.4.1) for one mailbox:
   * a FilterOperator AND of single conditions.
   */
  function toJmap(q, mailboxId) {
    const conds = [{ inMailbox: mailboxId }];
    for (const w of q.text) conds.push({ text: w });
    for (const k of ['from', 'to', 'subject', 'body']) for (const w of q[k]) conds.push({ [k]: w });
    if (q.attachment) conds.push({ hasAttachment: true });
    const kw = { seen: '$seen', flagged: '$flagged', answered: '$answered' };
    for (const [k, v] of Object.entries(q.is)) conds.push(v ? { hasKeyword: kw[k] } : { notKeyword: kw[k] });
    if (q.after) conds.push({ after: utc(q.after) });
    if (q.before) conds.push({ before: utc(q.before) });
    // JMAP's minSize is "at least", maxSize "less than".
    if (q.larger) conds.push({ minSize: q.larger + 1 });
    if (q.smaller) conds.push({ maxSize: q.smaller });
    return conds.length === 1 ? conds[0] : { operator: 'AND', conditions: conds };
  }

  /* -------------------------------------------------------------- */
  /* Microsoft Graph                                                 */
  /* -------------------------------------------------------------- */

  /**
   * Microsoft Graph cannot combine $search with $filter. Words (plain,
   * from:, to:, subject:, body:) need $search (KQL); everything else can
   * be done with $filter, which also allows sorting and paging. When
   * $search is needed, the flags are checked on the results instead
   * (`post`: the remaining conditions for matches()).
   * @returns {{search?: string, filter?: string, post: object|null}}
   */
  function toGraph(q) {
    const kql = (v) => v.replace(/["\\]/g, ' ').trim().split(/\s+/).filter(Boolean);
    const words = [];
    for (const v of q.text) words.push(...kql(v));
    for (const k of ['from', 'to', 'subject', 'body']) for (const v of q[k]) words.push(...kql(v).map((w) => `${k}:${w}`));
    if (words.length) {
      if (q.attachment) words.push('hasattachments:true');
      if (q.after) words.push(`received>=${q.after}`);
      if (q.before) words.push(`received<${q.before}`);
      // Flags and size: checked on the results (KQL has no read state).
      const is = {};
      if (q.is.seen != null) is.seen = q.is.seen;
      if (q.is.flagged != null) is.flagged = q.is.flagged;
      const post = { ...empty(), is, larger: q.larger, smaller: q.smaller };
      return { search: words.join(' '), post: isEmpty(post) ? null : post };
    }
    // receivedDateTime first: Graph refuses a $filter whose first property
    // differs from the $orderby property ("InefficientFilter").
    const f = [`receivedDateTime ge ${q.after ? dayStart(q.after).toISOString() : '1900-01-01T00:00:00Z'}`];
    if (q.before) f.push(`receivedDateTime lt ${dayStart(q.before).toISOString()}`);
    if (q.is.seen != null) f.push(`isRead eq ${q.is.seen}`);
    if (q.is.flagged === true) f.push("flag/flagStatus eq 'flagged'");
    if (q.is.flagged === false) f.push("flag/flagStatus ne 'flagged'");
    if (q.attachment) f.push('hasAttachments eq true');
    // Size is not filterable: checked on the results. Graph does not tell
    // whether a message was answered, so is:answered is left out.
    const post = { ...empty(), larger: q.larger, smaller: q.smaller };
    return { filter: f.join(' and '), post: isEmpty(post) ? null : post };
  }

  const api = { parse, format, isEmpty, hasOperators, matches, toImap, toGmail, toJmap, toGraph, parseDate, parseSize };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  else root.SearchQuery = api;
})(typeof window !== 'undefined' ? window : globalThis);
