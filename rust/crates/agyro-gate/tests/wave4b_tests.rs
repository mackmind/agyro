#![allow(
    clippy::expect_used,
    reason = "integration test helpers fail fast on setup errors"
)]

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use agyro_core::config::{RouteConfig, RouterConfig, TierConfig};
use agyro_gate::{
    build_review_prompt, clear_diff_review_cache, parse_review_response,
    pick_distinct_family_candidates, run_diff_review, run_worktree_tournament,
    BuildReviewPromptOptions, CandidateRunOutput, DiffReviewOptions, JudgeVerdict, ReviewMode,
    TournamentOptions, ADVERSARIAL_SYSTEM_RULES, BUGBOT_SYSTEM_RULES,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn make_temp_git_repo(prefix: &str) -> tempfile::TempDir {
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir()
        .expect("tempdir");
    let run = |args: &[&str]| {
        let mut cmd = Command::new("git");
        cmd.args(args).current_dir(dir.path());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let status = cmd.status().expect("git status");
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    std::fs::write(dir.path().join("a.js"), "export const a = 1;\n").expect("write a.js");
    run(&["add", "."]);
    run(&["commit", "-m", "init"]);
    dir
}

fn git_worktree_count(repo: &Path) -> usize {
    let mut cmd = Command::new("git");
    cmd.args(["worktree", "list", "--porcelain"])
        .current_dir(repo);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().expect("git worktree list");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.starts_with("worktree "))
        .count()
}

fn route(id: &str, family: &str, model: &str, base_url: &str, api_key_env: &str) -> RouteConfig {
    RouteConfig {
        id: id.to_string(),
        enabled: Some(true),
        route_type: "openai_chat".to_string(),
        family: Some(family.to_string()),
        base_url: Some(base_url.to_string()),
        api_key_env: Some(api_key_env.to_string()),
        model: model.to_string(),
        disable_stream: Some(true),
        ..Default::default()
    }
}

fn encode_chunked(body: &str) -> Vec<u8> {
    format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len()).into_bytes()
}

async fn read_http_request_body(sock: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = sock.read(&mut tmp).await.expect("read req");
        assert!(n > 0, "eof before headers");
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let headers = String::from_utf8_lossy(&buf[..header_end]);
    let content_len = headers
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() - header_end < content_len {
        let n = sock.read(&mut tmp).await.expect("read body");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    String::from_utf8_lossy(&buf[header_end..]).into_owned()
}

async fn spawn_mock_reviewer_server() -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_cl = Arc::clone(&hits);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let hits_req = Arc::clone(&hits_cl);
            tokio::spawn(async move {
                let body = read_http_request_body(&mut sock).await;
                hits_req.fetch_add(1, Ordering::SeqCst);
                let parsed: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                let model = parsed
                    .get("model")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let content = if model == "m-alpha" {
                    "## Blocking\n- `a.js:1` — alpha race -> fix lock\n- `shared.js:5` — duplicate issue -> guard"
                } else {
                    "## Blocking\n- `b.js:2` — beta null deref -> guard null\n- `shared.js:5` — duplicate issue -> guard"
                };
                let json = serde_json::json!({
                    "choices": [{ "message": { "content": content } }],
                    "usage": { "prompt_tokens": 12, "completion_tokens": 18 }
                })
                .to_string();
                let resp_head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(resp_head.as_bytes()).await;
                let _ = sock.write_all(&encode_chunked(&json)).await;
                let _ = sock.flush().await;
            });
        }
    });
    (format!("http://127.0.0.1:{}/v1", addr.port()), hits, handle)
}

#[test]
fn build_review_prompt_supports_modes_and_memory_candidates() {
    let mems = vec![
        "use strict mode".to_string(),
        "never mutate cache".to_string(),
    ];
    let std_prompt = build_review_prompt(&BuildReviewPromptOptions {
        diff: "+const x = 1;",
        intent: "Add constant",
        memory_candidates: &mems,
        review_mode: ReviewMode::Standard,
        custom_system_rules: None,
    });
    assert!(std_prompt.starts_with(BUGBOT_SYSTEM_RULES));
    assert!(std_prompt.contains("Task / Spec Intent:\nAdd constant"));
    assert!(std_prompt.contains("## Memory Verdict"));
    assert!(std_prompt.contains("1. use strict mode"));
    assert!(std_prompt.contains("2. never mutate cache"));

    let adv_prompt = build_review_prompt(&BuildReviewPromptOptions {
        diff: "+const y = 2;",
        intent: "",
        memory_candidates: &[],
        review_mode: ReviewMode::Adversarial,
        custom_system_rules: None,
    });
    assert!(adv_prompt.starts_with(ADVERSARIAL_SYSTEM_RULES));
    assert!(!adv_prompt.contains("Memory Verdict"));

    let custom_prompt = build_review_prompt(&BuildReviewPromptOptions {
        diff: "+z",
        intent: "",
        memory_candidates: &[],
        review_mode: ReviewMode::Standard,
        custom_system_rules: Some("CUSTOM JUDGE"),
    });
    assert!(custom_prompt.starts_with("CUSTOM JUDGE"));
}

#[test]
fn parse_review_response_handles_inline_banner_and_memory_verdict() {
    let raw = "Connector warning: sandboxed## Blocking\n- `foo.rs:10` — off by one -> use <\n## Should-fix\n* `bar.rs:2` — missing check\n## Nit\n• tidy comment\n## Memory Verdict\n1: APPROVE\n2: REJECT (transient detail)";
    let mems = vec![
        "durable invariant".to_string(),
        "temporary debug note".to_string(),
    ];
    let parsed = parse_review_response(raw, &mems);
    assert!(!parsed.no_issues);
    assert_eq!(parsed.blocking, vec!["`foo.rs:10` — off by one -> use <"]);
    assert_eq!(parsed.should_fix, vec!["`bar.rs:2` — missing check"]);
    assert_eq!(parsed.nits, vec!["tidy comment"]);
    assert_eq!(parsed.memory_approved, vec!["durable invariant"]);
    assert_eq!(parsed.memory_rejected, vec!["temporary debug note"]);
    assert!(!parsed.review_body.contains("Memory Verdict"));

    let clean = parse_review_response("NO_ISSUES", &[]);
    assert!(clean.no_issues);
    assert!(clean.blocking.is_empty());
    assert!(clean.should_fix.is_empty());
    assert!(clean.nits.is_empty());
}

#[test]
fn pick_distinct_family_candidates_dedups_and_clamps() {
    let routes = vec![
        route("ds-1", "deepseek", "m1", "http://x", "K"),
        route("ds-2", "deepseek", "m2", "http://x", "K"),
        route("meta-1", "meta", "m3", "http://x", "K"),
        route("glm-1", "glm", "m4", "http://x", "K"),
        route("qwen-1", "qwen", "m5", "http://x", "K"),
    ];
    assert_eq!(pick_distinct_family_candidates(&routes, 0).len(), 1);
    let two = pick_distinct_family_candidates(&routes, 2);
    assert_eq!(
        two.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["ds-1", "meta-1"]
    );
    let max_three = pick_distinct_family_candidates(&routes, 9);
    assert_eq!(
        max_three.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["ds-1", "meta-1", "glm-1"]
    );
}

#[tokio::test]
async fn diff_review_skips_empty_and_blocks_secrets_before_network() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = RouterConfig::default();

    let empty = run_diff_review(DiffReviewOptions {
        diff_text: Some("   \n  "),
        ..DiffReviewOptions::new(&cfg, tmp.path())
    })
    .await;
    assert!(empty.ok);
    assert!(empty.skipped);

    let (base_url, hits, srv) = spawn_mock_reviewer_server().await;
    let mut cfg_with_route = RouterConfig::default();
    cfg_with_route.cascade.push(route(
        "r-sec",
        "meta",
        "m-alpha",
        &base_url,
        "AGYRO_GATE_TEST_MISSING_ENV_FOR_SECRET",
    ));
    cfg_with_route.tiers.insert(
        "reviewer".to_string(),
        TierConfig {
            routes: vec!["r-sec".to_string()],
            fallback_tier: None,
            ..Default::default()
        },
    );
    let secret_diff = "+const api_key = \"sk-proj-1234567890abcdef1234567890abcdef\";\n";
    let blocked = run_diff_review(DiffReviewOptions {
        diff_text: Some(secret_diff),
        check_keys: false,
        use_cache: false,
        ..DiffReviewOptions::new(&cfg_with_route, tmp.path())
    })
    .await;
    assert!(!blocked.ok);
    assert!(blocked.secret_blocked);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "must never call network on secret failure"
    );
    srv.abort();
}

#[tokio::test]
async fn diff_review_adversarial_merges_two_distinct_families_and_caches() {
    clear_diff_review_cache();
    let env_name = "AGYRO_GATE_WAVE4B_ADV_KEY";
    std::env::set_var(env_name, "dummy-adv-key-12345678");
    let (base_url, hits, srv) = spawn_mock_reviewer_server().await;
    let tmp = tempfile::tempdir().expect("tempdir");

    let mut cfg = RouterConfig::default();
    cfg.cascade
        .push(route("r-alpha", "meta", "m-alpha", &base_url, env_name));
    cfg.cascade.push(route(
        "r-alpha-dup",
        "meta",
        "m-alpha-2",
        &base_url,
        env_name,
    ));
    cfg.cascade
        .push(route("r-beta", "deepseek", "m-beta", &base_url, env_name));
    cfg.tiers.insert(
        "reviewer".to_string(),
        TierConfig {
            routes: vec![
                "r-alpha".to_string(),
                "r-alpha-dup".to_string(),
                "r-beta".to_string(),
            ],
            fallback_tier: None,
            ..Default::default()
        },
    );

    let usage_calls = Arc::new(AtomicUsize::new(0));
    let usage_cb = {
        let counter = Arc::clone(&usage_calls);
        Arc::new(move |_ev| {
            counter.fetch_add(1, Ordering::SeqCst);
        })
    };

    let diff = "diff --git a/a.js b/a.js\n+export const z = 42;\n";
    let res = run_diff_review(DiffReviewOptions {
        diff_text: Some(diff),
        exclude_family: Some("gemini"),
        review_mode: ReviewMode::Adversarial,
        on_usage: Some(usage_cb),
        use_cache: true,
        ..DiffReviewOptions::new(&cfg, tmp.path())
    })
    .await;

    assert!(res.ok, "reason={:?}", res.reason);
    assert_eq!(res.review_mode.as_deref(), Some("adversarial"));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "must call exactly 2 distinct families"
    );
    assert_eq!(usage_calls.load(Ordering::SeqCst), 2);
    // 3 unique findings (shared.js:5 deduplicated across alpha and beta)
    assert_eq!(res.blocking.len(), 3, "blocking={:?}", res.blocking);
    assert!(res.blocking.iter().any(|b| b.contains("[meta/r-alpha]")));
    assert!(res.blocking.iter().any(|b| b.contains("[deepseek/r-beta]")));

    let cached = run_diff_review(DiffReviewOptions {
        diff_text: Some(diff),
        exclude_family: Some("gemini"),
        review_mode: ReviewMode::Adversarial,
        use_cache: true,
        ..DiffReviewOptions::new(&cfg, tmp.path())
    })
    .await;
    assert!(cached.ok);
    assert!(cached.cached);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "cache hit must skip network"
    );

    srv.abort();
    std::env::remove_var(env_name);
}

#[tokio::test]
async fn tournament_runs_two_passing_candidates_judge_picks_b_and_cleans_worktrees() {
    let repo = make_temp_git_repo("agyro-tourn-4b-");
    let cfg = RouterConfig::default();
    let routes = vec![
        route("cand-a", "deepseek", "m1", "http://127.0.0.1:9", "K"),
        route("cand-b", "meta", "m2", "http://127.0.0.1:9", "K"),
    ];

    let runner = Arc::new(|input: agyro_gate::CandidateRunInput| {
        Box::pin(async move {
            let file_name = if input.route.id == "cand-a" {
                "from_a.mjs"
            } else {
                "from_b.mjs"
            };
            let body = format!("export const winner = '{}';\n", input.route.id);
            tokio::fs::write(input.worktree_dir.join(file_name), body)
                .await
                .expect("write candidate file");
            CandidateRunOutput {
                ok: true,
                text: format!("completed {}", input.route.id),
                error: None,
            }
        }) as agyro_gate::CandidateFuture
    });

    let judge = Arc::new(|input: agyro_gate::JudgeInput| {
        Box::pin(async move {
            assert_eq!(input.a.route.id, "cand-a");
            assert_eq!(input.b.route.id, "cand-b");
            JudgeVerdict {
                pick: "B".to_string(),
                reason: "B is cleaner".to_string(),
            }
        }) as agyro_gate::JudgeFuture
    });

    let res = run_worktree_tournament(TournamentOptions {
        max_candidates: 2,
        intent: "pick cleaner implementation",
        apply_winner: true,
        judge_override: Some(judge),
        ..TournamentOptions::new(&cfg, repo.path(), &routes, runner)
    })
    .await;

    assert!(
        res.ok,
        "reason={:?}, apply_reason={:?}",
        res.reason, res.apply_reason
    );
    assert!(res.applied);
    assert_eq!(
        res.winner.as_ref().map(|w| w.route.id.as_str()),
        Some("cand-b")
    );
    assert_eq!(res.judge_note, "B is cleaner");
    assert!(repo.path().join("from_b.mjs").exists());
    assert!(!repo.path().join("from_a.mjs").exists());
    assert_eq!(
        git_worktree_count(repo.path()),
        1,
        "all temporary worktrees must be removed"
    );
}

#[tokio::test]
async fn tournament_picks_sole_w1_passing_candidate() {
    let repo = make_temp_git_repo("agyro-tourn-sole-");
    let cfg = RouterConfig::default();
    let routes = vec![
        route("bad-ds", "deepseek", "m1", "http://127.0.0.1:9", "K"),
        route("good-meta", "meta", "m2", "http://127.0.0.1:9", "K"),
    ];

    let runner = Arc::new(|input: agyro_gate::CandidateRunInput| {
        Box::pin(async move {
            if input.route.id == "bad-ds" {
                tokio::fs::write(input.worktree_dir.join("broken.mjs"), "export const = ;\n")
                    .await
                    .expect("write broken");
            } else {
                tokio::fs::write(
                    input.worktree_dir.join("fixed.mjs"),
                    "export const ok = true;\n",
                )
                .await
                .expect("write fixed");
            }
            CandidateRunOutput {
                ok: true,
                text: input.route.id,
                error: None,
            }
        }) as agyro_gate::CandidateFuture
    });

    let res = run_worktree_tournament(TournamentOptions {
        max_candidates: 2,
        apply_winner: true,
        ..TournamentOptions::new(&cfg, repo.path(), &routes, runner)
    })
    .await;

    assert!(res.ok, "reason={:?}", res.reason);
    assert_eq!(
        res.winner.as_ref().map(|w| w.route.id.as_str()),
        Some("good-meta")
    );
    assert_eq!(res.judge_note, "sole W1-passing candidate");
    assert!(repo.path().join("fixed.mjs").exists());
    assert!(!repo.path().join("broken.mjs").exists());
    assert_eq!(git_worktree_count(repo.path()), 1);
}
