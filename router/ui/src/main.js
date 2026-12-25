import { App, applyDocumentTheme, applyHostStyleVariables } from '@modelcontextprotocol/ext-apps';
import { z } from 'zod';

const app = new App({ name: 'agyro', version: '2.3.0' }, {});
const root = document.getElementById('root');

const DEFAULT_TIERS = ['neon', 'helium', 'advanced', 'reviewer', 'coder', 'routine', 'multimodal'];
const TIER_LABELS = {
  neon: 'Gemini Neon (Dirac)',
  helium: 'Gemini Helium (Dirac)',
  advanced: 'Advanced',
  reviewer: 'Reviewer (W2)',
  coder: 'Coder',
  routine: 'Routine',
  multimodal: 'Multimodal',
};
const ACP_ENGINES = ['commandcode', 'perch', 'vibe', 'opencode', 'freebuff', 'dirac'];
const getTierNames = (st) => {
  const keys = Object.keys(st?.tiers || {});
  return keys.length ? keys : DEFAULT_TIERS;
};

const S = {
  state: null,
  tab: 'all', // 'all' | tierName | 'usage'
  filter: 'all',
  pinned: null,
  adding: false,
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
  ['all', 'Wszystkie', () => true],
  ['acp', 'ACP', (r) => r.type === 'acp'],
  ['rest', 'REST', (r) => r.type === 'openai_chat'],
  ['opencode', 'OpenCode', (r) => r.engine === 'opencode'],
  ['vibe', 'Vibe', (r) => r.engine === 'vibe'],
  ['perch', 'Perch', (r) => r.engine === 'perch'],
  ['dirac', 'Dirac', (r) => r.engine === 'dirac'],
  ['freebuff', 'Freebuff', (r) => r.engine === 'freebuff'],
  ['commandcode', 'CommandCode', (r) => r.engine === 'commandcode'],
  ['free', ':free', (r) => r.tags.includes('free')],
  ['active', 'Aktywne', (r) => r.enabled],
];

const EFFORT_OPTS = [
  ['auto', 'auto (max)'], ['ultra', 'ultra'], ['max', 'max'],
  ['xhigh', 'xhigh'], ['high', 'high'], ['medium', 'medium'], ['low', 'low'], ['off', 'off'],
];
const CTX_OPTS = [['auto', 'auto (1M)'], ['1m', '1M'], ['200k', '200K']];
const PERMISSION_POLICY_OPTS = [
  ['turbo', 'Turbo (allow_always + shell)'],
  ['edits_only', 'Tylko edycje (pytaj o shell)'],
  ['ask', 'Pytaj o zapis i shell'],
];
const TIER_PERMISSION_POLICY_OPTS = [
  ['inherit', 'Dziedzicz globalne'],
  ['turbo', 'Turbo'],
  ['edits_only', 'Tylko edycje'],
  ['ask', 'Pytaj'],
];
const PERMISSION_TOOLTIP = 'Polityka uprawnień podprocesów ACP routera. Granice cwd, allow_edits=false oraz ~/.qoder są zawsze chronione.';

function applyCtx(ctx) {
  if (!ctx) return;
  if (ctx.theme) applyDocumentTheme(ctx.theme);
  if (ctx.styles?.variables) applyHostStyleVariables(ctx.styles.variables);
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
  return tasks.map((t) => {
    const sec = Math.max(0, Math.round((now - Date.parse(t.startedAt)) / 1000));
    return `<div class="active-banner"><span class="dot"></span><strong>Pracuje:</strong> ${esc(t.label)} <span class="pill info">${esc(t.engine)} · ${esc(t.model)}</span> <span class="pill">${sec} s</span>${t.note ? ` <span class="pill warn">${esc(t.note)}</span>` : ''} <span class="model">${esc(t.taskPreview)}</span></div>`;
  }).join('');
}

function recentSection(runs) {
  if (!runs?.length) return '';
  const items = S.showRecent
    ? runs.slice(0, 5).map((r) => {
      const cls = r.status === 'ok' ? 'ok' : (r.status === 'needs_decision' ? 'warn' : 'bad');
      const meta = [r.appliedEffort && `effort:${r.appliedEffort}`, r.appliedContextWindow && `ctx:${r.appliedContextWindow}`, r.limitKind && `limit:${r.limitKind}`].filter(Boolean).join(' · ');
      return `<div class="recent-item"><span class="pill ${cls}">${esc(r.status)}</span><strong>${esc(r.routeId)}</strong><span class="pill">${(r.durationMs / 1000).toFixed(1)} s</span>${meta ? `<span class="pill info">${esc(meta)}</span>` : ''}<span class="model">${esc(r.taskPreview)}</span></div>`;
    }).join('')
    : '';
  return `<div class="recent"><div class="row"><strong>Ostatnie wywołania (${runs.length})</strong><span class="sp"></span><button data-act="togglerecent">${S.showRecent ? 'Ukryj' : 'Pokaż'}</button></div>${items}</div>`;
}

function card(r, idx, total, tierName = null) {
  const rank = tierName ? idx + 1 : r.rank;
  const t = S.tests[r.id];
  const cd = S.state?.cooldowns?.[r.id];
  const key = r.type === 'openai_chat'
    ? `<span class="pill ${r.keySet ? 'ok' : 'bad'}">${esc(r.apiKeyEnv)} ${r.keySet ? '✓' : 'BRAK'}</span>`
    : `<span class="pill info">${esc(r.engine || 'commandcode')} ACP</span>`;
  const local = r.localHealthCheck ? `<span class="pill ${r.localOnline ? 'ok' : 'bad'}">lokalnie: ${r.localOnline ? 'online' : 'offline'}</span>` : '';
  const cdPill = cd ? `<span class="pill ${cd.kind === 'auth_expired' || cd.kind === 'model_unavailable' ? 'bad' : 'warn'}" title="${esc(cd.reason)}">${esc(cd.kind)}${cd.remainingSec != null ? ` ${cd.remainingSec}s` : ''}</span>` : '';
  const stealthPill = (r.tags || []).includes('stealth') ? '<span class="pill warn" title="Pomijany przy confidential_only:true">stealth</span>' : '';
  const test = t ? `<span class="pill ${t.ok ? 'ok' : 'bad'}" title="${esc(t.detail)}">${t.ok ? '✓' : '✗'} ${t.latencyMs} ms</span>` : '';
  const pinned = S.pinned === r.id ? '<span class="pill info">przypięty</span>' : '';
  const d = S.busy ? 'disabled' : '';
  const effVal = r.defaultEffort || 'auto';
  const effSel = `<label class="ctl">Reasoning<select data-ctl="effort" data-id="${esc(r.id)}" ${d}>${EFFORT_OPTS.map(([v, l]) => `<option value="${v}" ${effVal === v ? 'selected' : ''}>${l}</option>`).join('')}</select></label>`;
  const isRoost = r.engine === 'perch' && (r.model === 'standard' || r.model === 'pro');
  const ctxVal = r.defaultContextWindow || 'auto';
  const ctxSel = isRoost
    ? `<label class="ctl">Kontekst<select data-ctl="context" data-id="${esc(r.id)}" ${d}>${CTX_OPTS.map(([v, l]) => `<option value="${v}" ${ctxVal === v ? 'selected' : ''}>${l}</option>`).join('')}</select></label>`
    : '';
  const pinBtn = S.caps.context
    ? (S.pinned === r.id
      ? `<button data-act="unpin" ${d}>Odepnij</button>`
      : `<button data-act="pin" data-id="${esc(r.id)}" ${d} title="Dołącz sugestię modelu do następnej wiadomości">📌 Przypnij</button>`)
    : '';
  const moveActs = tierName
    ? `<button data-act="tier_primary" data-tier="${esc(tierName)}" data-id="${esc(r.id)}" ${rank === 1 ? 'disabled' : d}>★ #1</button>
       <button data-act="tier_up" data-tier="${esc(tierName)}" data-id="${esc(r.id)}" ${rank === 1 ? 'disabled' : d}>↑</button>
       <button data-act="tier_down" data-tier="${esc(tierName)}" data-id="${esc(r.id)}" ${rank === total ? 'disabled' : d}>↓</button>
       <button class="danger" data-act="tier_remove" data-tier="${esc(tierName)}" data-id="${esc(r.id)}" ${d}>× Z tieru</button>`
    : `<button data-act="primary" data-id="${esc(r.id)}" ${rank === 1 ? 'disabled' : d} title="Ustaw jako #1">★ #1</button>
       <button data-act="up" data-id="${esc(r.id)}" ${rank === 1 ? 'disabled' : d}>↑</button>
       <button data-act="down" data-id="${esc(r.id)}" ${rank === total ? 'disabled' : d}>↓</button>`;
  const del = !tierName
    ? (S.confirm === r.id
      ? `<button class="danger" data-act="delok" data-id="${esc(r.id)}" ${d}>Potwierdź usunięcie?</button><button data-act="delno">Anuluj</button>`
      : `<button class="danger" data-act="del" data-id="${esc(r.id)}" ${d}>🗑 Usuń</button>`)
    : '';
  return `<div class="card ${rank === 1 ? 'first' : ''} ${r.enabled ? '' : 'off'}">
    <div class="row">
      <button class="sw ${r.enabled ? 'on' : ''}" role="switch" aria-checked="${r.enabled}" data-act="toggle" data-id="${esc(r.id)}" data-en="${r.enabled ? '0' : '1'}" ${d} title="Włącz/wyłącz"></button>
      <span class="rank">#${rank}</span>
      <span class="title">${esc(r.label)}</span>
      ${rank === 1 ? '<span class="pill info">domyślna</span>' : ''}${key}${local}${cdPill}${stealthPill}${test}${pinned}
    </div>
    <div class="model">${esc(r.id)} · ${esc(r.model)}${r.tags.length ? ' · ' + esc(r.tags.join(', ')) : ''}</div>
    <div class="acts">
      ${moveActs}
      <button data-act="test" data-id="${esc(r.id)}" ${d}>⚡ Testuj</button>
      ${effSel}${ctxSel}${pinBtn}${del}
    </div>
  </div>`;
}

function tierView(st, tierName) {
  const t = st.tiers?.[tierName] || { name: tierName, label: tierName, description: '', fallbackTier: null, routes: [] };
  const tierNames = getTierNames(st);
  const byId = new Map(st.routes.map((r) => [r.id, r]));
  const inTier = (t.routes || []).map((id) => byId.get(id)).filter(Boolean);
  const available = st.routes.filter((r) => !(t.routes || []).includes(r.id));
  const d = S.busy ? 'disabled' : '';
  const fbOpts = [['', '(brak)'], ...tierNames.filter((x) => x !== tierName).map((x) => [x, TIER_LABELS[x] || x])];
  const fbSel = `<label class="ctl">Fallback tier<select data-ctl="tier_fallback" data-tier="${esc(tierName)}" ${d}>${fbOpts.map(([v, l]) => `<option value="${v}" ${(t.fallbackTier || '') === v ? 'selected' : ''}>${esc(l)}</option>`).join('')}</select></label>`;
  const tierPermVal = t.permissionPolicy || 'inherit';
  const tierPermSel = `<label class="ctl" title="${esc(PERMISSION_TOOLTIP)}">Uprawnienia tieru<select data-ctl="tier_permission_policy" data-tier="${esc(tierName)}" ${d}>${TIER_PERMISSION_POLICY_OPTS.map(([v, l]) => `<option value="${v}" ${tierPermVal === v ? 'selected' : ''}>${esc(l)}</option>`).join('')}</select></label>`;
  const addSel = available.length
    ? `<label class="ctl">Dodaj do tieru<select data-ctl="tier_pick" ${d}><option value="">— wybierz trasę —</option>${available.map((r) => `<option value="${esc(r.id)}" ${S.assignRouteId === r.id ? 'selected' : ''}>${esc(r.label)} (${esc(r.id)})</option>`).join('')}</select></label><button data-act="tier_assign" data-tier="${esc(tierName)}" ${d || !S.assignRouteId ? 'disabled' : ''}>+ Dodaj</button>`
    : '';
  return `
    <div class="tier-bar">
      <div><strong>${esc(t.label)}</strong><div class="model">${esc(t.description)}</div></div>
      <span class="sp"></span>
      ${fbSel}${tierPermSel}${addSel}
    </div>
    ${inTier.map((r, i) => card(r, i, inTier.length, tierName)).join('') || '<p>Brak tras przypisanych do tego tieru.</p>'}`;
}

function usageView() {
  const d = S.busy ? 'disabled' : '';
  const rep = S.usageReport;
  const bal = S.externalBalances;
  const periods = [['today', 'Dziś'], ['7d', '7 dni'], ['30d', '30 dni'], ['all', 'Wszystko']];
  const bar = `<div class="tier-bar">
    <strong>Okres:</strong>
    ${periods.map(([p, l]) => `<button class="${S.usagePeriod === p ? 'primary' : ''}" data-act="usage_period" data-id="${p}" ${d}>${l}</button>`).join('')}
    <span class="sp"></span>
    <button data-act="usage_refresh_bal" ${d}>↻ Odśwież salda zewnętrzne</button>
  </div>`;
  if (!rep) return bar + '<p>Ładowanie statystyk…</p>';
  const t = rep.totals;
  const okPct = t.calls ? Math.round((t.ok / t.calls) * 100) + '%' : '—';
  const kpis = `<div class="kpis">
    <div class="kpi"><div class="k-lbl">Wywołania</div><div class="k-val">${t.calls} (${okPct} OK)</div></div>
    <div class="kpi"><div class="k-lbl">Tokeny IN / OUT</div><div class="k-val">${t.inputTokens.toLocaleString()} / ${t.outputTokens.toLocaleString()}</div></div>
    <div class="kpi"><div class="k-lbl">Limity (429 / Quota / Auth)</div><div class="k-val">${t.rateLimits} / ${t.quotas} / ${t.authExpired}</div></div>
    <div class="kpi"><div class="k-lbl">Zaoszczędzone tury AGY</div><div class="k-val">${t.savedAgyTurns}</div></div>
  </div>`;
  const rows = rep.byRoute.length
    ? `<table class="utbl"><thead><tr><th>Trasa</th><th>Silnik</th><th>Wywołania</th><th>OK%</th><th>Limity</th><th>Śr. czas</th><th>Status</th></tr></thead><tbody>
      ${rep.byRoute.map((r) => {
        const p = r.calls ? Math.round((r.ok / r.calls) * 100) + '%' : '—';
        const lim = [r.rateLimits && `429:${r.rateLimits}`, r.quotas && `Q:${r.quotas}`, r.authExpired && `Auth:${r.authExpired}`].filter(Boolean).join(' ') || '—';
        const st = r.cooldown ? `<span class="pill warn">${esc(r.cooldown.kind)}</span>` : '<span class="pill ok">OK</span>';
        return `<tr><td>${esc(r.routeId)}</td><td>${esc(r.engine)}</td><td>${r.calls}</td><td>${p}</td><td>${esc(lim)}</td><td>${(r.avgDurationMs / 1000).toFixed(1)}s</td><td>${st}</td></tr>`;
      }).join('')}</tbody></table>`
    : '<p>Brak zapisanych wywołań w wybranym okresie.</p>';
  let balHtml = '';
  if (bal?.providers) {
    const items = Object.entries(bal.providers).map(([k, v]) => {
      if (!v.ok) return `<div class="recent-item"><strong>${esc(k)}</strong><span class="pill bad">${esc(v.error)}</span></div>`;
      if (k === 'openrouter') {
        const usageStr = v.usage != null ? '$' + esc(v.usage) : '—';
        const remStr = v.remainingCredits != null ? '$' + esc(v.remainingCredits.toFixed ? v.remainingCredits.toFixed(4) : v.remainingCredits) : (v.limitRemaining != null ? '$' + esc(v.limitRemaining) : 'brak limitu');
        return `<div class="recent-item"><strong>OpenRouter</strong><span class="pill info">usage: ${usageStr}</span><span class="pill ok">remaining: ${remStr}</span></div>`;
      }
      if (k === 'deepseek') return `<div class="recent-item"><strong>DeepSeek</strong><span class="pill ok">${esc((v.balances || []).map((b) => `${b.total} ${b.currency}`).join(', ') || 'OK')}</span></div>`;
      if (k === 'siliconflow') return `<div class="recent-item"><strong>SiliconFlow</strong><span class="pill ok">balance: ${esc(v.totalBalance ?? v.balance ?? '—')}</span></div>`;
      if (k === 'opencode') return `<div class="recent-item"><strong>OpenCode (30d)</strong><span class="pill info">sesje: ${esc(v.sessions)} · kroki: ${esc(v.steps)}</span><span class="pill ok">in: ${esc(v.tokens?.input ?? 0)} · out: ${esc(v.tokens?.output ?? 0)}</span></div>`;
      return '';
    }).join('');
    balHtml = `<div class="recent"><strong>Oficjalne salda i statystyki zewnętrzne</strong>${items}</div>`;
  }
  // Gemini Tier 1 budget card + monitor-only family costs
  const budgets = S.state?.budgets || {};
  const geminiBudget = budgets.gemini;
  let geminiHtml = '';
  if (geminiBudget) {
    const { spentUsd, spentPln, limitUsd = 10.0, limitPln = 40.0, pct = 0, hasEstimatedEntries } = geminiBudget;
    const progressPct = Math.min(Math.max(pct, 0), 100);
    const badgeHtml = hasEstimatedEntries ? '<span class="pill info">szacunek</span>' : '';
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
    .map(([fam, b]) => `<div style="margin-top: 4px; font-size: 12px;"><strong>${esc(fam)}</strong> $${Number(b.spentUsd || 0).toFixed(2)} (~${Number(b.spentPln || 0).toFixed(1)} zł) · ${b.calls} wywołań</div>`)
    .join('');
  if (otherBudgetLines) {
    geminiHtml += `<div class="recent" style="margin-top: 8px; padding-top: 8px; border-top: 1px solid var(--color-border-primary, #d0d0d0);"><strong>Koszty rodzin modeli</strong>${otherBudgetLines}</div>`;
  }
  return bar + kpis + rows + balHtml + geminiHtml;
}

function formHtml() {
  const f = S.form;
  const rest = f.type === 'openai_chat';
  const inp = (k, label, ph = '', full = false) => `<label class="${full ? 'full' : ''}">${label}<input data-f="${k}" value="${esc(f[k])}" placeholder="${esc(ph)}"></label>`;
  const engSel = !rest
    ? `<label>Silnik ACP<select data-f="engine">${ACP_ENGINES.map((e) => `<option value="${e}" ${f.engine === e ? 'selected' : ''}>${e}</option>`).join('')}</select></label>`
    : '';
  return `<div class="form">
    <label>Typ<select data-f="type"><option value="openai_chat" ${rest ? 'selected' : ''}>REST (openai_chat)</option><option value="acp" ${rest ? '' : 'selected'}>ACP</option></select></label>
    ${engSel}
    ${inp('id', 'ID', 'np. rest-moj-model')}
    ${inp('label', 'Etykieta', 'opcjonalnie')}
    ${inp('model', 'Model ID', 'np. vendor/model')}
    ${rest ? inp('baseUrl', 'Base URL', 'https://…/v1') : ''}
    ${rest ? inp('apiKeyEnv', 'Nazwa zmiennej z kluczem (tylko nazwa env!)', 'np. MY_API_KEY') : ''}
    ${inp('aliases', 'Aliasy (po przecinku)')}
    ${inp('tags', 'Tagi (po przecinku)')}
    ${rest ? `<label class="full" style="flex-direction:row;align-items:center;gap:6px"><input type="checkbox" data-f="localHealthCheck" ${f.localHealthCheck ? 'checked' : ''}> Lokalny health-check (TCP)</label>` : ''}
    <div class="full row"><button class="primary" data-act="submitadd" ${S.busy ? 'disabled' : ''}>Dodaj trasę</button><button data-act="toggleadd">Zamknij</button></div>
  </div>`;
}

function render() {
  const st = S.state;
  if (!st) { root.innerHTML = `<p>${S.loading ? 'Ładowanie…' : 'Brak danych. '}<button data-act="refresh">Odśwież</button></p>`; return; }
  const enabled = st.routes.filter((r) => r.enabled).length;
  const enginePills = Object.entries(st.enginesAvailable || {}).map(([n, ok]) => `<span class="pill ${ok ? 'ok' : 'bad'}">${esc(n)} ${ok ? 'OK' : 'BRAK'}</span>`).join('');
  const savedPill = st.usageToday?.savedAgyTurns ? `<span class="pill ok">dziś zaoszczędzone tury AGY: ${st.usageToday.savedAgyTurns}</span>` : '';
  const d = S.busy ? 'disabled' : '';
  const permVal = st.acpPermissionPolicy || 'turbo';
  const permSel = `<label class="ctl" title="${esc(PERMISSION_TOOLTIP)}">Uprawnienia ACP<select data-ctl="permission_policy" ${d}>${PERMISSION_POLICY_OPTS.map(([v, l]) => `<option value="${v}" ${permVal === v ? 'selected' : ''}>${esc(l)}</option>`).join('')}</select></label>`;

  const tierNames = getTierNames(st);
  const authExpiredIds = Object.entries(st.cooldowns || {}).filter(([, c]) => c?.kind === 'auth_expired').map(([id]) => id);
  const modelUnavailableIds = Object.entries(st.cooldowns || {}).filter(([, c]) => c?.kind === 'model_unavailable').map(([id]) => id);
  const authBanner = authExpiredIds.length
    ? `<div class="active-banner"><span class="pill bad">auth_expired</span><strong>Wygasła sesja auth dla:</strong> ${esc(authExpiredIds.join(', '))} — uruchom raz CLI (np. <code>perch</code> lub <code>perch login</code>).<span class="sp"></span><button data-act="clear_auth_cooldown" ${d}>↻ Odblokuj po zalogowaniu</button></div>`
    : '';
  const modelBanner = modelUnavailableIds.length
    ? `<div class="active-banner"><span class="pill bad">model_unavailable</span><strong>Model niedostępny/wycofany dla:</strong> ${esc(modelUnavailableIds.join(', '))}<span class="sp"></span><button data-act="clear_model_cooldown" ${d}>↻ Odblokuj model_unavailable</button></div>`
    : '';

  const tabsHtml = `<div class="tabs">
    <button class="${S.tab === 'all' ? 'on' : ''}" data-act="tab" data-id="all">Wszystkie (${st.routes.length})</button>
    ${tierNames.map((t) => `<button class="${S.tab === t ? 'on' : ''}" data-act="tab" data-id="${t}">${esc(TIER_LABELS[t] || t)} (${st.tiers?.[t]?.routes?.length || 0})</button>`).join('')}
    <button class="${S.tab === 'usage' ? 'on' : ''}" data-act="tab" data-id="usage">📊 Zużycie & Limity</button>
  </div>`;

  let body = '';
  if (S.tab === 'usage') {
    body = usageView();
  } else if (tierNames.includes(S.tab)) {
    body = tierView(st, S.tab);
  } else {
    const pred = (FILTERS.find((x) => x[0] === S.filter) || FILTERS[0])[2];
    const list = st.routes.filter(pred);
    body = `
      <div class="filters">${FILTERS.map((x) => `<button class="${S.filter === x[0] ? 'on' : ''}" data-act="filter" data-id="${x[0]}">${x[1]}</button>`).join('')}</div>
      ${list.map((r, i) => card(r, i, st.routes.length, null)).join('') || '<p>Brak tras w tym filtrze.</p>'}`;
  }

  root.innerHTML = `
    <div class="top">
      <h1>agyro</h1>
      ${enginePills}
      <span class="pill">Włączone ${enabled}/${st.routes.length}</span>
      ${savedPill}
      ${st.pausedSessionsCount ? `<span class="pill info">wstrzymane sesje: ${st.pausedSessionsCount}</span>` : ''}
      <span class="sp"></span>
      ${permSel}
      <button data-act="refresh" ${d}>↻ Odśwież</button>
      <button data-act="test_active" ${d}>⚡ Testuj aktywne</button>
      <button data-act="toggleadd" ${d}>+ Dodaj</button>
      <button data-act="openfile">Otwórz models.json</button>
    </div>
    ${authBanner}${modelBanner}
    ${activeBanner(st.activeTasks)}
    ${recentSection(st.recentRuns)}
    ${S.adding ? formHtml() : ''}
    ${tabsHtml}
    ${S.notice ? `<div class="notice ${S.error ? 'err' : ''}">${esc(S.notice)}</div>` : ''}
    ${body}
    <div class="status">${esc(st.configPath)} · odświeżono ${esc(new Date(st.updatedAt).toLocaleTimeString())}${S.busy ? ' · pracuję…' : ''}</div>`;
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
      S.notice = r.isError ? (sc?.error || r.content?.[0]?.text || 'Błąd') : (sc?.notice || '');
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
    if (res?.isError) { S.error = true; S.notice = 'Nie można otworzyć pliku w tym widoku (brak panelu bocznego).'; render(); }
  } catch {
    S.error = true; S.notice = 'Ten widok nie obsługuje otwierania plików. Ścieżka: ' + S.state.configPath; render();
  }
}

async function setPin(id) {
  try {
    await app.updateModelContext({ content: id ? [{ type: 'text', text: `Przy następnym delegowaniu przez delegate_smart_task użyj preferred_model: "${id}"` }] : [] });
    S.pinned = id; S.error = false; S.notice = id ? `Przypięto ${id} do następnej wiadomości.` : 'Odpięto.';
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
  if (ctl === 'effort' && id) act({ action: 'update_route', id, defaultEffort: e.target.value });
  if (ctl === 'context' && id) act({ action: 'update_route', id, defaultContextWindow: e.target.value });
  if (ctl === 'permission_policy') act({ action: 'set_permission_policy', policy: e.target.value });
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
setTimeout(() => { if (!S.state) act({ action: 'refresh' }); }, 300);
