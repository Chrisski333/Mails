'use strict';
/**
 * Rules (filters) and blocked senders (user interface).
 *
 * Loaded before app.js; shares its globals (state, api, t, esc, $, guard,
 * toast, icon, ...). The rules are stored in the settings and carried out
 * by the core on new messages of the inbox (src-tauri/src/rules.rs).
 */

const RULE_FIELDS = [['from', 'ruleFrom'], ['to', 'ruleTo'], ['subject', 'subject'], ['any', 'ruleAny'],
  ['hasAttachments', 'hasAttachments'], ['priority', 'priority']];
const RULE_OPS = [['contains', 'opContains'], ['notContains', 'opNotContains'], ['is', 'opIs'], ['startsWith', 'opStartsWith'], ['endsWith', 'opEndsWith']];
const RULE_ACTIONS = [['move', 'actMove'], ['read', 'markRead'], ['flag', 'flag'], ['tag', 'actTag'], ['delete', 'actTrash'], ['junk', 'markSpam']];

/** One line describing a rule (for the list). */
function ruleSummary(r) {
  const cond = r.conditions.map((c) => {
    const field = t(RULE_FIELDS.find((f) => f[0] === c.field)?.[1] || 'ruleAny');
    if (c.field === 'hasAttachments') return `${field}: ${t(c.value === 'no' ? 'no' : 'yes')}`;
    if (c.field === 'priority') return `${field}: ${t({ high: 'priorityHigh', low: 'priorityLow' }[c.value] || 'priorityNormal')}`;
    return `${field} ${t(RULE_OPS.find((o) => o[0] === c.op)?.[1] || 'opContains')} „${c.value}“`;
  }).join(r.match === 'any' ? ` ${t('ruleOr')} ` : ` ${t('ruleAnd')} `);
  const acts = r.actions.map((a) => {
    const label = t(RULE_ACTIONS.find((x) => x[0] === a.type)?.[1] || 'actMove');
    // "Set tag: Work" (a deleted tag is shown as "?").
    if (a.type === 'tag') { const tag = allTags().find((x) => x.id === a.tagId); return `${label}: ${tag ? tagName(tag) : '?'}`; }
    return label;
  }).join(', ');
  return `${cond} → ${acts}`;
}

/** The rules window: rules, "apply now" and the blocked senders. */
function openRulesDialog() {
  const dlg = $('#modal');
  if (dlg.open && dlg.dataset.kind === 'compose') { toast(t('composerOpen'), true); return; }
  let rules = structuredClone(state.settings.rules || []);
  let blocked = [...(state.settings.blockedSenders || [])];
  dlg.dataset.kind = 'rules';
  dlg.innerHTML = `
    <div class="modal-head">${icon('rules')} ${esc(t('rules'))}</div>
    <div class="modal-body">
      <p class="hint">${esc(t('rulesHint'))}</p>
      <fieldset><legend>${esc(t('rules'))}</legend>
        <div id="r-list" class="stack"></div>
        <div class="row"><button id="r-new">${icon('add')}<span>${esc(t('newRule'))}</span></button>
          <span class="spacer"></span>
          <button id="r-apply">${icon('rules')}<span>${esc(t('applyRulesNow'))}</span></button></div>
      </fieldset>
      <fieldset><legend>${esc(t('blockedSenders'))}</legend>
        <p class="hint">${esc(t('blockedHint'))}</p>
        <div id="r-blocked" class="chips"></div>
        <div class="row"><input id="r-block-input" placeholder="name@example.com / @example.com">
          <button id="r-block-add">${icon('block')}<span>${esc(t('block'))}</span></button></div>
      </fieldset>
    </div>
    <div class="modal-foot"><span class="spacer"></span>
      <button id="r-cancel">${esc(t('cancel'))}</button><button id="r-save" class="primary">${esc(t('save'))}</button></div>`;

  const render = () => {
    const list = $('#r-list', dlg);
    list.innerHTML = rules.length ? '' : `<p class="muted">${esc(t('noRules'))}</p>`;
    rules.forEach((r, i) => {
      const row = document.createElement('div');
      row.className = 'rule-row';
      const acc = r.accountId ? accountById(r.accountId) : null;
      row.innerHTML = `<input type="checkbox" ${r.enabled ? 'checked' : ''} title="${esc(t('ruleEnabled'))}">
        <div class="rule-text"><strong></strong><div class="muted"></div></div>
        <button class="icon-btn r-up" title="${esc(t('moveUp'))}" ${i ? '' : 'disabled'}>${icon('chevron', 'up')}</button>
        <button class="icon-btn r-edit" title="${esc(t('edit'))}">${icon('edit')}</button>
        <button class="icon-btn danger r-del" title="${esc(t('remove'))}">${icon('trash')}</button>`;
      $('strong', row).textContent = r.name || t('newRule');
      $('.muted', row).textContent = `${acc ? accountLabel(acc) : t('allAccounts')} · ${ruleSummary(r)}`;
      $('input', row).onchange = (e) => { r.enabled = e.target.checked; };
      $('.r-up', row).onclick = () => { [rules[i - 1], rules[i]] = [rules[i], rules[i - 1]]; render(); };
      $('.r-edit', row).onclick = async () => { const res = await editRule(r); if (res) { rules[i] = res; render(); } };
      $('.r-del', row).onclick = () => { rules.splice(i, 1); render(); };
      list.append(row);
    });
    const box = $('#r-blocked', dlg);
    box.innerHTML = blocked.length ? '' : `<span class="muted">${esc(t('noBlocked'))}</span>`;
    blocked.forEach((b, i) => {
      const chip = document.createElement('span');
      chip.className = 'chip';
      chip.innerHTML = `${icon('block')}<span></span><button class="chip-remove" title="${esc(t('unblock'))}">${icon('close')}</button>`;
      $('span', chip).textContent = b;
      $('button', chip).onclick = () => { blocked.splice(i, 1); render(); };
      box.append(chip);
    });
  };
  const save = async () => {
    state.settings = await guard(() => api.saveSettings({ rules, blockedSenders: blocked })) || state.settings;
    // The core keeps only well-formed rules.
    rules = structuredClone(state.settings.rules || []);
    blocked = [...(state.settings.blockedSenders || [])];
  };
  $('#r-new', dlg).onclick = async () => {
    const res = await editRule(null);
    if (res) { rules.push(res); render(); }
  };
  $('#r-apply', dlg).onclick = async () => {
    await save();
    render();
    const ids = [...new Set(rules.filter((r) => r.enabled).flatMap((r) => (r.accountId ? [r.accountId] : state.accounts.map((a) => a.id))))];
    if (blocked.length) for (const a of state.accounts) if (!ids.includes(a.id)) ids.push(a.id);
    let n = 0;
    for (const id of ids) n += await guard(() => api.applyRules(id)) || 0;
    toast(t('rulesApplied', { n }));
    refreshAll();
  };
  const addBlocked = () => {
    const v = $('#r-block-input', dlg).value.trim().toLowerCase();
    if (!/^[^\s@]*@[^\s@]+\.[^\s@]+$/.test(v)) { toast(t('invalidAddress'), true); return; }
    if (!blocked.includes(v)) blocked.push(v);
    $('#r-block-input', dlg).value = '';
    render();
  };
  $('#r-block-add', dlg).onclick = addBlocked;
  $('#r-block-input', dlg).onkeydown = (e) => { if (e.key === 'Enter') { e.preventDefault(); addBlocked(); } };
  $('#r-cancel', dlg).onclick = () => dlg.close();
  $('#r-save', dlg).onclick = async () => { await save(); dlg.close(); };
  dlg.onclose = () => { delete dlg.dataset.kind; dlg.onclose = null; };
  render();
  dlg.showModal();
}

/**
 * Edit one rule in the small dialog. Resolves to the changed rule or null.
 * @param {object|null} rule null = new rule
 */
function editRule(rule) {
  return new Promise((resolve) => {
    const r = structuredClone(rule || {
      id: uid(), name: '', enabled: true, accountId: state.current?.accountId || '', match: 'all',
      conditions: [{ field: 'from', op: 'contains', value: '' }], actions: [{ type: 'move', folder: '' }], stop: false
    });
    const dlg = $('#picker');
    const opts = (list, value) => list.map(([v, key]) => `<option value="${v}" ${v === value ? 'selected' : ''}>${esc(t(key))}</option>`).join('');
    const render = () => {
      dlg.innerHTML = `<div class="modal-head">${esc(rule ? t('editRule') : t('newRule'))}</div>
        <div class="modal-body stack rule-edit">
          <label class="field">${esc(t('ruleName'))} <input id="re-name" value="${esc(r.name)}"></label>
          <label class="field">${esc(t('account'))} <select id="re-acc"><option value="">${esc(t('allAccounts'))}</option>
            ${state.accounts.map((a) => `<option value="${esc(a.id)}" ${a.id === r.accountId ? 'selected' : ''}>${esc(accountLabel(a))}</option>`).join('')}</select></label>
          <label class="field">${esc(t('ruleIf'))} <select id="re-match">
            <option value="all" ${r.match === 'all' ? 'selected' : ''}>${esc(t('matchAll'))}</option>
            <option value="any" ${r.match === 'any' ? 'selected' : ''}>${esc(t('matchAny'))}</option></select></label>
          <div id="re-conds" class="stack"></div>
          <button id="re-add-cond" class="ab-more">${icon('add')}<span>${esc(t('addCondition'))}</span></button>
          <strong>${esc(t('ruleThen'))}</strong>
          <div id="re-acts" class="stack"></div>
          <button id="re-add-act" class="ab-more">${icon('add')}<span>${esc(t('addAction'))}</span></button>
          <label class="check"><input type="checkbox" id="re-stop" ${r.stop ? 'checked' : ''}> <span>${esc(t('ruleStop'))}</span></label>
        </div>
        <div class="modal-foot"><span class="spacer"></span><button id="re-cancel">${esc(t('cancel'))}</button>
          <button id="re-ok" class="primary">${esc(t('ok'))}</button></div>`;
      const conds = $('#re-conds', dlg);
      r.conditions.forEach((c, i) => {
        const row = document.createElement('div');
        row.className = 'row';
        const valueInput = c.field === 'hasAttachments'
          ? `<select class="re-val"><option value="yes" ${c.value !== 'no' ? 'selected' : ''}>${esc(t('yes'))}</option><option value="no" ${c.value === 'no' ? 'selected' : ''}>${esc(t('no'))}</option></select>`
          : c.field === 'priority'
            ? `<select class="re-val">${opts([['high', 'priorityHigh'], ['normal', 'priorityNormal'], ['low', 'priorityLow']], c.value || 'high')}</select>`
            : `<select class="re-op">${opts(RULE_OPS, c.op)}</select><input class="re-val" value="${esc(c.value)}">`;
        row.innerHTML = `<select class="re-field">${opts(RULE_FIELDS, c.field)}</select>${valueInput}
          <button class="icon-btn danger" title="${esc(t('remove'))}" ${r.conditions.length > 1 ? '' : 'disabled'}>${icon('close')}</button>`;
        $('.re-field', row).onchange = (e) => {
          c.field = e.target.value;
          c.value = c.field === 'hasAttachments' ? 'yes' : c.field === 'priority' ? 'high' : '';
          render();
        };
        if ($('.re-op', row)) $('.re-op', row).onchange = (e) => { c.op = e.target.value; };
        $('.re-val', row).oninput = $('.re-val', row).onchange = (e) => { c.value = e.target.value; };
        if (c.field === 'priority' && !c.value) c.value = 'high';
        $('button', row).onclick = () => { r.conditions.splice(i, 1); render(); };
        conds.append(row);
      });
      const acts = $('#re-acts', dlg);
      r.actions.forEach((a, i) => {
        const row = document.createElement('div');
        row.className = 'row';
        row.innerHTML = `<select class="re-type">${opts(RULE_ACTIONS, a.type)}</select>
          ${a.type === 'move' ? '<select class="re-folder"></select>' : ''}
          ${a.type === 'tag' ? `<select class="re-tag">${allTags().map((tag) => `<option value="${esc(tag.id)}" ${tag.id === a.tagId ? 'selected' : ''}>${esc(tagName(tag))}</option>`).join('')}</select>` : ''}
          <button class="icon-btn danger" title="${esc(t('remove'))}" ${r.actions.length > 1 ? '' : 'disabled'}>${icon('close')}</button>`;
        $('.re-type', row).onchange = (e) => {
          a.type = e.target.value;
          if (a.type !== 'move') delete a.folder; else a.folder = '';
          if (a.type !== 'tag') delete a.tagId; else a.tagId = allTags()[0]?.id || '';
          render();
        };
        const tagSel = $('.re-tag', row);
        if (tagSel) tagSel.onchange = (e) => { a.tagId = e.target.value; };
        const sel = $('.re-folder', row);
        if (sel) {
          if (!r.accountId) {
            sel.innerHTML = `<option value="">${esc(t('ruleChooseAccount'))}</option>`;
            sel.disabled = true;
          } else {
            fillMoveSelect(sel, r.accountId, null);
            sel.value = a.folder || '';
            sel.onchange = (e) => { a.folder = e.target.value; };
          }
        }
        $('button', row).onclick = () => { r.actions.splice(i, 1); render(); };
        acts.append(row);
      });
      $('#re-name', dlg).oninput = (e) => { r.name = e.target.value; };
      $('#re-acc', dlg).onchange = (e) => { r.accountId = e.target.value; r.actions.forEach((a) => { if (a.type === 'move') a.folder = ''; }); render(); };
      $('#re-match', dlg).onchange = (e) => { r.match = e.target.value; };
      $('#re-stop', dlg).onchange = (e) => { r.stop = e.target.checked; };
      $('#re-add-cond', dlg).onclick = () => { r.conditions.push({ field: 'subject', op: 'contains', value: '' }); render(); };
      $('#re-add-act', dlg).onclick = () => { r.actions.push({ type: 'read' }); render(); };
      $('#re-cancel', dlg).onclick = () => { result = null; dlg.close(); };
      $('#re-ok', dlg).onclick = () => {
        const empty = r.conditions.some((c) => !['hasAttachments', 'priority'].includes(c.field) && c.op !== 'notContains' && !c.value.trim());
        if (empty) { toast(t('ruleNeedsValue'), true); return; }
        if (r.actions.some((a) => a.type === 'move' && !a.folder)) { toast(t('ruleNeedsFolder'), true); return; }
        if (!r.name.trim()) r.name = r.conditions[0].value || t('newRule');
        result = r;
        dlg.close();
      };
    };
    let result = null;
    dlg.onclose = () => { dlg.onclose = null; resolve(result); };
    render();
    dlg.showModal();
  });
}
