// Deterministic Zero-LLM Task Complexity Classifier for agyro v3.0 (W3-3 / S3).
// Runs in <1 ms with zero token cost. Invoked ONLY when tier === 'auto'.
import fs from 'node:fs';
import path from 'node:path';

const ADVANCED_RE = /\b(architect(?:ure)?|architektur\p{L}*|redesign|migration|migracj\p{L}*|multi[- ]?file|wieloplik\p{L}*|refactor(?:ing)?|refaktor\p{L}*|security\s+audit|race\s+condition|deadlock|memory\s+leak|performance\s+overhaul|full\s+rewrite|przepisz|zaprojektuj|deep\s+debug|root\s+cause|system\s+design)\b/iu;
const ROUTINE_RE = /\b(typo|literówk\p{L}*|rename|zmie[ńn]\s+nazw\p{L}*|comment|komentarz\p{L}*|docstring|format(?:ting)?|sformatuj|boilerplate|translate|przetłumacz|summarize|podsumuj|one[- ]?line|triage|quick\s+check|szybki|simple\s+edit|drobna)\b/iu;

export function classifyTaskComplexity({
  taskDescription = '',
  filePaths = [],
  imagePaths = [],
  cwd = process.cwd(),
  allowEdits = true,
  goalMode = false,
} = {}) {
  const reasons = [];
  if (Array.isArray(imagePaths) && imagePaths.length > 0) {
    return { suggestedTier: 'multimodal', confidence: 0.98, reasons: [`${imagePaths.length} image(s) attached`] };
  }

  const text = String(taskDescription || '');
  const files = Array.isArray(filePaths) ? filePaths : [];
  let totalBytes = 0;
  for (const fp of files.slice(0, 30)) {
    try {
      const st = fs.statSync(path.resolve(cwd || process.cwd(), fp));
      if (st.isFile()) totalBytes += st.size;
    } catch { /* ignore */ }
  }

  let score = 0;
  if (goalMode) { score += 2; reasons.push('goal_mode'); }
  if (files.length >= 6) { score += 2; reasons.push(`${files.length} files`); }
  else if (files.length >= 3) { score += 1; reasons.push(`${files.length} files`); }

  if (totalBytes >= 120_000) { score += 2; reasons.push(`${Math.round(totalBytes / 1024)}KB context`); }
  else if (totalBytes >= 40_000) { score += 1; reasons.push(`${Math.round(totalBytes / 1024)}KB context`); }

  if (text.length >= 1500) { score += 1; reasons.push('long specification'); }
  if (ADVANCED_RE.test(text)) { score += 2; reasons.push('advanced keyword match'); }
  if (ROUTINE_RE.test(text)) { score -= 2; reasons.push('routine keyword match'); }
  if (!allowEdits && text.length < 400 && files.length <= 1) { score -= 1; reasons.push('short read-only'); }

  if (score >= 3) return { suggestedTier: 'advanced', confidence: Math.min(0.95, 0.65 + score * 0.06), reasons };
  if (score <= -2) return { suggestedTier: 'routine', confidence: Math.min(0.92, 0.65 + Math.abs(score) * 0.06), reasons };
  return { suggestedTier: 'coder', confidence: 0.72, reasons: reasons.length ? reasons : ['default coding task'] };
}
