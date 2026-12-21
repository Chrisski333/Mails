#!/usr/bin/env node
'use strict';
/**
 * Extract the texts the Rust core needs from ui/shared/i18n.js.
 *
 * The core translates its own menus, tray menu, dialogs and notifications.
 * Instead of keeping a second copy of the translations, this script finds
 * every key the Rust sources use - `tr(lang, "key")`, `tv(lang, "key", …)`,
 * `t("key")`
 * or a key listed in `I18N_KEYS` - and writes those texts for all languages
 * to src-tauri/i18n.json, which the core embeds at build time.
 *
 *   node scripts/gen-i18n.js          write the file
 *   node scripts/gen-i18n.js --check  fail when the file is out of date (CI, tests)
 */
const fs = require('node:fs');
const path = require('node:path');
const I18N = require('../ui/shared/i18n.js');

const root = path.join(__dirname, '..');
const srcDir = path.join(root, 'src-tauri', 'src');
const out = path.join(root, 'src-tauri', 'i18n.json');

/** All .rs files below a folder. */
function sources(dir) {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) return sources(p);
    return e.name.endsWith('.rs') ? [p] : [];
  });
}

const keys = new Set();
for (const file of sources(srcDir)) {
  const text = fs.readFileSync(file, 'utf8');
  for (const m of text.matchAll(/\bt[rv]\(\s*[^,()]+,\s*"([A-Za-z0-9_]+)"/g)) keys.add(m[1]);
  // Inside a function that already knows the language: t("key").
  for (const m of text.matchAll(/\bt\(\s*"([A-Za-z0-9_]+)"\s*\)/g)) keys.add(m[1]);
  for (const block of text.matchAll(/I18N_KEYS[^=]*=\s*&?\[([\s\S]*?)\];/g)) {
    for (const m of block[1].matchAll(/"([A-Za-z0-9_]+)"/g)) keys.add(m[1]);
  }
}
const missing = [...keys].filter((k) => !(k in I18N.STRINGS.en));
if (missing.length) {
  console.error(`Keys used by the core but missing in i18n.js (en): ${missing.join(', ')}`);
  process.exit(1);
}

const sorted = [...keys].sort();
const data = { languages: I18N.LANGUAGES, strings: {} };
for (const lang of Object.keys(I18N.STRINGS).sort()) {
  const table = {};
  for (const k of sorted) {
    const v = I18N.STRINGS[lang][k];
    if (typeof v === 'string' && (lang === 'en' || v !== I18N.STRINGS.en[k])) table[k] = v;
  }
  data.strings[lang] = table;
}
const json = `${JSON.stringify(data, null, 1)}\n`;

if (process.argv.includes('--check')) {
  const now = fs.existsSync(out) ? fs.readFileSync(out, 'utf8') : '';
  if (now !== json) {
    console.error('src-tauri/i18n.json is out of date: run "npm run i18n".');
    process.exit(1);
  }
  console.log(`i18n.json up to date (${sorted.length} keys).`);
} else {
  fs.writeFileSync(out, json);
  console.log(`Wrote ${path.relative(root, out)} (${sorted.length} keys, ${Object.keys(data.strings).length} languages).`);
}
