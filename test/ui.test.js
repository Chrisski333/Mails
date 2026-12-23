'use strict';
/**
 * Checks of the web interface that need no window:
 *  - every script of the interface is valid JavaScript;
 *  - every language has the same texts as English;
 *  - every request the interface sends (bridge.js) is answered by the core;
 *  - the texts the core embeds (src-tauri/i18n.json) are up to date.
 *
 *   node --test "test/*.test.js"
 */
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { execFileSync } = require('node:child_process');

const root = path.join(__dirname, '..');
const ui = path.join(root, 'ui');

/** Files below a folder (without third-party code). */
function files(dir, ext) {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) return e.name === 'vendor' ? [] : files(p, ext);
    return e.name.endsWith(ext) ? [p] : [];
  });
}

test('every interface script parses', () => {
  for (const file of files(ui, '.js')) {
    assert.doesNotThrow(() => new vm.Script(fs.readFileSync(file, 'utf8'), { filename: file }), file);
  }
});

test('every language has all texts', () => {
  const { STRINGS } = require('../ui/shared/i18n.js');
  const en = Object.keys(STRINGS.en);
  for (const [lang, texts] of Object.entries(STRINGS)) {
    const missing = en.filter((k) => !(k in texts));
    assert.deepStrictEqual(missing, [], `${lang} lacks texts`);
  }
});

test('every request of the interface has a handler in the core', () => {
  const bridge = fs.readFileSync(path.join(ui, 'bridge.js'), 'utf8');
  const channels = new Set([...bridge.matchAll(/call\('([a-zA-Z]+:[a-zA-Z]+)'/g)].map((m) => m[1]));
  assert.ok(channels.size > 100, 'channels found');
  const core = files(path.join(root, 'src-tauri', 'src'), '.rs').map((f) => fs.readFileSync(f, 'utf8')).join('\n');
  const handled = new Set([...core.matchAll(/"([a-zA-Z]+:[a-zA-Z]+)"/g)].map((m) => m[1]));
  const missing = [...channels].filter((c) => !handled.has(c));
  assert.deepStrictEqual(missing, []);
});

test('the texts embedded in the core are up to date', () => {
  execFileSync(process.execPath, [path.join(root, 'scripts', 'gen-i18n.js'), '--check'], { stdio: 'pipe' });
});
