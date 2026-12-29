// Capabilities report for agyro v2.4 — pure Node ESM, zero external deps.
// Builds a token-efficient snapshot of plan guardrails, tier/routing matrix,
// and Pro capabilities. Standalone-first: every Pro service is optional.
import { selectRoutes, routeFamily } from './config-loader.mjs';
import { computePlanGuardrailsStatus, detectOptionalServices, getPlanLimits } from './plan-guardrails.mjs';
import { computeExhaustedProviders } from './usage-tracker.mjs';

const JULES_NOTE = 'Google Jules shuts down December 31, 2026 (unified into Antigravity).';
const JULES_SUNSET_MS = Date.parse('2026-12-31T23:59:59Z');
const COLAB_GUIDANCE = 'Use official colab-mcp open_colab_browser_connection for interactive GPU notebooks.';

function num(v, fallback = 0) {
  const n = Number(v);
  return Number.isFinite(n) ? n : fallback;
}

function proModeFor(services) {
  const s = services || {};
  if (s.geminiApiKey && s.geminiCli) return 'active';
  if (s.geminiApiKey || s.geminiCli || s.colabMcp || s.gcloud || s.firebase) return 'partial';
  return 'standalone';
}

export function buildCapabilitiesReport(cfg, {
  ledgerPath,
  enginesAvailable = {},
  cooldowns = {},
  healthStats = {},
  optionalServices = null,
  externalBalances = null,
  circuitBreakerSnapshot = null,
  adaptiveScores = null,
  activeLocks = null,
  routingStrategy = null,
  now = Date.now(),
} = {}) {
  const services = optionalServices && typeof optionalServices === 'object'
    ? { ...optionalServices }
    : detectOptionalServices(cfg);
  const planGuardrails = computePlanGuardrailsStatus(cfg, { ledgerPath, now, externalBalances });
  const exhaustedProviders = computeExhaustedProviders(externalBalances, planGuardrails);
  const limits = getPlanLimits(cfg);
  const proMode = proModeFor(services);

  const gc = planGuardrails.googleCredits;
  const cli = planGuardrails.geminiCli;
  const colab = planGuardrails.colabPro;
  const orf = planGuardrails.openrouterFree || {};
  const geminiApiUsable = Boolean(services.geminiApiKey) && !gc.blocked;
  const geminiUsable = geminiApiUsable;

  // ---- pro capabilities ---------------------------------------------------
  function statusFor({ enabled, available, blocked, warn }) {
    if (enabled === false) return 'disabled';
    if (blocked) return 'blocked';
    if (!available) return 'unavailable';
    if (warn) return 'warn';
    return 'available';
  }

  const batchEnabled = limits.geminiBatch?.enabled !== false;
  const batchAvailable = Boolean(services.geminiApiKey) && batchEnabled && !gc.blocked;
  const cacheEnabled = limits.geminiCache?.enabled !== false;
  const cacheAvailable = Boolean(services.geminiApiKey) && cacheEnabled && !gc.blocked;
  const cliEnabled = limits.geminiCli?.enabled !== false && cli.enabled !== false;
  const cliAvailable = Boolean(services.geminiCli) && cliEnabled && !cli.blocked;
  const colabEnabled = limits.colabPro?.enabled !== false && colab.enabled !== false;
  const colabAvailable = Boolean(services.colabMcp) && colabEnabled && !colab.blocked;
  const cloudAvailable = Boolean(services.gcloud || services.firebase);

  const proCapabilities = {
    gemini_batch: {
      available: batchAvailable,
      enabled: batchEnabled,
      status: statusFor({ enabled: batchEnabled, available: Boolean(services.geminiApiKey), blocked: gc.blocked, warn: gc.warn }),
      discountFactor: num(limits.geminiBatch?.discountFactor, 0.5),
      tool: 'submitGeminiBatch / getGeminiBatchStatus',
      detail: `Official batchGenerateContent API at ${Math.round(num(limits.geminiBatch?.discountFactor, 0.5) * 100)}% cost (Google credits ${gc.spentUsd.toFixed(2)}/${gc.limitUsd.toFixed(2)} USD).`,
    },
    gemini_cache: {
      available: cacheAvailable,
      enabled: cacheEnabled,
      status: statusFor({ enabled: cacheEnabled, available: Boolean(services.geminiApiKey), blocked: gc.blocked, warn: gc.warn }),
      defaultTtlSeconds: num(limits.geminiCache?.defaultTtlSeconds, 1800),
      maxTtlSeconds: num(limits.geminiCache?.maxTtlSeconds, 7200),
      tool: 'createGeminiCache / generateWithGeminiCache / deleteGeminiCache',
      detail: `Official cachedContents API; TTL bounded to [60, ${num(limits.geminiCache?.maxTtlSeconds, 7200)}]s.`,
    },
    gemini_cli: {
      available: cliAvailable,
      enabled: cliEnabled,
      status: statusFor({ enabled: cliEnabled, available: Boolean(services.geminiCli), blocked: cli.blocked, warn: cli.warn }),
      used24h: cli.used24h,
      dailyLimit: cli.dailyLimit,
      remaining24h: cli.remaining24h,
      tool: 'runGeminiCliReadonly',
      detail: `Official unmodified gemini CLI in read-only mode (${cli.used24h}/${cli.dailyLimit} rolling 24h, sanitized env).`,
    },
    colab_pro: {
      available: colabAvailable,
      enabled: colabEnabled,
      status: statusFor({ enabled: colabEnabled, available: Boolean(services.colabMcp), blocked: colab.blocked, warn: colab.warn }),
      usedCcu: colab.usedCcu,
      limitCcu: colab.limitCcu,
      remainingCcu: colab.remainingCcu,
      tool: 'recordColabCcuUsage',
      guidance: COLAB_GUIDANCE,
      detail: `CCU accounting only (${colab.usedCcu.toFixed(2)}/${colab.limitCcu} CCU this month); never launches or scrapes Colab.`,
    },
    cloud_deploy: {
      available: cloudAvailable,
      enabled: true,
      status: cloudAvailable ? 'available' : 'unavailable',
      tool: 'official gcloud / firebase CLI',
      detail: cloudAvailable
        ? `Detected official CLIs on PATH (gcloud=${Boolean(services.gcloud)}, firebase=${Boolean(services.firebase)}).`
        : 'Install official gcloud and/or firebase CLI to enable cloud deploys.',
    },
    jules: {
      status: num(now, Date.now()) > JULES_SUNSET_MS ? 'removed' : 'deprecated',
      available: false,
      note: JULES_NOTE,
    },
  };

  // ---- tiers --------------------------------------------------------------
  const tiers = {};
  for (const [tierName, tierCfg] of Object.entries(cfg?.tiers || {})) {
    if (!tierCfg || typeof tierCfg !== 'object') continue;
    const routeIds = Array.isArray(tierCfg.routes) ? tierCfg.routes.filter((id) => typeof id === 'string') : [];
    tiers[tierName] = {
      label: tierCfg.label || tierName,
      fallbackTier: tierCfg.fallbackTier || null,
      routes: routeIds,
      routeCount: routeIds.length,
    };
  }

  // ---- routing matrix -----------------------------------------------------
  const healthObj = healthStats && typeof healthStats === 'object' && Object.keys(healthStats).length ? healthStats : null;
  const cooldownObj = cooldowns && typeof cooldowns === 'object' && Object.keys(cooldowns).length ? cooldowns : null;
  const enginesObj = enginesAvailable && typeof enginesAvailable === 'object' && Object.keys(enginesAvailable).length ? enginesAvailable : null;
  const exhaustedObj = exhaustedProviders && Object.keys(exhaustedProviders).length ? exhaustedProviders : null;

  function safeSelect(tier) {
    try {
      return selectRoutes(cfg, {
        tier,
        healthStats: healthObj,
        cooldowns: cooldownObj,
        enginesAvailable: enginesObj,
        exhaustedProviders: exhaustedObj,
        checkKeys: true,
        allowEdits: tier !== 'reviewer',
        circuitBreakerSnapshot,
        adaptiveScores,
        activeLocks,
        routingStrategy: routingStrategy || cfg?.routing?.strategy || 'adaptive',
      }) || [];
    } catch {
      return [];
    }
  }

  function describeTier(tier, skipIds = []) {
    const raw = safeSelect(tier);
    const skip = new Set(skipIds);
    let list = raw.filter((r) => !(routeFamily(r) === 'gemini' && !geminiUsable) && !skip.has(r.id));
    if (!list.length) list = raw.filter((r) => !skip.has(r.id));
    const r = list[0] || null;
    if (!r) return { label: `delegate_smart_task tier=${tier}`, routeId: null };
    return { label: `delegate_smart_task tier=${tier} -> ${r.id}`, routeId: r.id };
  }

  function describeOr(skipIds, tier) {
    const d = describeTier(tier, skipIds);
    return d.routeId ? d.label : `delegate_smart_task tier=${tier}`;
  }

  const coder1 = describeTier('coder');
  const coder2 = describeOr(coder1.routeId ? [coder1.routeId] : [], 'coder');
  const routine1 = describeTier('routine');
  const routine2 = describeOr(routine1.routeId ? [routine1.routeId] : [], 'routine');
  const advanced1 = describeTier('advanced');
  const advanced2 = describeOr(advanced1.routeId ? [advanced1.routeId] : [], 'advanced');
  const reviewer1 = describeTier('reviewer');
  const reviewer2 = describeOr(reviewer1.routeId ? [reviewer1.routeId] : [], 'reviewer');
  const mm1 = describeTier('multimodal');
  const mm2 = describeOr(mm1.routeId ? [mm1.routeId] : [], 'multimodal');
  const heliumTierExists = Boolean(cfg?.tiers?.helium);
  const helium1 = heliumTierExists ? describeTier('helium') : null;

  const proBatch = proCapabilities.gemini_batch.available;
  const proCache = proCapabilities.gemini_cache.available;
  const proCli = proCapabilities.gemini_cli.available;
  const proColab = proCapabilities.colab_pro.available;

  const multiFilePrimary = helium1 && helium1.routeId && geminiApiUsable ? helium1.label : coder1.label;
  const multiFileFallback = multiFilePrimary === coder1.label ? coder2 : coder1.label;

  const routingMatrix = {
    quick_edit: {
      primary: routine1.label,
      fallback: coder1.label,
    },
    multi_file_code: {
      primary: multiFilePrimary,
      fallback: multiFileFallback,
    },
    deep_architecture: {
      primary: advanced1.label,
      fallback: advanced2,
    },
    bulk_batch_audit: proBatch
      ? {
        primary: 'gemini_batch (submitGeminiBatch, 50% discount)',
        fallback: proCli ? 'gemini_cli (runGeminiCliReadonly)' : routine1.label,
      }
      : {
        primary: routine1.label,
        fallback: proCli ? 'gemini_cli (runGeminiCliReadonly)' : routine2,
      },
    large_context_cached_qa: proCache
      ? {
        primary: 'gemini_cache (createGeminiCache + generateWithGeminiCache)',
        fallback: advanced1.label,
      }
      : {
        primary: advanced1.label,
        fallback: proCli ? 'gemini_cli (runGeminiCliReadonly)' : advanced2,
      },
    readonly_code_qa: proCli
      ? {
        primary: 'gemini_cli (runGeminiCliReadonly)',
        fallback: routine1.label,
      }
      : {
        primary: routine1.label,
        fallback: coder1.label,
      },
    vision_multimodal: {
      primary: mm1.label,
      fallback: mm2,
    },
    code_review: {
      primary: reviewer1.label,
      fallback: reviewer2,
    },
    gpu_ml_compute: proColab
      ? {
        primary: 'colab_pro (official colab-mcp open_colab_browser_connection)',
        fallback: 'local CPU/GPU compute or Colab web UI (manual)',
        guidance: COLAB_GUIDANCE,
      }
      : {
        primary: 'manual GPU compute (colab-mcp not connected)',
        fallback: 'local CPU compute or Colab web UI (manual)',
        guidance: COLAB_GUIDANCE,
      },
  };

  // ---- summary ------------------------------------------------------------
  const enabledRoutes = Array.isArray(cfg?.cascade)
    ? cfg.cascade.filter((r) => r && r.enabled !== false)
    : [];
  const summary = {
    proMode,
    generatedAt: new Date(num(now, Date.now())).toISOString(),
    optionalServices: services,
    routeCount: enabledRoutes.length,
    tierCount: Object.keys(tiers).length,
    healthTrackedRoutes: healthObj ? Object.keys(healthObj).length : 0,
    activeCooldowns: cooldownObj ? Object.keys(cooldownObj).length : 0,
  };

  // ---- provider limits ----------------------------------------------------
  const dsBal = externalBalances?.providers?.deepseek || null;
  const orBal = externalBalances?.providers?.openrouter || null;
  const sfBal = externalBalances?.providers?.siliconflow || null;
  const providerLimits = {
    fetchedAt: externalBalances?.fetchedAt || null,
    deepseek: dsBal ? {
      ok: Boolean(dsBal.ok),
      isAvailable: dsBal.ok ? Boolean(dsBal.isAvailable) : null,
      balances: dsBal.ok ? (dsBal.balances || []) : [],
      error: dsBal.ok ? null : (dsBal.error || null),
    } : null,
    openrouter: {
      credits: orBal ? {
        ok: Boolean(orBal.ok),
        usage: orBal.ok ? (orBal.usage ?? null) : null,
        usageDaily: orBal.ok ? (orBal.usageDaily ?? null) : null,
        limitRemaining: orBal.ok ? (orBal.limitRemaining ?? null) : null,
        remainingCredits: orBal.ok ? (orBal.remainingCredits ?? null) : null,
        totalCredits: orBal.ok ? (orBal.totalCredits ?? null) : null,
        isFreeTier: orBal.ok ? Boolean(orBal.isFreeTier) : null,
        error: orBal.ok ? null : (orBal.error || null),
      } : null,
      free: {
        used1m: num(orf.used1m),
        rpmLimit: num(orf.rpmLimit, 20),
        remaining1m: num(orf.remaining1m, 20),
        used24h: num(orf.used24h),
        dailyLimit: num(orf.dailyLimit, 50),
        remaining24h: num(orf.remaining24h, 50),
        pct: num(orf.pct),
        warn: Boolean(orf.warn),
        blocked: Boolean(orf.blocked),
        blockedBy: orf.blockedBy ?? null,
        enabled: orf.enabled !== false,
      },
    },
    siliconflow: sfBal ? {
      ok: Boolean(sfBal.ok),
      balance: sfBal.ok ? (sfBal.balance ?? null) : null,
      totalBalance: sfBal.ok ? (sfBal.totalBalance ?? null) : null,
      error: sfBal.ok ? null : (sfBal.error || null),
    } : null,
    exhaustedProviders,
  };

  // ---- markdown -----------------------------------------------------------
  const md = [];
  md.push(`# agyro capabilities — proMode: **${proMode}**`);
  md.push('');
  md.push('## Plan guardrails');
  md.push(`- Google credits (month): $${gc.spentUsd.toFixed(2)} / $${gc.limitUsd.toFixed(2)} (${gc.pct.toFixed(1)}%)${gc.blocked ? ' **BLOCKED**' : gc.warn ? ' **WARN**' : ''} · ${gc.calls} calls`);
  md.push(`- Gemini CLI (24h): ${cli.used24h} / ${cli.dailyLimit}${cli.blocked ? ' **BLOCKED**' : cli.warn ? ' **WARN**' : ''}${cli.enabled ? '' : ' (disabled)'}`);
  md.push(`- Colab Pro CCU (month): ${colab.usedCcu.toFixed(2)} / ${colab.limitCcu}${colab.blocked ? ' **BLOCKED**' : colab.warn ? ' **WARN**' : ''}${colab.enabled ? '' : ' (disabled)'}`);
  md.push(`- OpenRouter :free: ${num(orf.used1m)}/${num(orf.rpmLimit, 20)} RPM · ${num(orf.used24h)}/${num(orf.dailyLimit, 50)} 24h (${num(orf.pct).toFixed(1)}%)${orf.blocked ? ` **BLOCKED (${orf.blockedBy || 'limit'})**` : orf.warn ? ' **WARN**' : ''}${orf.enabled !== false ? '' : ' (disabled)'}`);
  md.push('');
  md.push('## Provider limits');
  if (dsBal) {
    const dsText = dsBal.ok
      ? `available=${Boolean(dsBal.isAvailable)}, balances=${(dsBal.balances || []).map((b) => `${b.total} ${b.currency}`).join(', ') || 'n/a'}`
      : `unavailable (${dsBal.error || 'error'})`;
    md.push(`- **DeepSeek**: ${dsText}`);
  } else {
    md.push('- **DeepSeek**: not fetched');
  }
  const orCredText = orBal
    ? (orBal.ok
      ? `remainingCredits=${orBal.remainingCredits ?? 'n/a'}, limitRemaining=${orBal.limitRemaining ?? 'n/a'}, totalCredits=${orBal.totalCredits ?? 'n/a'}`
      : `unavailable (${orBal.error || 'error'})`)
    : 'not fetched';
  md.push(`- **OpenRouter**: ${orCredText}; :free ${num(orf.used1m)}/${num(orf.rpmLimit, 20)} RPM · ${num(orf.used24h)}/${num(orf.dailyLimit, 50)} 24h`);
  if (sfBal) {
    const sfText = sfBal.ok
      ? `balance=${sfBal.totalBalance ?? sfBal.balance ?? 'n/a'}`
      : `unavailable (${sfBal.error || 'error'})`;
    md.push(`- **SiliconFlow**: ${sfText}`);
  } else {
    md.push('- **SiliconFlow**: not fetched');
  }
  const gatedEntries = Object.entries(exhaustedProviders);
  md.push(`- **Gated providers**: ${gatedEntries.length ? gatedEntries.map(([k, r]) => `${k} (${r})`).join('; ') : 'none'}`);
  md.push('');
  md.push('## Pro capabilities');
  for (const [name, cap] of Object.entries(proCapabilities)) {
    if (name === 'jules') {
      md.push(`- **jules**: ${cap.status} — ${cap.note}`);
      continue;
    }
    md.push(`- **${name}**: ${cap.status} (${cap.available ? 'available' : 'unavailable'}) — ${cap.tool}`);
  }
  md.push('');
  md.push('## Routing matrix');
  for (const [task, entry] of Object.entries(routingMatrix)) {
    md.push(`- **${task}**: ${entry.primary}; fallback: ${entry.fallback}`);
  }

  return {
    summary,
    planGuardrails,
    providerLimits,
    tiers,
    proCapabilities,
    routingMatrix,
    markdown: md.join('\n'),
  };
}
