pub mod bandit;
pub mod cache;
pub mod capabilities;
pub mod circuit_breaker;
pub mod classifier;
pub mod config;
pub mod guardrails;
pub mod mcp_profiles;
pub mod otel;
pub mod redact;
pub mod safety;
pub mod usage;

#[derive(Debug, serde::Serialize, thiserror::Error)]
#[error("anchor error")]
pub struct AnchorError;

#[derive(Debug, serde::Serialize)]
pub struct Anchor {
    pub value: String,
}

pub fn crate_name() -> &'static str {
    "agyro-core"
}

pub fn empty_object() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

pub fn dependency_type_ids() -> Vec<std::any::TypeId> {
    vec![
        std::any::TypeId::of::<serde_json::Value>(),
        std::any::TypeId::of::<regex::Regex>(),
        std::any::TypeId::of::<sha2::Sha256>(),
        std::any::TypeId::of::<rand::rngs::StdRng>(),
        std::any::TypeId::of::<rand_distr::Normal<f64>>(),
        std::any::TypeId::of::<base64::engine::general_purpose::GeneralPurpose>(),
        std::any::TypeId::of::<chrono::DateTime<chrono::Utc>>(),
        std::any::TypeId::of::<url::Url>(),
        std::any::TypeId::of::<indexmap::IndexMap<String, String>>(),
        std::any::TypeId::of::<tokio::runtime::Runtime>(),
        std::any::TypeId::of::<tokio_util::sync::CancellationToken>(),
        std::any::TypeId::of::<futures_util::future::Ready<()>>(),
        std::any::TypeId::of::<bytes::Bytes>(),
        std::any::TypeId::of::<rayon::ThreadPool>(),
        std::any::TypeId::of::<tempfile::TempDir>(),
        std::any::TypeId::of::<AnchorError>(),
        std::any::TypeId::of::<Anchor>(),
    ]
}

pub fn anchor_error() -> AnchorError {
    AnchorError
}

pub fn anchor_anyhow() -> anyhow::Result<()> {
    Ok(())
}

pub fn decode_hex_anchor() -> Result<Vec<u8>, hex::FromHexError> {
    hex::decode("00")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_knows_its_name() {
        assert_eq!(crate_name(), "agyro-core");
        assert!(empty_object().is_object());
        assert!(!dependency_type_ids().is_empty());
        assert_eq!(anchor_error().to_string(), "anchor error");
        let _ = serde_json::to_string(&Anchor {
            value: "x".to_string(),
        });
    }
}
