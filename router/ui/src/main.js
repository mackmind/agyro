import { App, applyDocumentTheme, applyHostStyleVariables } from '@modelcontextprotocol/ext-apps';
import { z } from 'zod';
import { getStoredLang, setStoredLang, resolveLang, createT } from './i18n.js';
import { agyroIconSvg } from './icon.js';

const app = new App({ name: 'agyro', version: '3.2.0' }, {});
const root = document.getElementById('root');

const DEFAULT_TIERS = ['neon', 'helium', 'advanced', 'reviewer', 'coder', 'routine', 'multimodal'];
const ACP_ENGINES = ['commandcode', 'perch', 'vibe', 'opencode', 'freebuff', 'dirac'];
const getTierNames = (st) => {
  const keys = Object.keys(st?.tiers || {});
  return keys.length ? keys : DEFAULT_TIERS;
};

let T = createT('en');
const currentLang = () => resolveLang(S.hostCtx, S.state?.locale);
const tierLabel = (name) => {
  const k = `tier_${name}`;
  const v = T(k);
  return v === k ? name : v;
};

const S = {
  state: null,
  hostCtx: null,
  langPref: getStoredLang(),
  tab: 'all', // 'all' | tierName | 'usage'
  filter: 'all',
  pinned: null,
  adding: false,
  showKeys: false,
  confirm: null,
  tests: {},
  notice: '',
  error: false,
  busy: false,
  loading: false,
  showRecent: false,
  usagePeriod: '7d',
  usageReport: null,
  externalBalances: null,
  assignRouteId: '',
  caps: { context: false },
  form: { type: 'openai_chat', engine: 'commandcode', id: '', label: '', model: '', baseUrl: '', apiKeyEnv: '', aliases: '', tags: '', localHealthCheck: false },
};

let pollTimer = null;
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

const FILTERS = [
  ['all', 'filter_all', () => true],
  ['acp', 'filter_acp', (r) => r.type === 'acp'],
  ['rest', 'filter_rest', (r) => r.type === 'openai_chat'],
  ['opencode', 'filter_opencode', (r) => r.engine === 'opencode'],
  ['vibe', 'filter_vibe', (r) => r.engine === 'vibe'],
  ['perch', 'filter_perch', (r) => r.engine === 'perch'],
  ['dirac', 'filter_dirac', (r) => r.engine === 'dirac'],
  ['freebuff', 'filter_freebuff', (r) => r.engine === 'freebuff'],
  ['commandcode', 'filter_commandcode', (r) => r.engine === 'commandcode'],
  ['free', 'filter_free', (r) => r.tags.includes('free')],
  ['active', 'filter_active', (r) => r.enabled],
];

const EFFORT_OPTS = [
  ['auto', 'effort_auto'], ['ultra', 'effort_ultra'], ['max', 'effort_max'],
  ['xhigh', 'effort_xhigh'], ['high', 'effort_high'], ['medium', 'effort_medium'], ['low', 'effort_low'], ['off', 'effort_off'],
];
const CTX_OPTS = [['auto', 'ctx_auto'], ['1m', 'ctx_1m'], ['200k', 'ctx_200k']];
const PERMISSION_POLICY_OPTS = [
  ['turbo', 'perm_turbo'],
  ['edits_only', 'perm_edits_only'],
  ['ask', 'perm_ask'],
];
const TIER_PERMISSION_POLICY_OPTS = [
  ['inherit', 'tier_perm_inherit'],
  ['turbo', 'tier_perm_turbo'],
  ['edits_only', 'tier_perm_edits_only'],
  ['ask', 'tier_perm_ask'],
];

function applyCtx(ctx) {
  if (ctx) {
    S.hostCtx = ctx;
    if (ctx.theme) applyDocumentTheme(ctx.theme);
    if (ctx.styles?.variables) applyHostStyleVariables(ctx.styles.variables);
  }
  document.documentElement.lang = currentLang();
}

function schedulePoll() {
  if (pollTimer) { clearTimeout(pollTimer); pollTimer = null; }
  if (S.state?.activeTasks?.length) {
    pollTimer = setTimeout(async () => {
      pollTimer = null;
      if (!S.busy && S.state?.activeTasks?.length) await act({ action: 'refresh' }, true);
      else schedulePoll();
    }, 3000);
  }
}

function activeBanner(tasks) {
  if (!tasks?.length) return '';
  const now = Date.now();
  return tasks.map((task) => {
    const sec = Math.max(0, Math.round((now - Date.parse(task.startedAt)) / 1000));
    return `<div class="active-banner"><span class="dot"></span><strong>${esc(T('working'))}</strong> ${esc(task.label)} <span class="pill info">${esc(task.engine)} · ${esc(task.model)}</span>${task.callerTag ? ` <span class="pill">${esc(task.callerTag)}</span>` : ''} <span class="pill">${sec} s</span>${task.note ? ` <span class="pill warn">${esc(task.note)}</span>` : ''} <span class="model">${esc(task.taskPreview)}</span></div>`;
  }).join('');
}

function recentSection(runs) {
  if (!runs?.length) return '';
  const items = S.showRecent
    ? runs.slice(0, 5).map((r) => {
      const cls = r.status === 'ok' ? 'ok' : (r.status === 'needs_decision' ? 'warn' : 'bad');
      const meta = [r.appliedEffort && `effort:${r.appliedEffort}`, r.appliedContextWindow && `ctx:${r.appliedContextWindow}`, r.limitKind && `limit:${r.limitKind}`].filter(Boolean).join(' · ');
      return `<div class="recent-item"><span class="pill ${cls}">${esc(r.status)}</span><strong>${esc(r.routeId)}</strong>${r.callerTag ? `<span class="pill">${esc(r.callerTag)}</span>` : ''}<span class="pill">${(r.durationMs / 1000).toFixed(1)} s</span>${meta ? `<span class="pill info">${esc(meta)}</span>` : ''}<span class="model">${esc(r.taskPreview)}</span></div>`;
    }).join('')
    : '';
  return `<div class="recent"><div class="row"><strong>${esc(T('recent_runs', { n: runs.length }))}</strong><span class="sp"></span><button data-act="togglerecent">${esc(S.showRecent ? T('hide') : T('show'))}</button></div>${items}</div>`;
}

function card(r, idx, total, tierName = null) {
  const rank = tierName ? idx + 1 : r.rank;
  const testRes = S.tests[r.id];
  const cd = S.state?.cooldowns?.[r.id];
  const cbRoute = S.state?.circuitBreakers?.routes?.[r.id];
  const ewma = S.state?.adaptiveScores?.[r.id];
  const key = r.type === 'openai_chat'
    ? `<span class="pill ${r.keySet ? 'ok' : 'bad'}">${esc(r.apiKeyEnv)} ${r.keySet ? '✓' : esc(T('missing'))}</span>`
    : `<span class="pill info">${esc(r.engine || 'commandcode')} ACP</span>`;
  const local = r.localHealthCheck ? `<span class="pill ${r.localOnline ? 'ok' : 'bad'}">${esc(T('local_prefix'))} ${r.localOnline ? 'online' : 'offline'}</span>` : '';
  const cdPill = cd ? `<span class="pill ${cd.kind === 'auth_expired' || cd.kind === 'model_unavailable' ? 'bad' : 'warn'}" title="${esc(cd.reason)}">${esc(cd.kind)}${cd.remainingSec != null ? ` ${cd.remainingSec}s` : ''}</span>` : '';
  const cbPill = cbRoute && cbRoute.state !== 'CLOSED' ? `<span class="pill ${cbRoute.state === 'OPEN' ? 'bad' : 'warn'}" title="Circuit Breaker: ${esc(cbRoute.reason || cbRoute.kind || '')}">CB:${esc(cbRoute.state)}</span>` : '';
  const ewmaPill = ewma?.eligible ? `<span class="pill info" title="EWMA OK=${Math.round((ewma.ewmaOk || 0) * 100)}% · avg=${Math.round((ewma.ewmaLatencyMs || 0) / 1000)}s · n=${ewma.samples}">EWMA ${Number(ewma.score || 0).toFixed(2)}</span>` : '';
  const stealthPill = (r.tags || []).includes('stealth') ? `<span class="pill warn" title="${esc(T('stealth_tip'))}">stealth</span>` : '';
  const test = testRes ? `<span class="pill ${testRes.ok ? 'ok' : 'bad'}" title="${esc(testRes.detail)}">${testRes.ok ? '✓' : '✗'} ${testRes.latencyMs} ms</span>` : '';
  const pinned = S.pinned === r.id ? `<span class="pill info">${esc(T('pinned'))}</span>` : '';
  const d = S.busy ? 'disabled' : '';
  const effVal = r.defaultEffort || 'auto';
  const effSel = `<label class="ctl">${esc(T('reasoning'))}<select data-ctl="effort" data-id="${esc(r.id)}" ${d}>${EFFORT_OPTS.map(([v, l]) => `<option value="${v}" ${effVal === v ? 'selected' : ''}>${esc(T(l))}</option>`).join('')}</select></label>`;
  const isRoost = r.engine === 'perch' && (r.model === 'standard' || r.model === 'pro');
  const ctxVal = r.defaultContextWindow || 'auto';
  const ctxSel = isRoost
    ? `<label class="ctl">${esc(T('context'))}<select data-ctl="context" data-id="${esc(r.id)}" ${d}>${CTX_OPTS.map(([v, l]) => `<option value="${v}" ${ctxVal === v ? 'selected' : ''}>${esc(T(l))}</option>`).join('')}</select></label>`
    : '';
  const pinBtn = S.caps.context
    ? (S.pinned === r.id
      ? `<button data-act="unpin" ${d}>${esc(T('unpin'))}</button>`
      : `<button data-act="pin" data-id="${esc(r.id)}" ${d} title="${esc(T('pin_tip'))}">📌 ${esc(T('pin'))}</button>`)
    : '';
  const moveActs = tierName
    ? `<button data-act="tier_primary" data-tier="${esc(tierName)}" data-id="${esc(r.id)}" ${rank === 1 ? 'disabled' : d}>★ #1</button>
       <button data-act="tier_up" data-tier="${esc(tierName)}" data-id="${esc(r.id)}" ${rank === 1 ? 'disabled' : d}>↑</button>
       <button data-act="tier_down" data-tier="${esc(tierName)}" data-id="${esc(r.id)}" ${rank === total ? 'disabled' : d}>↓</button>
       <button class="danger" data-act="tier_remove" data-tier="${esc(tierName)}" data-id="${esc(r.id)}" ${d}>${esc(T('tier_remove'))}</button>`
    : `<button data-act="primary" data-id="${esc(r.id)}" ${rank === 1 ? 'disabled' : d} title="${esc(T('set_primary'))}">★ #1</button>
       <button data-act="up" data-id="${esc(r.id)}" ${rank === 1 ? 'disabled' : d}>↑</button>
       <button data-act="down" data-id="${esc(r.id)}" ${rank === total ? 'disabled' : d}>↓</button>`;
  const del = !tierName
    ? (S.confirm === r.id
      ? `<button class="danger" data-act="delok" data-id="${esc(r.id)}" ${d}>${esc(T('confirm_delete'))}</button><button data-act="delno">${esc(T('cancel'))}</button>`
      : `<button class="danger" data-act="del" data-id="${esc(r.id)}" ${d}>🗑 ${esc(T('delete'))}</button>`)
    : '';
  return `<div class="card ${rank === 1 ? 'first' : ''} ${r.enabled ? '' : 'off'}">
    <div class="row">
      <button class="sw ${r.enabled ? 'on' : ''}" role="switch" aria-checked="${r.enabled}" data-act="toggle" data-id="${esc(r.id)}" data-en="${r.enabled ? '0' : '1'}" ${d} title="${esc(T('toggle'))}"></button>
      <span class="rank">#${rank}</span>
      <span class="title">${esc(r.label)}</span>
      ${rank === 1 ? `<span class="pill info">${esc(T('default_badge'))}</span>` : ''}${key}${local}${cdPill}${cbPill}${ewmaPill}${stealthPill}${test}${pinned}
    </div>
    <div class="model">${esc(r.id)} · ${esc(r.model)}${r.tags.length ? ' · ' + esc(r.tags.join(', ')) : ''}</div>
    <div class="acts">
      ${moveActs}
      <button data-act="test" data-id="${esc(r.id)}" ${d}>⚡ ${esc(T('test_btn'))}</button>
      ${effSel}${ctxSel}${pinBtn}${del}
    </div>
  </div>`;
}

function tierView(st, tierName) {
  const tier = st.tiers?.[tierName] || { name: tierName, label: tierName, description: '', fallbackTier: null, routes: [] };
  const tierNames = getTierNames(st);
  const byId = new Map(st.routes.map((r) => [r.id, r]));
  const inTier = (tier.routes || []).map((id) => byId.get(id)).filter(Boolean);
  const available = st.routes.filter((r) => !(tier.routes || []).includes(r.id));
  const d = S.busy ? 'disabled' : '';
  const fbOpts = [['', T('none')], ...tierNames.filter((x) => x !== tierName).map((x) => [x, tierLabel(x)])];
  const fbSel = `<label class="ctl">${esc(T('tier_fallback'))}<select data-ctl="tier_fallback" data-tier="${esc(tierName)}" ${d}>${fbOpts.map(([v, l]) => `<option value="${v}" ${(tier.fallbackTier || '') === v ? 'selected' : ''}>${esc(l)}</option>`).join('')}</select></label>`;
  const tierPermVal = tier.permissionPolicy || 'inherit';
  const tierPermSel = `<label class="ctl" title="${esc(T('perm_tooltip'))}">${esc(T('tier_permissions'))}<select data-ctl="tier_permission_policy" data-tier="${esc(tierName)}" ${d}>${TIER_PERMISSION_POLICY_OPTS.map(([v, l]) => `<option value="${v}" ${tierPermVal === v ? 'selected' : ''}>${esc(T(l))}</option>`).join('')}</select></label>`;
  const addSel = available.length
    ? `<label class="ctl">${esc(T('add_to_tier'))}<select data-ctl="tier_pick" ${d}><option value="">${esc(T('pick_route'))}</option>${available.map((r) => `<option value="${esc(r.id)}" ${S.assignRouteId === r.id ? 'selected' : ''}>${esc(r.label)} (${esc(r.id)})</option>`).join('')}</select></label><button data-act="tier_assign" data-tier="${esc(tierName)}" ${d || !S.assignRouteId ? 'disabled' : ''}>${esc(T('add_btn'))}</button>`
    : '';
  return `
    <div class="tier-bar">
      <div><strong>${esc(tier.label)}</strong><div class="model">${esc(tier.description)}</div></div>
      <span class="sp"></span>
      ${fbSel}${tierPermSel}${addSel}
    </div>
    ${inTier.map((r, i) => card(r, i, inTier.length, tierName)).join('') || `<p>${esc(T('tier_empty'))}</p>`}`;
}

function usageView() {
  const d = S.busy ? 'disabled' : '';
  const rep = S.usageReport;
  const bal = S.externalBalances;
  const periods = [['today', 'usage_today'], ['7d', 'usage_7d'], ['30d', 'usage_30d'], ['all', 'usage_all']];
  const bar = `<div class="tier-bar">
    <strong>${esc(T('usage_period'))}</strong>
    ${periods.map(([p, l]) => `<button class="${S.usagePeriod === p ? 'primary' : ''}" data-act="usage_period" data-id="${p}" ${d}>${esc(T(l))}</button>`).join('')}
    <span class="sp"></span>
    <button data-act="usage_refresh_bal" ${d}>${esc(T('refresh_balances'))}</button>
  </div>`;
  if (!rep) return bar + `<p>${esc(T('loading_stats'))}</p>`;
  const totals = rep.totals;
  const okPct = totals.calls ? Math.round((totals.ok / totals.calls) * 100) + '%' : '—';
  const kpis = `<div class="kpis">
    <div class="kpi"><div class="k-lbl">${esc(T('kpi_calls'))}</div><div class="k-val">${totals.calls} (${okPct} ${esc(T('ok_word'))})</div></div>
    <div class="kpi"><div class="k-lbl">${esc(T('kpi_tokens'))}</div><div class="k-val">${totals.inputTokens.toLocaleString()} / ${totals.outputTokens.toLocaleString()}</div></div>
    <div class="kpi"><div class="k-lbl">${esc(T('kpi_limits'))}</div><div class="k-val">${totals.rateLimits} / ${totals.quotas} / ${totals.authExpired} / ${totals.modelUnavailable || 0}</div></div>
    <div class="kpi"><div class="k-lbl">${esc(T('kpi_saved'))}</div><div class="k-val">${totals.savedAgyTurns}</div></div>
  </div>`;
  const rows = rep.byRoute.length
    ? `<table class="utbl"><thead><tr><th>${esc(T('th_route'))}</th><th>${esc(T('th_engine'))}</th><th>${esc(T('th_calls'))}</th><th>${esc(T('th_ok'))}</th><th>${esc(T('th_limits'))}</th><th>${esc(T('th_avg'))}</th><th>${esc(T('th_status'))}</th></tr></thead><tbody>
      ${rep.byRoute.map((r) => {
        const p = r.calls ? Math.round((r.ok / r.calls) * 100) + '%' : '—';
        const lim = [r.rateLimits && `429:${r.rateLimits}`, r.quotas && `Q:${r.quotas}`, r.authExpired && `Auth:${r.authExpired}`, r.modelUnavailable && `404:${r.modelUnavailable}`].filter(Boolean).join(' ') || '—';
        const st = r.cooldown ? `<span class="pill warn">${esc(r.cooldown.kind)}</span>` : `<span class="pill ok">${esc(T('ok_word'))}</span>`;
        return `<tr><td>${esc(r.routeId)}</td><td>${esc(r.engine)}</td><td>${r.calls}</td><td>${p}</td><td>${esc(lim)}</td><td>${(r.avgDurationMs / 1000).toFixed(1)}s</td><td>${st}</td></tr>`;
      }).join('')}</tbody></table>`
    : `<p>${esc(T('usage_empty'))}</p>`;
  let balHtml = '';
  if (bal?.providers) {
    const items = Object.entries(bal.providers).map(([k, v]) => {
      if (!v.ok) return `<div class="recent-item"><strong>${esc(k)}</strong><span class="pill bad">${esc(v.error)}</span></div>`;
      if (k === 'openrouter') {
        const usageStr = v.usage != null ? '$' + esc(v.usage) : '—';
        const remStr = v.remainingCredits != null ? '$' + esc(v.remainingCredits.toFixed ? v.remainingCredits.toFixed(4) : v.remainingCredits) : (v.limitRemaining != null ? '$' + esc(v.limitRemaining) : esc(T('no_limit')));
        return `<div class="recent-item"><strong>OpenRouter</strong><span class="pill info">${esc(T('or_usage', { v: usageStr }))}</span><span class="pill ok">${esc(T('or_remaining', { v: remStr }))}</span></div>`;
      }
      if (k === 'deepseek') return `<div class="recent-item"><strong>DeepSeek</strong><span class="pill ok">${esc((v.balances || []).map((b) => `${b.total} ${b.currency}`).join(', ') || T('ok_word'))}</span></div>`;
      if (k === 'siliconflow') return `<div class="recent-item"><strong>SiliconFlow</strong><span class="pill ok">balance: ${esc(v.totalBalance ?? v.balance ?? '—')}</span></div>`;
      if (k === 'opencode') return `<div class="recent-item"><strong>OpenCode (30d)</strong><span class="pill info">${esc(T('sessions'))} ${esc(v.sessions)} · ${esc(T('steps'))} ${esc(v.steps)}</span><span class="pill ok">in: ${esc(v.tokens?.input ?? 0)} · out: ${esc(v.tokens?.output ?? 0)}</span></div>`;
      return '';
    }).join('');
    balHtml = `<div class="recent"><strong>${esc(T('external_balances'))}</strong>${items}</div>`;
  }
  // Gemini Tier 1 budget card + monitor-only family costs
  const budgets = S.state?.budgets || {};
  const geminiBudget = budgets.gemini;
  let geminiHtml = '';
  if (geminiBudget) {
    const { spentUsd, spentPln, limitUsd = 10.0, limitPln = 40.0, pct = 0, hasEstimatedEntries } = geminiBudget;
    const progressPct = Math.min(Math.max(pct, 0), 100);
    const badgeHtml = hasEstimatedEntries ? `<span class="pill info">${esc(T('estimated'))}</span>` : '';
    const progressBar = `<div style="width: 100%; height: 8px; background: var(--color-border-primary, #d0d0d0); border-radius: 4px; overflow: hidden;">
      <div style="width: ${progressPct.toFixed(1)}%; height: 100%; background: ${progressPct >= 100 ? '#c62828' : progressPct >= 80 ? '#b26a00' : '#1a7f37'}; transition: width .3s;"></div>
    </div>`;
    geminiHtml = `<div class="recent" style="margin-top: 8px; padding-top: 8px; border-top: 1px solid var(--color-border-primary, #d0d0d0);">
      <strong>Gemini Tier 1</strong> ${progressBar}
      <div style="margin-top: 4px; font-size: 12px;">
        $${spentUsd.toFixed(2)} / $${limitUsd.toFixed(2)} (~${spentPln.toFixed(1)} zł / ${limitPln.toFixed(0)} zł, ${progressPct.toFixed(1)}%) ${badgeHtml}
      </div>
    </div>`;
  }
  const otherBudgetLines = Object.entries(budgets)
    .filter(([fam, b]) => fam !== 'gemini' && b && b.calls > 0)
    .map(([fam, b]) => `<div style="margin-top: 4px; font-size: 12px;"><strong>${esc(fam)}</strong> $${Number(b.spentUsd || 0).toFixed(2)} (~${Number(b.spentPln || 0).toFixed(1)} zł) · ${b.calls} ${esc(T('calls_word'))}</div>`)
    .join('');
  if (otherBudgetLines) {
    geminiHtml += `<div class="recent" style="margin-top: 8px; padding-top: 8px; border-top: 1px solid var(--color-border-primary, #d0d0d0);"><strong>${esc(T('family_costs'))}</strong>${otherBudgetLines}</div>`;
  }
  const pg = S.state?.planGuardrails;
  const proMode = S.state?.proMode || 'standalone';
  let guardrailsHtml = '';
  if (pg) {
    const modeKey = proMode === 'active' ? 'pro_mode_active' : (proMode === 'partial' ? 'pro_mode_partial' : 'pro_mode_standalone');
    const modeCls = proMode === 'active' ? 'ok' : (proMode === 'partial' ? 'info' : '');
    const renderMeter = (labelKey, pctRaw, valueText, { warn = false, blocked = false, enabled = true } = {}) => {
      const pct = Math.min(Math.max(Number(pctRaw) || 0, 0), 100);
      const fillCls = (blocked || pct >= 100) ? 'blocked' : ((warn || pct >= 80) ? 'warn' : '');
      const statusText = enabled ? `${esc(valueText)} (${pct.toFixed(0)}%)` : `${esc(valueText)} · ${esc(T('guard_disabled'))}`;
      return `<div class="guardrail-row">
        <div class="guardrail-meta"><span>${esc(T(labelKey))}</span><span>${statusText}</span></div>
        <div class="guardrail-bar"><div class="guardrail-fill ${fillCls}" style="width:${pct.toFixed(1)}%"></div></div>
      </div>`;
    };
    const gc = pg.googleCredits || {};
    const cli = pg.geminiCli || {};
    const colab = pg.colabPro || {};
    const orf = pg.openrouterFree || {};
    guardrailsHtml = `<div class="guardrails-card">
      <div class="guardrails-head">
        <strong>${esc(T('guardrails_title'))}</strong>
        <span class="pill ${modeCls}">${esc(T(modeKey))}</span>
      </div>
      ${renderMeter('guard_google_credits', gc.pct, `$${Number(gc.spentUsd || 0).toFixed(2)} / $${Number(gc.limitUsd || 0).toFixed(2)}`, gc)}
      ${renderMeter('guard_gemini_cli', cli.pct, `${Number(cli.used24h || 0)} / ${Number(cli.dailyLimit || 0)}`, cli)}
      ${renderMeter('guard_colab_pro', colab.pct, `${Number(colab.usedCcu || 0).toFixed(1)} / ${Number(colab.limitCcu || 0)}`, colab)}
      ${renderMeter('guard_openrouter_free', orf.pct, `${Number(orf.used24h || 0)} / ${Number(orf.dailyLimit || 0)} · ${Number(orf.used1m || 0)} / ${Number(orf.rpmLimit || 20)} RPM`, orf)}
    </div>`;
  }
  const traces = S.state?.recentTraces || [];
  let tracesHtml = '';
  if (traces.length) {
    tracesHtml = `<div class="recent" style="margin-top:8px"><strong>${esc(T('trace_waterfall'))}</strong>${traces.slice(0, 6).map((tr) => {
      const totalMs = tr.spans.reduce((s, x) => s + (Number(x.durationMs) || 0), 0) || 1;
      const bars = tr.spans.map((sp) => {
        const pct = Math.max(4, Math.round(((Number(sp.durationMs) || 0) / totalMs) * 100));
        const cls = sp.status === 'ok' ? 'ok' : 'bad';
        return `<div class="trace-span" title="${esc(sp.routeId)} (${esc(sp.kind)} · ${sp.durationMs}ms${sp.ttftMs ? ` · TTFT ${sp.ttftMs}ms` : ''})"><span class="trace-bar ${cls}" style="width:${pct}%"></span><span class="trace-lbl">${esc(sp.routeId)} (${(Number(sp.durationMs || 0) / 1000).toFixed(1)}s)</span></div>`;
      }).join('');
      return `<div class="trace-row"><div class="model" style="font-size:10px">${esc(tr.traceId.slice(0, 12))}…</div>${bars}</div>`;
    }).join('')}</div>`;
  }
  return bar + guardrailsHtml + kpis + rows + balHtml + geminiHtml + tracesHtml;
}

function matrixView(st) {
  const strategy = st?.routingStrategy || 'adaptive';
  const d = S.busy ? 'disabled' : '';
  const stratSel = `<label class="ctl">Strategy<select data-ctl="routing_strategy" ${d}>${['bandit', 'adaptive', 'static'].map((s) => `<option value="${s}" ${strategy === s ? 'selected' : ''}>${s}</option>`).join('')}</select></label>`;
  const leases = Array.isArray(st?.engineLeases) ? st.engineLeases : [];
  const leaseHtml = leases.length
    ? leases.map((l) => `<span class="pill info">lease:${esc(l.engine)}#${esc(l.slot)}${l.taskId ? ` (${esc(String(l.taskId).slice(0, 12))})` : ''}</span>`).join(' ')
    : '';
  const pools = Object.entries(st?.circuitBreakers?.pools || {});
  const poolHtml = pools.length
    ? pools.map(([p, info]) => `<span class="pill ${info.state === 'OPEN' ? 'bad' : 'warn'}">${esc(p)}: ${esc(info.state)}</span>`).join(' ')
    : `<span class="pill ok">${esc(T('pools_healthy'))}</span>`;
  const rows = getTierNames(st).map((tn) => {
    const t = st.tiers?.[tn] || { routes: [], fallbackTier: null };
    const topRoutes = (t.routes || []).slice(0, 3).map((id) => {
      const sc = st.adaptiveScores?.[id];
      return `${esc(id)}${sc?.eligible ? ` (${Number(sc.score).toFixed(2)})` : ''}`;
    }).join(' → ');
    return `<tr><td><strong>${esc(tierLabel(tn))}</strong></td><td>${esc(t.fallbackTier || '—')}</td><td>${(t.routes || []).length}</td><td class="model">${topRoutes || '—'}</td></tr>`;
  }).join('');
  return `<div class="tier-bar"><strong>${esc(T('tab_matrix'))}</strong>${stratSel}<span class="sp"></span>${leaseHtml} ${poolHtml}</div>
    <table class="utbl"><thead><tr><th>Tier</th><th>Fallback</th><th>Routes</th><th>Top routes (EWMA)</th></tr></thead><tbody>${rows}</tbody></table>`;
}

const KEY_PROVIDERS = [
  { nameKey: 'key_p_google_ai_name', noteKey: 'key_p_google_ai_note', env: 'GEMINI_API_KEY', engine: 'dirac', url: 'https://aistudio.google.com/apikey' },
  { nameKey: 'key_p_google_dev_name', noteKey: 'key_p_google_dev_note', badgeKey: 'key_p_google_dev_badge', url: 'https://developers.google.com/program' },
  { nameKey: 'key_p_deepseek_name', noteKey: 'key_p_deepseek_note', env: 'DEEPSEEK_API_KEY', url: 'https://platform.deepseek.com/api_keys' },
  { nameKey: 'key_p_openrouter_name', noteKey: 'key_p_openrouter_note', env: 'OPENROUTER_API_KEY', url: 'https://openrouter.ai/settings/keys' },
  { nameKey: 'key_p_meta_name', noteKey: 'key_p_meta_note', env: 'META_API_KEY', url: 'https://developers.meta.com/' },
  { nameKey: 'key_p_opencode_name', noteKey: 'key_p_opencode_note', env: 'OPENCODE_API_KEY', engine: 'opencode', showBoth: true, url: 'https://opencode.ai/' },
  { nameKey: 'key_p_siliconflow_name', noteKey: 'key_p_siliconflow_note', env: 'SILICONFLOW_API_KEY', url: 'https://cloud.siliconflow.com/account/ak' },
  { nameKey: 'key_p_longcat_name', noteKey: 'key_p_longcat_note', env: 'LONGCAT_API_KEY', url: 'https://longcat.chat/platform' },
  { nameKey: 'key_p_vibe_name', noteKey: 'key_p_vibe_note', engine: 'vibe', url: 'https://console.mistral.ai/api-keys' },
  { nameKey: 'key_p_freebuff_name', noteKey: 'key_p_freebuff_note', engine: 'freebuff', url: 'https://codebuff.com/' },
  { nameKey: 'key_p_commandcode_name', noteKey: 'key_p_commandcode_note', engine: 'commandcode', url: 'https://commandcode.ai/' },
];

function keyProviderBadgesHtml(st, p, t) {
  const routes = st?.routes || [];
  const engines = st?.enginesAvailable || {};
  const pills = [];
  if (p.env) {
    const match = routes.find((r) => r.apiKeyEnv === p.env);
    if (match) {
      pills.push(`<span class="pill ${match.keySet ? 'ok' : 'bad'}">${esc(match.keySet ? t('key_set') : t('missing'))}</span>`);
    } else if (p.engine && p.engine in engines && !p.showBoth) {
      const ok = Boolean(engines[p.engine]);
      pills.push(`<span class="pill ${ok ? 'ok' : 'bad'}">${esc(p.engine)} ${esc(ok ? t('ok_word') : t('missing'))}</span>`);
    }
  }
  if (p.engine && (p.showBoth || !p.env) && p.engine in engines) {
    const ok = Boolean(engines[p.engine]);
    const label = p.showBoth ? `${p.engine} ${ok ? t('ok_word') : t('missing')}` : (ok ? t('ok_word') : t('missing'));
    pills.push(`<span class="pill ${ok ? 'ok' : 'bad'}">${esc(label)}</span>`);
  }
  return pills.join('');
}

function keysPanelHtml(st, t = T) {
  const cards = KEY_PROVIDERS.map((p) => {
    const badgeText = p.badgeKey
      ? t(p.badgeKey)
      : (p.env && p.showBoth ? `${p.env} / ${t('keys_cli_badge')}` : (p.env || t('keys_cli_badge')));
    const statusPills = keyProviderBadgesHtml(st, p, t);
    return `<div class="key-card">
      <div class="key-card-top">
        <span class="key-card-title">${esc(t(p.nameKey))}</span>
        <span class="sp"></span>
        ${statusPills}
      </div>
      <div class="key-note">${esc(t(p.noteKey))}</div>
      <div class="key-card-foot">
        <span class="env-badge">${esc(badgeText)}</span>
        <span class="sp"></span>
        <button data-act="openurl" data-url="${esc(p.url)}">${esc(t('keys_open'))}</button>
      </div>
    </div>`;
  }).join('');
  return `<div class="keys-drawer">
    <div class="keys-head">
      <strong>${esc(t('keys_title'))}</strong>
      <span class="sp"></span>
      <button data-act="togglekeys">${esc(t('keys_close'))}</button>
    </div>
    <div class="keys-sub">${esc(t('keys_subtitle'))}</div>
    <div class="keys-grid">${cards}</div>
  </div>`;
}

function formHtml() {
  const f = S.form;
  const rest = f.type === 'openai_chat';
  const inp = (k, label, ph = '', full = false) => `<label class="${full ? 'full' : ''}">${label}<input data-f="${k}" value="${esc(f[k])}" placeholder="${esc(ph)}"></label>`;
  const engSel = !rest
    ? `<label>${esc(T('form_engine'))}<select data-f="engine">${ACP_ENGINES.map((e) => `<option value="${e}" ${f.engine === e ? 'selected' : ''}>${e}</option>`).join('')}</select></label>`
    : '';
  return `<div class="form">
    <label>${esc(T('form_type'))}<select data-f="type"><option value="openai_chat" ${rest ? 'selected' : ''}>${esc(T('form_type_rest'))}</option><option value="acp" ${rest ? '' : 'selected'}>${esc(T('form_acp'))}</option></select></label>
    ${engSel}
    ${inp('id', esc(T('form_id')), T('form_id_ph'))}
    ${inp('label', esc(T('form_label')), T('form_label_ph'))}
    ${inp('model', esc(T('form_model')), T('form_model_ph'))}
    ${rest ? inp('baseUrl', esc(T('form_baseurl')), 'https://…/v1') : ''}
    ${rest ? inp('apiKeyEnv', esc(T('form_apikey_env')), T('form_apikey_ph')) : ''}
    ${inp('aliases', esc(T('form_aliases')))}
    ${inp('tags', esc(T('form_tags')))}
    ${rest ? `<label class="full" style="flex-direction:row;align-items:center;gap:6px"><input type="checkbox" data-f="localHealthCheck" ${f.localHealthCheck ? 'checked' : ''}> ${esc(T('form_health'))}</label>` : ''}
    <div class="full row"><button class="primary" data-act="submitadd" ${S.busy ? 'disabled' : ''}>${esc(T('form_add'))}</button><button data-act="toggleadd">${esc(T('form_close'))}</button></div>
  </div>`;
}

function render() {
  const st = S.state;
  const lang = currentLang();
  document.documentElement.lang = lang;
  T = createT(lang);
  if (!st) { root.innerHTML = `<p>${S.loading ? esc(T('loading')) : esc(T('no_data'))}<button data-act="refresh">${esc(T('refresh'))}</button></p>`; return; }
  const enabled = st.routes.filter((r) => r.enabled).length;
  const enginePills = Object.entries(st.enginesAvailable || {}).map(([n, ok]) => `<span class="pill ${ok ? 'ok' : 'bad'}">${esc(n)} ${ok ? 'OK' : esc(T('missing'))}</span>`).join('');
  const savedPill = st.usageToday?.savedAgyTurns ? `<span class="pill ok">${esc(T('saved_today', { n: st.usageToday.savedAgyTurns }))}</span>` : '';
  const d = S.busy ? 'disabled' : '';
  const permVal = st.acpPermissionPolicy || 'turbo';
  const permSel = `<label class="ctl" title="${esc(T('perm_tooltip'))}">${esc(T('acp_permissions'))}<select data-ctl="permission_policy" ${d}>${PERMISSION_POLICY_OPTS.map(([v, l]) => `<option value="${v}" ${permVal === v ? 'selected' : ''}>${esc(T(l))}</option>`).join('')}</select></label>`;
  const langSel = `<label class="ctl" title="${esc(T('lang_label'))}"><select data-ctl="lang" aria-label="${esc(T('lang_label'))}">${[['auto', 'lang_auto'], ['en', 'lang_en'], ['pl', 'lang_pl']].map(([v, l]) => `<option value="${v}" ${S.langPref === v ? 'selected' : ''}>${esc(T(l))}</option>`).join('')}</select></label>`;

  const tierNames = getTierNames(st);
  const authExpiredIds = Object.entries(st.cooldowns || {}).filter(([, c]) => c?.kind === 'auth_expired').map(([id]) => id);
  const modelUnavailableIds = Object.entries(st.cooldowns || {}).filter(([, c]) => c?.kind === 'model_unavailable').map(([id]) => id);
  const authBanner = authExpiredIds.length
    ? `<div class="active-banner"><span class="pill bad">auth_expired</span><strong>${esc(T('auth_banner_prefix'))}</strong> ${esc(authExpiredIds.join(', '))}${T('auth_banner_suffix')}<span class="sp"></span><button data-act="clear_auth_cooldown" ${d}>${esc(T('unblock_auth'))}</button></div>`
    : '';
  const modelBanner = modelUnavailableIds.length
    ? `<div class="active-banner"><span class="pill bad">model_unavailable</span><strong>${esc(T('model_banner_prefix'))}</strong> ${esc(modelUnavailableIds.join(', '))}<span class="sp"></span><button data-act="clear_model_cooldown" ${d}>${esc(T('unblock_model'))}</button></div>`
    : '';

  const tabsHtml = `<div class="tabs">
    <button class="${S.tab === 'all' ? 'on' : ''}" data-act="tab" data-id="all">${esc(T('tab_all', { n: st.routes.length }))}</button>
    ${tierNames.map((tn) => `<button class="${S.tab === tn ? 'on' : ''}" data-act="tab" data-id="${tn}">${esc(tierLabel(tn))} (${st.tiers?.[tn]?.routes?.length || 0})</button>`).join('')}
    <button class="${S.tab === 'matrix' ? 'on' : ''}" data-act="tab" data-id="matrix">${esc(T('tab_matrix'))}</button>
    <button class="${S.tab === 'usage' ? 'on' : ''}" data-act="tab" data-id="usage">${esc(T('tab_usage'))}</button>
  </div>`;

  let body = '';
  if (S.tab === 'usage') {
    body = usageView();
  } else if (S.tab === 'matrix') {
    body = matrixView(st);
  } else if (tierNames.includes(S.tab)) {
    body = tierView(st, S.tab);
  } else {
    const pred = (FILTERS.find((x) => x[0] === S.filter) || FILTERS[0])[2];
    const list = st.routes.filter(pred);
    body = `
      <div class="filters">${FILTERS.map((x) => `<button class="${S.filter === x[0] ? 'on' : ''}" data-act="filter" data-id="${x[0]}">${esc(T(x[1]))}</button>`).join('')}</div>
      ${list.map((r, i) => card(r, i, st.routes.length, null)).join('') || `<p>${esc(T('filter_empty'))}</p>`}`;
  }

  root.innerHTML = `
    <div class="top">
      <span class="brand">${agyroIconSvg(22)}<h1>agyro <small style="font-weight:400;opacity:.7">v${esc(st.version || '3.2.0')}</small></h1></span>
      ${enginePills}
      <span class="pill">${esc(T('enabled_count', { a: enabled, b: st.routes.length }))}</span>
      ${savedPill}
      ${st.pausedSessionsCount ? `<span class="pill info">${esc(T('paused_sessions', { n: st.pausedSessionsCount }))}</span>` : ''}
      <span class="sp"></span>
      ${permSel}${langSel}
      <button data-act="refresh" ${d}>↻ ${esc(T('refresh'))}</button>
      <button data-act="test_active" ${d}>⚡ ${esc(T('test_active'))}</button>
      <button data-act="toggleadd" ${d}>${esc(T('add'))}</button>
      <button class="${S.showKeys ? 'primary' : ''}" data-act="togglekeys" aria-expanded="${S.showKeys}">${esc(T('keys_btn'))}</button>
      <button data-act="openfile">${esc(T('open_models'))}</button>
    </div>
    ${S.showKeys ? keysPanelHtml(st, T) : ''}
    ${authBanner}${modelBanner}
    ${activeBanner(st.activeTasks)}
    ${recentSection(st.recentRuns)}
    ${S.adding ? formHtml() : ''}
    ${tabsHtml}
    ${S.notice ? `<div class="notice ${S.error ? 'err' : ''}">${esc(S.notice)}</div>` : ''}
    ${body}
    <div class="status">${esc(st.configPath)} · ${esc(T('refreshed', { time: new Date(st.updatedAt).toLocaleTimeString() }))}${S.busy ? ' · ' + esc(T('working_status')) : ''}</div>`;
  schedulePoll();
}

async function act(args, silent = false) {
  if (!silent) { S.busy = true; render(); }
  try {
    const r = await app.callServerTool({ name: 'app_router_action', arguments: args });
    const sc = r.structuredContent;
    if (sc?.routes) S.state = sc;
    if (sc?.testResult) S.tests[sc.testResult.id] = sc.testResult;
    if (sc?.testResults) Object.assign(S.tests, sc.testResults);
    if (sc?.usageReport) S.usageReport = sc.usageReport;
    if (sc?.externalBalances) S.externalBalances = sc.externalBalances;
    if (!silent) {
      S.error = Boolean(r.isError);
      S.notice = r.isError ? (sc?.error || r.content?.[0]?.text || T('error_fallback')) : (sc?.notice || '');
    }
    return !r.isError;
  } catch (e) {
    if (!silent) { S.error = true; S.notice = e?.message || String(e); }
    return false;
  } finally { S.busy = false; render(); }
}

async function openFile() {
  try {
    const res = await app.request(
      { method: 'com.google.antigravity/toggle-aux-pane', params: { tabType: 'fileView', uri: S.state.configFileUri } },
      z.object({ isError: z.boolean().optional() }).passthrough(),
    );
    if (res?.isError) { S.error = true; S.notice = T('openfile_err_view'); render(); }
  } catch {
    S.error = true; S.notice = T('openfile_err_path') + S.state.configPath; render();
  }
}

async function openExternalUrl(url) {
  if (typeof url !== 'string' || !/^https:\/\//i.test(url)) {
    S.error = true;
    S.notice = T('invalidUrl');
    render();
    return;
  }
  try {
    const res = await app.openLink({ url });
    if (res?.isError) {
      S.error = false;
      S.notice = T('openUrlFallback', url);
      render();
    }
  } catch {
    S.error = false;
    S.notice = T('openUrlFallback', url);
    render();
  }
}

async function setPin(id) {
  try {
    await app.updateModelContext({ content: id ? [{ type: 'text', text: T('pin_model_ctx', { id }) }] : [] });
    S.pinned = id; S.error = false; S.notice = id ? T('pinned_notice', { id }) : T('unpinned_notice');
  } catch (e) { S.error = true; S.notice = e?.message || String(e); }
  render();
}

root.addEventListener('input', (e) => {
  const k = e.target?.dataset?.f;
  if (!k) return;
  S.form[k] = e.target.type === 'checkbox' ? e.target.checked : e.target.value;
  if (k === 'type') render();
});

root.addEventListener('change', (e) => {
  const ctl = e.target?.dataset?.ctl;
  const id = e.target?.dataset?.id;
  if (!ctl) return;
  if (ctl === 'lang') {
    setStoredLang(e.target.value);
    S.langPref = e.target.value;
    render();
    return;
  }
  if (ctl === 'effort' && id) act({ action: 'update_route', id, defaultEffort: e.target.value });
  if (ctl === 'context' && id) act({ action: 'update_route', id, defaultContextWindow: e.target.value });
  if (ctl === 'permission_policy') act({ action: 'set_permission_policy', policy: e.target.value });
  if (ctl === 'routing_strategy') act({ action: 'set_routing_strategy', strategy: e.target.value });
  if (ctl === 'tier_permission_policy') act({ action: 'set_permission_policy', tier: e.target.dataset.tier, policy: e.target.value });
  if (ctl === 'tier_fallback') act({ action: 'tier_fallback', tier: e.target.dataset.tier, fallbackTier: e.target.value });
  if (ctl === 'tier_pick') { S.assignRouteId = e.target.value; render(); }
});

root.addEventListener('click', async (e) => {
  const b = e.target.closest('[data-act]');
  if (!b || b.disabled) return;
  const id = b.dataset.id;
  const tier = b.dataset.tier;
  switch (b.dataset.act) {
    case 'refresh': return act({ action: 'refresh' });
    case 'toggleadd': S.adding = !S.adding; return render();
    case 'togglekeys': S.showKeys = !S.showKeys; return render();
    case 'openurl': return openExternalUrl(b.dataset.url);
    case 'togglerecent': S.showRecent = !S.showRecent; return render();
    case 'openfile': return openFile();
    case 'tab':
      S.tab = id; S.assignRouteId = '';
      render();
      if (id === 'usage' && !S.usageReport) return act({ action: 'get_usage', period: S.usagePeriod, refreshBalances: false });
      return;
    case 'filter': S.filter = id; return render();
    case 'toggle': return act({ action: 'toggle', id, enabled: b.dataset.en === '1' });
    case 'primary': return act({ action: 'set_primary', id });
    case 'up': return act({ action: 'move', id, direction: 'up' });
    case 'down': return act({ action: 'move', id, direction: 'down' });
    case 'tier_primary': return act({ action: 'tier_primary', tier, id });
    case 'tier_up': return act({ action: 'tier_move', tier, id, direction: 'up' });
    case 'tier_down': return act({ action: 'tier_move', tier, id, direction: 'down' });
    case 'tier_remove': return act({ action: 'tier_remove', tier, id });
    case 'tier_assign':
      if (S.assignRouteId) {
        const picked = S.assignRouteId; S.assignRouteId = '';
        return act({ action: 'tier_assign', tier, id: picked });
      }
      return;
    case 'usage_period':
      S.usagePeriod = id;
      return act({ action: 'get_usage', period: id, refreshBalances: false });
    case 'usage_refresh_bal':
      return act({ action: 'get_usage', period: S.usagePeriod, refreshBalances: true });
    case 'clear_auth_cooldown':
      return act({ action: 'clear_cooldown', kind: 'auth_expired' });
    case 'clear_model_cooldown':
      return act({ action: 'clear_cooldown', kind: 'model_unavailable' });
    case 'test': return act({ action: 'test_route', id });
    case 'test_active': return act({ action: 'test_active' });
    case 'pin': return setPin(id);
    case 'unpin': return setPin(null);
    case 'del': S.confirm = id; return render();
    case 'delno': S.confirm = null; return render();
    case 'delok': S.confirm = null; return act({ action: 'remove_route', id });
    case 'submitadd': {
      const f = S.form;
      const list = (s) => s.split(',').map((x) => x.trim()).filter(Boolean);
      const route = { id: f.id.trim(), type: f.type, model: f.model.trim(), ...(f.type === 'acp' ? { engine: f.engine || 'commandcode' } : {}), ...(f.label.trim() ? { label: f.label.trim() } : {}), aliases: list(f.aliases), tags: list(f.tags) };
      if (f.type === 'openai_chat') Object.assign(route, { baseUrl: f.baseUrl.trim(), apiKeyEnv: f.apiKeyEnv.trim(), ...(f.localHealthCheck ? { localHealthCheck: true } : {}) });
      const ok = await act({ action: 'add_route', route });
      if (ok) { S.adding = false; Object.assign(S.form, { engine: 'commandcode', id: '', label: '', model: '', baseUrl: '', apiKeyEnv: '', aliases: '', tags: '', localHealthCheck: false }); render(); }
    }
  }
});

// Handlers MUST be registered before connect().
app.ontoolinput = () => { S.loading = true; render(); };
app.ontoolresult = (result) => {
  const sc = result?.structuredContent;
  if (sc?.routes) S.state = sc;
  if (sc?.usageReport) S.usageReport = sc.usageReport;
  if (sc?.externalBalances) S.externalBalances = sc.externalBalances;
  S.loading = false; render();
};
app.onhostcontextchanged = applyCtx;

await app.connect();
applyCtx(app.getHostContext());
S.caps.context = Boolean(app.getHostCapabilities()?.updateModelContext);
render();
setTimeout(() => { if (!S.state?.routes) act({ action: 'refresh' }); }, 300);
