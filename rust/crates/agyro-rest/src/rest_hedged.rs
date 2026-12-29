//! Staggered hedged execution for idempotent read-only REST calls.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use agyro_core::config::RouteConfig;

use crate::rest_client::{
    call_rest, HedgedRestOptions, RestCallResult, RestProgressCallback, RestProgressEvent,
};
use crate::rest_transport::is_cancelled;

/// Staggered hedged execution for idempotent read-only REST calls.
///
/// Launches `routes[0]` immediately; if no first text byte arrives within `hedge_delay_ms`
/// (or primary fails early), launches `routes[1]` concurrently. The first winning response
/// immediately cancels the loser via `CancellationToken`.
pub async fn call_rest_hedged(opts: HedgedRestOptions) -> RestCallResult {
    let candidates: Vec<RouteConfig> = opts
        .routes
        .into_iter()
        .filter(|r| r.route_type == "openai_chat")
        .collect();
    if candidates.is_empty() {
        return RestCallResult {
            ok: false,
            reason: Some("No REST routes for hedged call".to_string()),
            ..Default::default()
        };
    }
    if candidates.len() == 1 || opts.hedge_delay_ms == 0 {
        let route = candidates[0].clone();
        let mut single_opts = opts.call;
        single_opts.route = route.clone();
        let mut res = call_rest(single_opts).await;
        res.route = Some(route);
        return res;
    }

    let primary = candidates[0].clone();
    let secondary = candidates[1].clone();
    let caller_cancel = opts.call.cancel_token.clone();
    if is_cancelled(caller_cancel.as_ref()) {
        return RestCallResult {
            ok: false,
            reason_type: Some("cancelled".to_string()),
            reason: Some("cancelled by caller".to_string()),
            route: Some(primary),
            ..Default::default()
        };
    }

    let c1 = caller_cancel
        .as_ref()
        .map_or_else(CancellationToken::new, CancellationToken::child_token);
    let c2 = caller_cancel
        .as_ref()
        .map_or_else(CancellationToken::new, CancellationToken::child_token);

    let primary_saw_byte = Arc::new(AtomicBool::new(false));
    let orig_progress = opts.call.on_progress.clone();
    let saw_flag = Arc::clone(&primary_saw_byte);
    let wrapped_progress: RestProgressCallback = Arc::new(move |ev| {
        if let RestProgressEvent::Text { chars, .. } = &ev {
            if *chars > 0 {
                saw_flag.store(true, Ordering::Release);
            }
        }
        if let Some(ref cb) = orig_progress {
            cb(ev);
        }
    });

    let mut primary_opts = opts.call.clone();
    primary_opts.route = primary.clone();
    primary_opts.cancel_token = Some(c1.clone());
    primary_opts.on_progress = Some(wrapped_progress);

    let mut secondary_opts = opts.call;
    secondary_opts.route = secondary.clone();
    secondary_opts.cancel_token = Some(c2.clone());

    let primary_fut = tokio::spawn(async move {
        let mut res = call_rest(primary_opts).await;
        res.route = Some(primary);
        res
    });
    tokio::pin!(primary_fut);

    let delay = Duration::from_millis(opts.hedge_delay_ms);
    let hedge_sleep = tokio::time::sleep(delay);
    tokio::pin!(hedge_sleep);

    // Phase 1: wait for primary result or hedge timer expiry.
    let first_err: Option<RestCallResult> = tokio::select! {
        p_join = &mut primary_fut => {
            let p_res = join_or_err(p_join, "primary task join error");
            if p_res.ok {
                c2.cancel();
                return p_res;
            }
            Some(p_res)
        }
        _ = &mut hedge_sleep => {
            if !primary_saw_byte.load(Ordering::Acquire) {
                None
            } else {
                let p_res = join_or_err(primary_fut.as_mut().await, "primary task join error");
                if p_res.ok {
                    c2.cancel();
                    return p_res;
                }
                Some(p_res)
            }
        }
    };

    let mut secondary_fut = tokio::spawn(async move {
        let mut res = call_rest(secondary_opts).await;
        res.route = Some(secondary);
        res
    });

    if let Some(err_primary) = first_err {
        let s_res = join_or_err(secondary_fut.await, "hedge task join error");
        if s_res.ok {
            return mark_hedged(s_res);
        }
        return err_primary;
    }

    // Phase 2: race primary and secondary concurrently.
    tokio::select! {
        p_join = &mut primary_fut => {
            let p_res = join_or_err(p_join, "primary task join error");
            if p_res.ok {
                c2.cancel();
                return mark_hedged(p_res);
            }
            let s_res = join_or_err(secondary_fut.await, "hedge task join error");
            if s_res.ok {
                mark_hedged(s_res)
            } else {
                p_res
            }
        }
        s_join = &mut secondary_fut => {
            let s_res = join_or_err(s_join, "hedge task join error");
            if s_res.ok {
                c1.cancel();
                return mark_hedged(s_res);
            }
            let p_res = join_or_err(primary_fut.await, "primary task join error");
            if p_res.ok {
                mark_hedged(p_res)
            } else {
                s_res
            }
        }
    }
}

fn join_or_err(
    res: Result<RestCallResult, tokio::task::JoinError>,
    prefix: &str,
) -> RestCallResult {
    match res {
        Ok(r) => r,
        Err(e) => RestCallResult {
            ok: false,
            reason: Some(format!("{prefix}: {e}")),
            ..Default::default()
        },
    }
}

fn mark_hedged(mut res: RestCallResult) -> RestCallResult {
    res.hedged = true;
    res
}
