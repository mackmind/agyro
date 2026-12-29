// Optional OpenTelemetry GenAI Semantic Conventions OTLP/JSON exporter for agyro v3.0 (W4-2 / S7).
// Strictly opt-in via AGYRO_OTLP_ENDPOINT; default off, fail-open, zero secrets, zero prompt bodies.
import crypto from 'node:crypto';

export function newTraceId() {
  return crypto.randomBytes(16).toString('hex');
}

export function newSpanId() {
  return crypto.randomBytes(8).toString('hex');
}

export function buildGenAiOtlpSpan(ev, { nowMs = Date.now() } = {}) {
  const traceId = /^[0-9a-f]{32}$/i.test(String(ev.traceId || '')) ? String(ev.traceId).toLowerCase() : newTraceId();
  const spanId = /^[0-9a-f]{16}$/i.test(String(ev.spanId || '')) ? String(ev.spanId).toLowerCase() : newSpanId();
  const parentSpanId = /^[0-9a-f]{16}$/i.test(String(ev.parentSpanId || '')) ? String(ev.parentSpanId).toLowerCase() : undefined;
  const endNs = BigInt(nowMs) * 1_000_000n;
  const durNs = BigInt(Math.max(0, Math.round(Number(ev.durationMs) || 0))) * 1_000_000n;
  const startNs = endNs - durNs;

  const attr = (key, val) => {
    if (val === undefined || val === null || val === '') return null;
    if (typeof val === 'boolean') return { key, value: { boolValue: val } };
    if (typeof val === 'number' && Number.isFinite(val)) {
      return Number.isInteger(val)
        ? { key, value: { intValue: String(val) } }
        : { key, value: { doubleValue: val } };
    }
    return { key, value: { stringValue: String(val) } };
  };

  const attributes = [
    attr('gen_ai.system', ev.family || ev.engine || 'unknown'),
    attr('gen_ai.request.model', ev.model || 'unknown'),
    attr('gen_ai.operation.name', ev.kind || 'delegate'),
    attr('gen_ai.usage.input_tokens', Number(ev.inputTokens) || 0),
    attr('gen_ai.usage.output_tokens', Number(ev.outputTokens) || 0),
    attr('gen_ai.usage.reasoning_tokens', Number(ev.reasoningTokens) || 0),
    attr('gen_ai.usage.cached_tokens', Number(ev.cachedTokens) || 0),
    attr('agyro.route.id', ev.routeId),
    attr('agyro.tier', ev.tier),
    attr('agyro.pool.id', ev.poolId),
    attr('agyro.billing.mode', ev.billingMode),
    attr('agyro.ttft_ms', ev.ttftMs),
    attr('agyro.status', ev.status),
    attr('agyro.reason_type', ev.reasonType),
    attr('agyro.limit_kind', ev.limitKind),
    attr('agyro.w1.passed', ev.w1Passed),
    attr('agyro.w2.blocking_count', ev.w2BlockingCount),
    attr('agyro.caller_tag', ev.callerTag),
    attr('agyro.cost_usd', ev.costUsd),
  ].filter(Boolean);

  return {
    resourceSpans: [{
      resource: {
        attributes: [
          { key: 'service.name', value: { stringValue: 'agyro' } },
          { key: 'service.version', value: { stringValue: '3.2.0' } },
        ],
      },
      scopeSpans: [{
        scope: { name: 'agyro.router', version: '3.2.0' },
        spans: [{
          traceId,
          spanId,
          ...(parentSpanId ? { parentSpanId } : {}),
          name: `agyro.${ev.kind || 'delegate'} ${ev.routeId || ''}`.trim(),
          kind: 3, // SPAN_KIND_CLIENT
          startTimeUnixNano: startNs.toString(),
          endTimeUnixNano: endNs.toString(),
          attributes,
          status: { code: ev.status === 'ok' ? 1 : 2 },
        }],
      }],
    }],
  };
}

export async function exportOtlpSpan(ev, { endpoint = process.env.AGYRO_OTLP_ENDPOINT, fetchImpl = fetch } = {}) {
  const url = String(endpoint || '').trim();
  if (!url) return { sent: false, skipped: true };
  try {
    const payload = buildGenAiOtlpSpan(ev);
    const res = await fetchImpl(url, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(3000),
    });
    return { sent: res.ok, status: res.status };
  } catch (e) {
    return { sent: false, error: e?.message || 'otlp export failed' };
  }
}
