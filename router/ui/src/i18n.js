export const SUPPORTED_LANGS = ['en', 'pl'];
const STORAGE_KEY = 'agyro_lang';

export function getStoredLang() {
  try {
    const v = localStorage.getItem(STORAGE_KEY);
    if (v === 'en' || v === 'pl') return v;
  } catch { /* sandboxed iframe */ }
  return 'auto';
}

export function setStoredLang(v) {
  try {
    if (v === 'en' || v === 'pl') localStorage.setItem(STORAGE_KEY, v);
    else localStorage.removeItem(STORAGE_KEY);
  } catch { /* sandboxed iframe */ }
}

export function detectLocale(hostCtx, serverLocale) {
  try {
    const stored = localStorage.getItem(STORAGE_KEY);
    if (stored === 'en' || stored === 'pl') return stored;
  } catch { /* sandboxed iframe */ }
  const hostTag = hostCtx?.locale || hostCtx?.language || hostCtx?.lang;
  if (hostTag) return String(hostTag);
  if (serverLocale) return String(serverLocale);
  let navTag = '';
  try {
    navTag = (typeof navigator !== 'undefined' && (navigator.languages?.[0] || navigator.language)) || '';
  } catch { /* ignore */ }
  if (navTag) return String(navTag);
  return 'en';
}

export function resolveLang(hostCtx, serverLocale) {
  const tag = detectLocale(hostCtx, serverLocale);
  return /^pl/i.test(String(tag || '')) ? 'pl' : 'en';
}

const en = {
  tier_neon: 'Gemini Neon (Dirac)',
  tier_helium: 'Gemini Helium (Dirac)',
  tier_advanced: 'Advanced',
  tier_reviewer: 'Reviewer (W2)',
  tier_coder: 'Coder',
  tier_routine: 'Routine',
  tier_multimodal: 'Multimodal',

  filter_all: 'All',
  filter_acp: 'ACP',
  filter_rest: 'REST',
  filter_opencode: 'OpenCode',
  filter_vibe: 'Vibe',
  filter_perch: 'Perch',
  filter_dirac: 'Dirac',
  filter_freebuff: 'Freebuff',
  filter_commandcode: 'CommandCode',
  filter_free: ':free',
  filter_active: 'Active',

  effort_auto: 'auto (max)',
  effort_ultra: 'ultra',
  effort_max: 'max',
  effort_xhigh: 'xhigh',
  effort_high: 'high',
  effort_medium: 'medium',
  effort_low: 'low',
  effort_off: 'off',

  ctx_auto: 'auto (1M)',
  ctx_1m: '1M',
  ctx_200k: '200K',

  perm_turbo: 'Turbo (allow_always + shell)',
  perm_edits_only: 'Edits only (ask for shell)',
  perm_ask: 'Ask for writes & shell',
  tier_perm_inherit: 'Inherit global',
  tier_perm_turbo: 'Turbo',
  tier_perm_edits_only: 'Edits only',
  tier_perm_ask: 'Ask',
  perm_tooltip: 'Permission policy for router ACP subprocesses. cwd boundaries, allow_edits=false and protected read-only dirs are always enforced.',

  working: 'Working:',
  recent_runs: 'Recent runs ({n})',
  show: 'Show',
  hide: 'Hide',

  missing: 'MISSING',
  local_prefix: 'local:',
  stealth_tip: 'Skipped when confidential_only:true',
  pinned: 'pinned',
  reasoning: 'Reasoning',
  context: 'Context',
  pin_tip: 'Attach model suggestion to the next message',
  pin: 'Pin',
  unpin: 'Unpin',
  tier_remove: '× From tier',
  set_primary: 'Set as #1',
  confirm_delete: 'Confirm delete?',
  cancel: 'Cancel',
  delete: 'Delete',
  toggle: 'Toggle',
  test_btn: 'Test',
  default_badge: 'default',

  tier_fallback: 'Fallback tier',
  none: '(none)',
  tier_permissions: 'Tier permissions',
  add_to_tier: 'Add to tier',
  pick_route: '— pick route —',
  add_btn: '+ Add',
  tier_empty: 'No routes assigned to this tier.',

  usage_period: 'Period:',
  usage_today: 'Today',
  usage_7d: '7 days',
  usage_30d: '30 days',
  usage_all: 'All',
  refresh_balances: '↻ Refresh external balances',
  loading_stats: 'Loading stats…',
  kpi_calls: 'Calls',
  kpi_tokens: 'Tokens IN / OUT',
  kpi_limits: 'Limits (429 / Quota / Auth)',
  kpi_saved: 'AGY turns saved',
  th_route: 'Route',
  th_engine: 'Engine',
  th_calls: 'Calls',
  th_ok: 'OK%',
  th_limits: 'Limits',
  th_avg: 'Avg time',
  th_status: 'Status',
  usage_empty: 'No recorded calls in the selected period.',
  no_limit: 'no limit',
  or_usage: 'usage: {v}',
  or_remaining: 'remaining: {v}',
  sessions: 'sessions:',
  steps: 'steps:',
  ok_word: 'OK',
  external_balances: 'External balances & official stats',
  estimated: 'estimated',
  family_costs: 'Model family costs',
  calls_word: 'calls',

  form_type: 'Type',
  form_type_rest: 'REST (openai_chat)',
  form_acp: 'ACP',
  form_engine: 'ACP engine',
  form_id: 'ID',
  form_id_ph: 'e.g. rest-my-model',
  form_label: 'Label',
  form_label_ph: 'optional',
  form_model: 'Model ID',
  form_model_ph: 'e.g. vendor/model',
  form_baseurl: 'Base URL',
  form_apikey_env: 'API key env var name (name only!)',
  form_apikey_ph: 'e.g. MY_API_KEY',
  form_aliases: 'Aliases (comma-separated)',
  form_tags: 'Tags (comma-separated)',
  form_health: 'Local health check (TCP)',
  form_add: 'Add route',
  form_close: 'Close',

  loading: 'Loading…',
  no_data: 'No data. ',
  refresh: 'Refresh',
  saved_today: 'AGY turns saved today: {n}',
  paused_sessions: 'paused sessions: {n}',
  acp_permissions: 'ACP permissions',
  test_active: 'Test active',
  add: '+ Add',
  open_models: 'Open models.json',
  enabled_count: 'Enabled {a}/{b}',
  auth_banner_prefix: 'Auth session expired for:',
  auth_banner_suffix: ' — run the CLI once (e.g. <code>perch</code> or <code>perch login</code>).',
  unblock_auth: '↻ Unblock after login',
  model_banner_prefix: 'Model unavailable/retired for:',
  unblock_model: '↻ Unblock model_unavailable',
  tab_all: 'All ({n})',
  tab_usage: '📊 Usage & Limits',
  filter_empty: 'No routes in this filter.',
  refreshed: 'refreshed {time}',
  working_status: 'working…',
  error_fallback: 'Error',
  openfile_err_view: 'Could not open the file in this view (no side panel).',
  openfile_err_path: 'This view does not support opening files. Path: ',
  pin_model_ctx: 'For the next delegate_smart_task call use preferred_model: "{id}"',
  pinned_notice: 'Pinned {id} for the next message.',
  unpinned_notice: 'Unpinned.',
  lang_label: 'Language',
  lang_auto: 'Auto',
  lang_en: 'EN',
  lang_pl: 'PL',
};

const pl = {
  tier_neon: 'Gemini Neon (Dirac)',
  tier_helium: 'Gemini Helium (Dirac)',
  tier_advanced: 'Zaawansowany',
  tier_reviewer: 'Recenzent (W2)',
  tier_coder: 'Koder',
  tier_routine: 'Rutynowy',
  tier_multimodal: 'Multimodalny',

  filter_all: 'Wszystkie',
  filter_acp: 'ACP',
  filter_rest: 'REST',
  filter_opencode: 'OpenCode',
  filter_vibe: 'Vibe',
  filter_perch: 'Perch',
  filter_dirac: 'Dirac',
  filter_freebuff: 'Freebuff',
  filter_commandcode: 'CommandCode',
  filter_free: ':free',
  filter_active: 'Aktywne',

  effort_auto: 'auto (max)',
  effort_ultra: 'ultra',
  effort_max: 'max',
  effort_xhigh: 'xhigh',
  effort_high: 'high',
  effort_medium: 'medium',
  effort_low: 'low',
  effort_off: 'off',

  ctx_auto: 'auto (1M)',
  ctx_1m: '1M',
  ctx_200k: '200K',

  perm_turbo: 'Turbo (allow_always + powłoka)',
  perm_edits_only: 'Tylko edycje (pytaj o shell)',
  perm_ask: 'Pytaj o zapis i shell',
  tier_perm_inherit: 'Dziedzicz globalne',
  tier_perm_turbo: 'Turbo',
  tier_perm_edits_only: 'Tylko edycje',
  tier_perm_ask: 'Pytaj',
  perm_tooltip: 'Polityka uprawnień podprocesów ACP routera. Granice cwd, allow_edits=false oraz chronione katalogi read-only są zawsze chronione.',

  working: 'Pracuje:',
  recent_runs: 'Ostatnie wywołania ({n})',
  show: 'Pokaż',
  hide: 'Ukryj',

  missing: 'BRAK',
  local_prefix: 'lokalnie:',
  stealth_tip: 'Pomijany przy confidential_only:true',
  pinned: 'przypięty',
  reasoning: 'Reasoning',
  context: 'Kontekst',
  pin_tip: 'Dołącz sugestię modelu do następnej wiadomości',
  pin: 'Przypnij',
  unpin: 'Odepnij',
  tier_remove: '× Z tieru',
  set_primary: 'Ustaw jako #1',
  confirm_delete: 'Potwierdź usunięcie?',
  cancel: 'Anuluj',
  delete: 'Usuń',
  toggle: 'Włącz/wyłącz',
  test_btn: 'Testuj',
  default_badge: 'domyślna',

  tier_fallback: 'Fallback tier',
  none: '(brak)',
  tier_permissions: 'Uprawnienia tieru',
  add_to_tier: 'Dodaj do tieru',
  pick_route: '— wybierz trasę —',
  add_btn: '+ Dodaj',
  tier_empty: 'Brak tras przypisanych do tego tieru.',

  usage_period: 'Okres:',
  usage_today: 'Dziś',
  usage_7d: '7 dni',
  usage_30d: '30 dni',
  usage_all: 'Wszystko',
  refresh_balances: '↻ Odśwież salda zewnętrzne',
  loading_stats: 'Ładowanie statystyk…',
  kpi_calls: 'Wywołania',
  kpi_tokens: 'Tokeny IN / OUT',
  kpi_limits: 'Limity (429 / Quota / Auth)',
  kpi_saved: 'Zaoszczędzone tury AGY',
  th_route: 'Trasa',
  th_engine: 'Silnik',
  th_calls: 'Wywołania',
  th_ok: 'OK%',
  th_limits: 'Limity',
  th_avg: 'Śr. czas',
  th_status: 'Status',
  usage_empty: 'Brak zapisanych wywołań w wybranym okresie.',
  no_limit: 'brak limitu',
  or_usage: 'usage: {v}',
  or_remaining: 'remaining: {v}',
  sessions: 'sesje:',
  steps: 'kroki:',
  ok_word: 'OK',
  external_balances: 'Oficjalne salda i statystyki zewnętrzne',
  estimated: 'szacunek',
  family_costs: 'Koszty rodzin modeli',
  calls_word: 'wywołań',

  form_type: 'Typ',
  form_type_rest: 'REST (openai_chat)',
  form_acp: 'ACP',
  form_engine: 'Silnik ACP',
  form_id: 'ID',
  form_id_ph: 'np. rest-moj-model',
  form_label: 'Etykieta',
  form_label_ph: 'opcjonalnie',
  form_model: 'Model ID',
  form_model_ph: 'np. vendor/model',
  form_baseurl: 'Base URL',
  form_apikey_env: 'Nazwa zmiennej z kluczem (tylko nazwa env!)',
  form_apikey_ph: 'np. MY_API_KEY',
  form_aliases: 'Aliasy (po przecinku)',
  form_tags: 'Tagi (po przecinku)',
  form_health: 'Lokalny health-check (TCP)',
  form_add: 'Dodaj trasę',
  form_close: 'Zamknij',

  loading: 'Ładowanie…',
  no_data: 'Brak danych. ',
  refresh: 'Odśwież',
  saved_today: 'dziś zaoszczędzone tury AGY: {n}',
  paused_sessions: 'wstrzymane sesje: {n}',
  acp_permissions: 'Uprawnienia ACP',
  test_active: 'Testuj aktywne',
  add: '+ Dodaj',
  open_models: 'Otwórz models.json',
  enabled_count: 'Włączone {a}/{b}',
  auth_banner_prefix: 'Wygasła sesja auth dla:',
  auth_banner_suffix: ' — uruchom raz CLI (np. <code>perch</code> lub <code>perch login</code>).',
  unblock_auth: '↻ Odblokuj po zalogowaniu',
  model_banner_prefix: 'Model niedostępny/wycofany dla:',
  unblock_model: '↻ Odblokuj model_unavailable',
  tab_all: 'Wszystkie ({n})',
  tab_usage: '📊 Zużycie & Limity',
  filter_empty: 'Brak tras w tym filtrze.',
  refreshed: 'odświeżono {time}',
  working_status: 'pracuję…',
  error_fallback: 'Błąd',
  openfile_err_view: 'Nie można otworzyć pliku w tym widoku (brak panelu bocznego).',
  openfile_err_path: 'Ten widok nie obsługuje otwierania plików. Ścieżka: ',
  pin_model_ctx: 'Przy następnym delegowaniu przez delegate_smart_task użyj preferred_model: "{id}"',
  pinned_notice: 'Przypięto {id} do następnej wiadomości.',
  unpinned_notice: 'Odpięto.',
  lang_label: 'Język',
  lang_auto: 'Auto',
  lang_en: 'EN',
  lang_pl: 'PL',
};

export function createT(lang) {
  const dict = lang === 'pl' ? pl : en;
  return (key, vars = {}) => {
    const val = dict[key] ?? en[key] ?? key;
    return String(val).replace(/\{(\w+)\}/g, (_, k) => (vars[k] ?? ''));
  };
}
