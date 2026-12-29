//! OpenAI-compatible streaming SSE REST client, hedged read-only caller,
//! and official Gemini Pro tools (Batch / Context Cache / CLI / Colab CCU).

pub mod gemini_cli;
pub mod gemini_pro;
pub mod gemini_types;
pub mod rest_client;
pub mod rest_hedged;
pub mod rest_transport;
pub mod sse;

pub use gemini_pro::{
    colab_ccu_rate, create_gemini_cache, delete_gemini_cache, generate_with_gemini_cache,
    get_gemini_batch_status, record_colab_ccu_usage, run_gemini_cli_readonly, submit_gemini_batch,
    ColabCcuOptions, GeminiBatchOptions, GeminiBatchStatusOptions, GeminiCacheCreateOptions,
    GeminiCacheDeleteOptions, GeminiCacheGenerateOptions, GeminiCliOptions, GeminiProResult,
    API_KEY_FALLBACK_HINT, COLAB_CCU_PER_HOUR, COLAB_GUIDANCE, DEFAULT_GEMINI_BASE_URL,
    GEMINI_CLI_FALLBACK_HINT, ROUTER_FALLBACK_HINT,
};
pub use rest_client::{
    build_http_client, call_rest, call_rest_hedged, HedgedRestOptions, RestCallOptions,
    RestCallResult, RestProgressCallback, RestProgressEvent, CHECKPOINT_EVERY_CHARS,
    DECISION_MARKER, DEFAULT_HEDGE_DELAY_MS, DEFAULT_STALL_MS, SYSTEM_PROMPT,
};
pub use sse::{
    extract_rate_limit_headers, looks_like_sse_body, read_sse_stream, read_sse_text,
    NormalizedUsage, ParsedSse, SseState, Utf8StreamDecoder, RATE_LIMIT_HEADER_NAMES,
};

pub fn crate_name() -> &'static str {
    "agyro-rest"
}

pub fn dependencies() -> Vec<&'static str> {
    vec![agyro_core::crate_name(), agyro_context::crate_name()]
}

pub fn http_client_type() -> std::any::TypeId {
    std::any::TypeId::of::<reqwest::Client>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_knows_its_name() {
        assert_eq!(crate_name(), "agyro-rest");
        assert_eq!(dependencies(), vec!["agyro-core", "agyro-context"]);
        let _ = http_client_type();
    }
}
