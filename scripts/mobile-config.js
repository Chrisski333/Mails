#!/usr/bin/env node
'use strict';
/**
 * Extra build configuration for the phone apps, written to the file named
 * as first argument and passed to `tauri android|ios build --config <file>`.
 *
 * Gmail's sign-in on phones returns to the app through a link whose scheme
 * is the reversed OAuth client ID ("com.googleusercontent.apps.1234-abc"),
 * so the app has to register that scheme - which depends on the client ID
 * the build is made with (MAILS_GOOGLE_ANDROID_CLIENT_ID or
 * MAILS_GOOGLE_IOS_CLIENT_ID, see src-tauri/src/oauth.rs). Without a client
 * ID only the fixed schemes of tauri.conf.json are registered.
 *
 *   node scripts/mobile-config.js out.json android|ios
 */
const fs = require('node:fs');
const path = require('node:path');

const [out, platform] = process.argv.slice(2);
if (!out || !['android', 'ios'].includes(platform)) {
  console.error('usage: mobile-config.js <out.json> android|ios');
  process.exit(2);
}
const conf = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'src-tauri', 'tauri.conf.json'), 'utf8'));
const mobile = conf.plugins['deep-link'].mobile.slice();
const id = (platform === 'android' ? process.env.MAILS_GOOGLE_ANDROID_CLIENT_ID : process.env.MAILS_GOOGLE_IOS_CLIENT_ID) || '';
if (/^[a-z0-9.-]+$/i.test(id.trim())) {
  mobile.push({ scheme: [id.trim().split('.').reverse().join('.')], appLink: false });
}
fs.writeFileSync(out, JSON.stringify({ plugins: { 'deep-link': { mobile } } }, null, 2));
console.log(`${mobile.length} link schemes for ${platform}`);
