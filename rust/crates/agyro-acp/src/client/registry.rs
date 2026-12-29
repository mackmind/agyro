//! Session registry managing active, paused (Return-and-Resume), and `keep_alive` ACP actors.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::Utc;
use tokio::sync::{mpsc, oneshot};

use super::types::{AcpError, AcpOutcome};

/// Internal commands sent to a single ACP session actor task.
pub(crate) enum SessionCmd {
    Resume {
        decision_reply: String,
        timeout_ms: Option<u64>,
        reply_tx: oneshot::Sender<AcpOutcome>,
    },
    FollowUp {
        prompt: String,
        timeout_ms: u64,
        stall_timeout_ms: u64,
        reply_tx: oneshot::Sender<AcpOutcome>,
    },
    Close {
        graceful: bool,
    },
}

struct SessionRecord {
    cmd_tx: mpsc::UnboundedSender<SessionCmd>,
    paused: bool,
    expires_at_ms: i64,
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// Thread-safe registry of live and paused ACP sessions.
/// Never holds its internal `std::sync::Mutex` across an `.await`.
#[derive(Default)]
pub struct AcpSessionManager {
    sessions: Mutex<HashMap<String, SessionRecord>>,
    reaper_started: Mutex<bool>,
}

impl AcpSessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn ensure_reaper(self: &Arc<Self>) {
        let should_spawn = {
            let Ok(mut started) = self.reaper_started.lock() else {
                return;
            };
            if *started {
                false
            } else {
                *started = true;
                true
            }
        };
        if !should_spawn {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            interval.tick().await;
            loop {
                interval.tick().await;
                let Some(mgr) = weak.upgrade() else {
                    break;
                };
                mgr.reap_expired();
            }
        });
    }

    pub(crate) fn register_active(
        &self,
        session_id: String,
        cmd_tx: mpsc::UnboundedSender<SessionCmd>,
    ) {
        if let Ok(mut map) = self.sessions.lock() {
            map.insert(
                session_id,
                SessionRecord {
                    cmd_tx,
                    paused: false,
                    expires_at_ms: 0,
                },
            );
        }
    }

    pub(crate) fn rename_session(&self, old_id: &str, new_id: &str) {
        if old_id == new_id {
            return;
        }
        if let Ok(mut map) = self.sessions.lock() {
            if let Some(rec) = map.remove(old_id) {
                map.insert(new_id.to_string(), rec);
            }
        }
    }

    pub(crate) fn mark_paused(
        &self,
        session_id: &str,
        cmd_tx: mpsc::UnboundedSender<SessionCmd>,
        ttl_ms: u64,
    ) {
        let exp = now_ms().saturating_add(i64::try_from(ttl_ms).unwrap_or(i64::MAX / 2));
        if let Ok(mut map) = self.sessions.lock() {
            map.insert(
                session_id.to_string(),
                SessionRecord {
                    cmd_tx,
                    paused: true,
                    expires_at_ms: exp,
                },
            );
        }
    }

    pub(crate) fn unregister(&self, session_id: &str) {
        if let Ok(mut map) = self.sessions.lock() {
            map.remove(session_id);
        }
    }

    fn reap_expired(&self) {
        let now = now_ms();
        let expired: Vec<mpsc::UnboundedSender<SessionCmd>> = {
            let Ok(mut map) = self.sessions.lock() else {
                return;
            };
            let keys: Vec<String> = map
                .iter()
                .filter(|(_, r)| r.paused && r.expires_at_ms > 0 && r.expires_at_ms < now)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| map.remove(&k).map(|r| r.cmd_tx))
                .collect()
        };
        for tx in expired {
            let _sent = tx.send(SessionCmd::Close { graceful: true });
        }
    }

    /// Resume a paused Return-and-Resume session with the caller's decision reply.
    pub async fn resume_session(
        &self,
        session_id: &str,
        decision_reply: &str,
        timeout_ms: Option<u64>,
    ) -> AcpOutcome {
        let cmd_tx = {
            let Ok(mut map) = self.sessions.lock() else {
                return AcpOutcome::Error(AcpError {
                    error: "session registry lock poisoned".to_string(),
                    ..Default::default()
                });
            };
            match map.get_mut(session_id) {
                Some(rec) if rec.paused => {
                    rec.paused = false;
                    rec.expires_at_ms = 0;
                    Some(rec.cmd_tx.clone())
                }
                _ => None,
            }
        };

        let Some(tx) = cmd_tx else {
            return AcpOutcome::Error(AcpError {
                error: format!(
                    "Brak wstrzymanej sesji {session_id} (wygasła lub została zakończona). Uruchom zadanie ponownie."
                ),
                ..Default::default()
            });
        };

        let (reply_tx, reply_rx) = oneshot::channel();
        if tx
            .send(SessionCmd::Resume {
                decision_reply: decision_reply.to_string(),
                timeout_ms,
                reply_tx,
            })
            .is_err()
        {
            self.unregister(session_id);
            return AcpOutcome::Error(AcpError {
                error: format!("Sesja {session_id} została już zakończona."),
                ..Default::default()
            });
        }

        reply_rx.await.unwrap_or_else(|_| {
            AcpOutcome::Error(AcpError {
                error: format!("Sesja {session_id} została przerwana przed odpowiedzią."),
                ..Default::default()
            })
        })
    }

    /// Cancel a paused session and terminate its child process tree.
    pub fn cancel_paused(&self, session_id: &str) -> bool {
        if session_id.is_empty() {
            return false;
        }
        let tx = {
            let Ok(mut map) = self.sessions.lock() else {
                return false;
            };
            if map.get(session_id).is_some_and(|r| r.paused) {
                map.remove(session_id).map(|r| r.cmd_tx)
            } else {
                None
            }
        };
        if let Some(cmd_tx) = tx {
            let _sent = cmd_tx.send(SessionCmd::Close { graceful: true });
            return true;
        }
        false
    }

    /// Number of currently paused Return-and-Resume sessions.
    pub fn paused_count(&self) -> usize {
        self.sessions
            .lock()
            .map(|map| map.values().filter(|r| r.paused).count())
            .unwrap_or(0)
    }

    /// Total number of tracked sessions (active + paused + keep-alive).
    pub fn active_count(&self) -> usize {
        self.sessions.lock().map(|map| map.len()).unwrap_or(0)
    }

    /// Gracefully close every active and paused session in the registry.
    pub fn shutdown_all(&self) {
        let txs: Vec<mpsc::UnboundedSender<SessionCmd>> = {
            let Ok(mut map) = self.sessions.lock() else {
                return;
            };
            map.drain().map(|(_, r)| r.cmd_tx).collect()
        };
        for tx in txs {
            let _sent = tx.send(SessionCmd::Close { graceful: true });
        }
    }
}

/// Process-global shared [`AcpSessionManager`].
pub fn global_session_manager() -> &'static Arc<AcpSessionManager> {
    static MGR: OnceLock<Arc<AcpSessionManager>> = OnceLock::new();
    MGR.get_or_init(|| Arc::new(AcpSessionManager::new()))
}

/// Resume a paused Return-and-Resume session in the global registry.
pub async fn resume_acp_session(session_id: &str, decision_reply: &str) -> AcpOutcome {
    global_session_manager()
        .resume_session(session_id, decision_reply, None)
        .await
}

/// Resume a paused Return-and-Resume session with an explicit timeout override.
pub async fn resume_acp_session_with_timeout(
    session_id: &str,
    decision_reply: &str,
    timeout_ms: u64,
) -> AcpOutcome {
    global_session_manager()
        .resume_session(session_id, decision_reply, Some(timeout_ms))
        .await
}

/// Cancel a paused session in the global registry.
pub fn cancel_paused_session(session_id: &str) -> bool {
    global_session_manager().cancel_paused(session_id)
}

/// Count currently paused Return-and-Resume sessions in the global registry.
pub fn paused_sessions_count() -> usize {
    global_session_manager().paused_count()
}

/// Gracefully shut down all active and paused sessions in the global registry.
pub fn shutdown_all_sessions() {
    global_session_manager().shutdown_all();
}
