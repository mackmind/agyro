//! Bounded in-memory SHA-256 content-addressed LRU response cache.
//!
//! 1:1 parity with `router/response-cache.mjs`. Refuses to store string values that
//! change under [`redact_secrets`].

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::redact::redact_secrets;

pub const DEFAULT_TTL_MS: i64 = 15 * 60 * 1000;
pub const DEFAULT_MAX_ENTRIES: usize = 100;

/// Cache hit/miss and occupancy statistics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheStats {
    pub size: usize,
    pub max_entries: usize,
    pub hits: u64,
    pub misses: u64,
}

/// Options for inserting an item into [`ResponseCache`].
#[derive(Debug, Clone)]
pub struct CacheSetOptions<'a> {
    pub secret_values: &'a [String],
    pub now_ms: i64,
    pub custom_ttl_ms: Option<i64>,
}

impl<'a> CacheSetOptions<'a> {
    pub fn new(now_ms: i64) -> Self {
        Self {
            secret_values: &[],
            now_ms,
            custom_ttl_ms: None,
        }
    }
}

struct CacheEntry<V> {
    value: V,
    expires_at: i64,
}

/// Build a NUL-separated SHA-256 cache key prefixed with `namespace:`.
pub fn make_cache_key(namespace: &str, parts: &[&str]) -> String {
    let ns = if namespace.is_empty() {
        "default"
    } else {
        namespace
    };
    let mut hasher = Sha256::new();
    hasher.update(ns.as_bytes());
    hasher.update([0u8]);
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0u8]);
    }
    let digest = hex::encode(hasher.finalize());
    format!("{ns}:{digest}")
}

/// Bounded LRU response cache with per-entry TTL.
pub struct ResponseCache<V = String> {
    map: IndexMap<String, CacheEntry<V>>,
    ttl_ms: i64,
    max_entries: usize,
    hits: u64,
    misses: u64,
}

impl<V> ResponseCache<V> {
    pub fn new(max_entries: usize, ttl_ms: i64) -> Self {
        Self {
            map: IndexMap::new(),
            ttl_ms,
            max_entries,
            hits: 0,
            misses: 0,
        }
    }

    pub fn get(&mut self, key: &str, now_ms: i64) -> Option<&V> {
        let idx = match self.map.get_index_of(key) {
            Some(i) => i,
            None => {
                self.misses += 1;
                return None;
            }
        };
        let expired = self
            .map
            .get_index(idx)
            .is_some_and(|(_, e)| now_ms >= e.expires_at);
        if expired {
            self.map.shift_remove_index(idx);
            self.misses += 1;
            return None;
        }
        let last = self.map.len().saturating_sub(1);
        if idx != last {
            self.map.move_index(idx, last);
        }
        self.hits += 1;
        self.map.get(key).map(|e| &e.value)
    }

    fn insert_raw(&mut self, key: String, value: V, now_ms: i64, custom_ttl_ms: Option<i64>) {
        if self.max_entries == 0 {
            return;
        }
        self.map.shift_remove(&key);
        while self.map.len() >= self.max_entries {
            self.map.shift_remove_index(0);
        }
        let ttl = custom_ttl_ms.unwrap_or(self.ttl_ms);
        self.map.insert(
            key,
            CacheEntry {
                value,
                expires_at: now_ms.saturating_add(ttl),
            },
        );
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.hits = 0;
        self.misses = 0;
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            size: self.map.len(),
            max_entries: self.max_entries,
            hits: self.hits,
            misses: self.misses,
        }
    }
}

impl Default for ResponseCache<String> {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ENTRIES, DEFAULT_TTL_MS)
    }
}

impl ResponseCache<String> {
    /// Insert a string value, refusing storage when `redact_secrets` modifies the content.
    pub fn set(&mut self, key: String, value: String, opts: &CacheSetOptions<'_>) -> bool {
        let cleaned = redact_secrets(&value, opts.secret_values);
        if cleaned != value {
            return false;
        }
        self.insert_raw(key, value, opts.now_ms, opts.custom_ttl_ms);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_ttl_and_secret_guard() {
        let mut cache = ResponseCache::new(2, 1000);
        let k1 = make_cache_key("ns", &["a", "b"]);
        let k2 = make_cache_key("ns", &["a", "b"]);
        assert_eq!(k1, k2);
        assert!(k1.starts_with("ns:"));

        assert!(cache.set(k1.clone(), "hello".to_string(), &CacheSetOptions::new(100)));
        assert_eq!(cache.get(&k1, 200).map(String::as_str), Some("hello"));
        assert_eq!(cache.get(&k1, 1500), None);

        // Refuse caching secrets
        assert!(!cache.set(
            "k-secret".to_string(),
            concat!("token=", "sk-", "1234567890abcdef1234567890").to_string(),
            &CacheSetOptions::new(100),
        ));
        assert_eq!(cache.get("k-secret", 100), None);

        // Refuse literal secret value
        let secrets = vec!["my-custom-secret-val".to_string()];
        assert!(!cache.set(
            "k-lit".to_string(),
            "leaked my-custom-secret-val here".to_string(),
            &CacheSetOptions {
                secret_values: &secrets,
                now_ms: 100,
                custom_ttl_ms: None,
            },
        ));
    }

    #[test]
    fn lru_evicts_least_recently_used() {
        let mut cache = ResponseCache::new(2, 10_000);
        assert!(cache.set("k1".into(), "v1".into(), &CacheSetOptions::new(0)));
        assert!(cache.set("k2".into(), "v2".into(), &CacheSetOptions::new(0)));
        // Touch k1 so k2 becomes oldest
        assert_eq!(cache.get("k1", 10).map(String::as_str), Some("v1"));
        assert!(cache.set("k3".into(), "v3".into(), &CacheSetOptions::new(20)));
        assert_eq!(cache.get("k2", 30), None);
        assert_eq!(cache.get("k1", 30).map(String::as_str), Some("v1"));
        assert_eq!(cache.get("k3", 30).map(String::as_str), Some("v3"));
        assert_eq!(cache.stats().size, 2);
    }
}
