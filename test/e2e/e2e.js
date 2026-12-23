// End-to-end test of the real program against a local GreenMail server
// (IMAP, POP3 and SMTP over TLS), driven through tauri-driver and the
// WebDriver of the system's web view. Started by run.sh, which sets up
// the mail server, a test certificate authority and a virtual display.
//
// Every request goes through the same bridge the interface uses
// (window.mails), so this covers the whole path: interface → IPC → Rust
// core → mail server and back; at the end the interface itself is clicked.
const fs = require('node:fs');
const D = 'http://127.0.0.1:4444';
const APP = process.env.MAILS_BINARY || require('node:path').join(__dirname, '..', '..', 'src-tauri', 'target', 'debug', 'mails');
const OUT = process.env.E2E_OUT || __dirname;
async function wd(method, path, body) {
  const r = await fetch(D + path, { method, headers: { 'content-type': 'application/json' }, body: body ? JSON.stringify(body) : undefined });
  const j = await r.json();
  if (j.value && j.value.error) throw new Error(path + ': ' + j.value.error + ' ' + j.value.message);
  return j.value;
}
let sid;
const run = (fn, ...args) => wd('POST', `/session/${sid}/execute/async`, {
  script: `const done = arguments[arguments.length - 1]; (${fn}).apply(null, Array.from(arguments).slice(0, -1)).then((v) => done({ ok: v }), (e) => done({ err: e && (e.code + ': ' + e.message) || String(e) }));`,
  args
});
const shot = async (name) => fs.writeFileSync(require('node:path').join(OUT, name), Buffer.from(await wd('GET', `/session/${sid}/screenshot`), 'base64'));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const results = [];
function check(name, cond, detail = '') { results.push(`${cond ? 'PASS' : 'FAIL'} ${name}${detail ? ' - ' + detail : ''}`); }

(async () => {
  const s = await wd('POST', '/session', { capabilities: { alwaysMatch: { 'tauri:options': { application: APP } } } });
  sid = s.sessionId;
  await sleep(4000);
  const account = {
    provider: 'imap', protocol: 'imap', label: 'Anna', name: 'Anna Test', email: 'anna@localhost', username: 'anna', authType: 'password',
    secret: 'secret', pageSize: 50, identities: [], cleanup: { trash: 0, junk: 0 },
    incoming: { host: 'localhost', port: 3993, secure: true }, smtp: { host: 'localhost', port: 3465, secure: true }
  };
  let r = await run((a) => window.mails.saveAccount(a), account);
  check('add IMAP account (TLS, login)', !!r.ok, JSON.stringify(r).slice(0, 200));
  const id = r.ok && (r.ok.id || r.ok);
  r = await run((id) => window.mails.folders(id), id);
  check('list folders', Array.isArray(r.ok) && r.ok.length > 0, JSON.stringify(r).slice(0, 200));
  r = await run((id) => window.mails.send(id, { to: 'anna@localhost, bob@localhost', cc: '', bcc: '', subject: 'E2E Grüße', text: 'Hallo Welt, äöü\n', html: '<!DOCTYPE html><html><body><p>Hallo <b>Welt</b>, äöü</p></body></html>', identity: null, priority: '', receipt: false, security: { sign: false, encrypt: false }, attachments: [] }), id);
  check('send over SMTP', !r.err, JSON.stringify(r).slice(0, 200));
  await sleep(2000);
  r = await run((id) => window.mails.list(id, 'INBOX', 0, ''), id);
  const msgs = r.ok && (r.ok.messages || r.ok);
  check('message arrives in INBOX', Array.isArray(msgs) && msgs.some((m) => m.subject === 'E2E Grüße'), JSON.stringify(r).slice(0, 300));
  const m = Array.isArray(msgs) && msgs.find((x) => x.subject === 'E2E Grüße');
  if (m) {
    r = await run((id, uid) => window.mails.get(id, 'INBOX', uid, {}), id, m.uid);
    check('read message (umlauts, HTML)', r.ok && /äöü/.test(r.ok.text || '') && /<b>Welt<\/b>/.test(r.ok.html || ''), JSON.stringify(r).slice(0, 300));
  }
  // OpenPGP: own key, then a signed and encrypted message to oneself.
  r = await run((id) => window.mails.cryptoGenerate(id), id);
  check('generate OpenPGP key', !!r.ok, JSON.stringify(r).slice(0, 200));
  r = await run((id) => window.mails.cryptoPlan(id, ['anna@localhost'], false), id);
  check('encryption plan', r.ok && r.ok.encryptMethod === 'pgp', JSON.stringify(r).slice(0, 300));
  r = await run((id) => window.mails.send(id, { to: 'anna@localhost', cc: '', bcc: '', subject: 'Geheim', text: 'Vertraulich äöü\n', html: undefined, identity: null, priority: '', receipt: false, security: { sign: true, encrypt: true }, attachments: [] }), id);
  check('send signed + encrypted', !r.err, JSON.stringify(r).slice(0, 200));
  await sleep(2000);
  r = await run((id) => window.mails.list(id, 'INBOX', 0, ''), id);
  const list2 = r.ok && (r.ok.messages || r.ok);
  const g = Array.isArray(list2) && list2.find((x) => x.subject === 'Geheim' || x.subject === '...');
  check('encrypted message arrives', !!g, JSON.stringify(list2 && list2.map((x) => x.subject)));
  if (g) {
    r = await run((id, uid) => window.mails.get(id, 'INBOX', uid, {}), id, g.uid);
    const sec = r.ok && r.ok.security;
    check('decrypt + verify', r.ok && /Vertraulich äöü/.test(r.ok.text || '') && sec && sec.encrypted === 'pgp' && sec.signature && sec.signature.status === 'good' && r.ok.subject === 'Geheim', JSON.stringify({ subject: r.ok && r.ok.subject, sec, err: r.err }).slice(0, 400));
  }
  // Flags, folders, move, delete (IMAP).
  if (m) {
    r = await run((id, uid) => window.mails.setFlags(id, 'INBOX', uid, { seen: true, flagged: true }), id, m.uid);
    check('set flags', !r.err, JSON.stringify(r).slice(0, 200));
    r = await run((id) => window.mails.list(id, 'INBOX', 0, ''), id);
    const f = r.ok && r.ok.messages.find((x) => x.subject === 'E2E Grüße');
    check('flags read back from the server', f && f.flagged === true && f.seen === true, JSON.stringify(f).slice(0, 200));
    r = await run((id) => window.mails.createFolder(id, '', 'Archiv Ä'), id);
    check('create folder (non-ASCII name)', !r.err, JSON.stringify(r).slice(0, 200));
    r = await run((id) => window.mails.folders(id), id);
    const target = r.ok && r.ok.find((x) => x.name === 'Archiv Ä');
    check('folder listed', !!target, JSON.stringify(r.ok && r.ok.map((x) => x.path)));
    if (target) {
      r = await run((id, uid, t) => window.mails.move(id, 'INBOX', uid, t), id, m.uid, target.path);
      check('move message', !r.err, JSON.stringify(r).slice(0, 200));
      r = await run((id, t) => window.mails.list(id, t, 0, ''), id, target.path);
      const moved = r.ok && r.ok.messages.find((x) => x.subject === 'E2E Grüße');
      check('message in target folder', !!moved, JSON.stringify(r).slice(0, 200));
      if (moved) {
        r = await run((id, t, uid) => window.mails.remove(id, t, uid), id, target.path, moved.uid);
        check('delete message', !r.err, JSON.stringify(r).slice(0, 200));
      }
    }
  }
  // POP3 account of the second user (implicit TLS).
  const pop = { provider: 'pop3', protocol: 'pop3', label: 'Bob', name: 'Bob', email: 'bob@localhost', username: 'bob', authType: 'password', secret: 'secret', pageSize: 50, identities: [], cleanup: { trash: 0, junk: 0 }, deleteFromServer: false,
    incoming: { host: 'localhost', port: 3995, secure: true }, smtp: { host: 'localhost', port: 3465, secure: true } };
  r = await run((a) => window.mails.saveAccount(a), pop);
  const bob = r.ok;
  check('add POP3 account', !!bob, JSON.stringify(r).slice(0, 200));
  r = await run((id) => window.mails.folders(id), bob);
  const inbox = r.ok && (r.ok.find((x) => x.role === 'inbox') || r.ok[0]);
  r = await run((id, p) => window.mails.list(id, p, 0, ''), bob, inbox ? inbox.path : 'INBOX');
  check('POP3 download', r.ok && r.ok.messages.some((x) => x.subject === 'E2E Grüße'), JSON.stringify(r).slice(0, 300));
  // The interface: open the inbox and the message.
  await run(async () => { location.reload(); });
  await sleep(4000);
  const el = await wd('POST', `/session/${sid}/element`, { using: 'xpath', value: "//aside[@id='sidebar']//*[contains(@class,'folder')][.//span[normalize-space()='Inbox']]" }).catch((e) => ({ e: e.message }));
  if (el && !el.e) {
    await wd('POST', `/session/${sid}/element/${Object.values(el)[0]}/click`, {});
    await sleep(2500);
    const row = await wd('POST', `/session/${sid}/element`, { using: 'css selector', value: '#message-list > li' }).catch(() => null);
    if (row) { await wd('POST', `/session/${sid}/element/${Object.values(row)[0]}/click`, {}); await sleep(2500); }
    check('interface shows inbox and opens a message', !!row);
  } else check('interface shows inbox', false, el.e);
  await shot('e2e-inbox.png');
  await wd('DELETE', `/session/${sid}`);
  console.log(results.join('\n'));
  process.exitCode = results.some((x) => x.startsWith('FAIL')) ? 1 : 0;
})().catch(async (e) => { console.log(results.join('\n')); console.log('ERROR', e.message); process.exitCode = 1; if (sid) await wd('DELETE', `/session/${sid}`).catch(() => {}); });
