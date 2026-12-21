'use strict';
/**
 * Print window (see print.html and src-tauri/src/print.rs).
 *
 * The page to print was built by the main window (render.js printDocument):
 * sanitised message, header block and its own Content-Security-Policy that
 * keeps remote content out unless the user allowed it for this message.
 * It replaces this document; then the core opens the print dialog or writes
 * the PDF file. No script of the message can run: the page has none, and
 * the window's policy only allows the program's own scripts.
 */
(async function () {
  const core = window.__TAURI__ && window.__TAURI__.core;
  if (!core) return;
  const call = (channel, ...args) => core.invoke('api', { channel, args });
  let html = '';
  try { html = await call('print:document'); } catch { html = ''; }
  if (!html) return;
  document.open();
  document.write(html);
  document.close();
  // Pictures have to be there before the page is laid out for printing.
  const images = Array.from(document.images).filter((img) => !img.complete);
  await Promise.race([
    Promise.all(images.map((img) => new Promise((resolve) => { img.onload = resolve; img.onerror = resolve; }))),
    new Promise((resolve) => setTimeout(resolve, 5000))
  ]);
  call('print:ready').catch(() => {});
})();
