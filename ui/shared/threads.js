'use strict';
/**
 * Conversation view: group messages into threads (like Apple Mail).
 *
 * Messages belong to the same conversation when
 *  1. the server says so (Gmail thread id, Graph conversation id, IMAP
 *     servers with THREADID/X-GM-THRID), or
 *  2. one answers the other (In-Reply-To = Message-ID of the other), or
 *  3. they have the same subject after removing "Re:", "Fwd:", "AW:", ...
 *     and at least one of them is a reply. Two unrelated messages that are
 *     both called "Hello" are therefore not merged.
 *
 * Usable in the renderer (window.Threads) and in Node.js (unit tests).
 */
(function (root, factory) {
  if (typeof module === 'object' && module.exports) module.exports = factory();
  else root.Threads = factory();
})(typeof self !== 'undefined' ? self : this, function () {
  /** Reply/forward prefixes in the languages Mails supports and beyond. */
  const PREFIX = /^\s*((re|aw|sv|vs|ant|antw|antwort|r|rif|res|ynt|fwd?|wg|tr|vb|vl|rv|i|enc|doorst|ats)(\[\d+\])?\s*:\s*)+/i;

  /** Subject without reply/forward prefixes and list tags, lower-case. */
  function normSubject(s) {
    let out = String(s || '');
    // Repeat because tags and prefixes may alternate: "Re: [list] AW: Text"
    for (let i = 0; i < 5; i++) out = out.replace(PREFIX, '').replace(/^\s*\[[^\]]{1,40}\]\s*/, '');
    return out.trim().replace(/\s+/g, ' ').toLowerCase();
  }

  const isReply = (m) => !!m.inReplyTo || PREFIX.test(m.subject || '');

  /**
   * Group messages into threads.
   * @param {Array<object>} messages summaries (uid, subject, date, messageId, inReplyTo, threadId, seen, flagged, ...)
   * @param {(m:object) => string} keyOf unique key of a message
   * @returns {Array<{key:string, messages:object[], latest:object, unread:number, flagged:boolean}>}
   *          threads sorted by their newest message; messages newest first
   */
  function groupThreads(messages, keyOf) {
    // Union-find over message indices.
    const parent = messages.map((_, i) => i);
    const find = (i) => (parent[i] === i ? i : (parent[i] = find(parent[i])));
    const union = (a, b) => { const ra = find(a), rb = find(b); if (ra !== rb) parent[Math.max(ra, rb)] = Math.min(ra, rb); };

    const byThreadId = new Map();
    const byMessageId = new Map();
    const bySubject = new Map();
    messages.forEach((m, i) => {
      if (m.threadId) {
        const k = `${m.accountId || ''}|${m.threadId}`;
        if (byThreadId.has(k)) union(i, byThreadId.get(k)); else byThreadId.set(k, i);
      }
      if (m.messageId) byMessageId.set(m.messageId, i);
    });
    messages.forEach((m, i) => {
      if (m.inReplyTo && byMessageId.has(m.inReplyTo)) union(i, byMessageId.get(m.inReplyTo));
      const subj = normSubject(m.subject);
      if (!subj) return;
      const entry = bySubject.get(subj);
      if (!entry) { bySubject.set(subj, { first: i, reply: isReply(m) }); return; }
      if (entry.reply || isReply(m)) { union(i, entry.first); entry.reply = true; }
    });

    const groups = new Map();
    messages.forEach((m, i) => {
      const r = find(i);
      if (!groups.has(r)) groups.set(r, []);
      groups.get(r).push(m);
    });
    const threads = [...groups.values()].map((list) => {
      list.sort((a, b) => String(b.date).localeCompare(String(a.date)));
      const oldest = list[list.length - 1];
      return {
        key: 't:' + keyOf(oldest),
        messages: list,
        latest: list[0],
        unread: list.filter((m) => !m.seen).length,
        flagged: list.some((m) => m.flagged)
      };
    });
    return threads.sort((a, b) => String(b.latest.date).localeCompare(String(a.latest.date)));
  }

  return { groupThreads, normSubject };
});
