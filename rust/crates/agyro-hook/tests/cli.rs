use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::Result;
use serde_json::{json, Value};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agyro-hook")
}

fn configure_hidden(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

fn run_bin(args: &[&str], stdin_text: &str, envs: &[(&str, &str)]) -> Result<std::process::Output> {
    let mut cmd = Command::new(bin_path());
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    configure_hidden(&mut cmd);
    let mut child = cmd.spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(stdin_text.as_bytes());
    }
    Ok(child.wait_with_output()?)
}

fn run_safety(tool: &str, args: Value, readonly_dir: &str) -> Result<Value> {
    let payload = json!({ "toolCall": { "name": tool, "args": args } }).to_string();
    let out = run_bin(&[], &payload, &[("SAFETY_READONLY_DIRS", readonly_dir)])?;
    assert_eq!(out.status.code(), Some(0));
    assert!(
        out.stderr.is_empty(),
        "expected empty stderr, got: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

#[test]
fn safety_guard_full_matrix_1_to_18() -> Result<()> {
    let dir = if cfg!(windows) {
        r"C:\agyro-protected"
    } else {
        "/agyro-protected"
    };
    let sep = if cfg!(windows) { "\\" } else { "/" };
    let join = |a: &str, b: &str| format!("{a}{sep}{b}");
    let home = if cfg!(windows) {
        std::env::var("USERPROFILE").unwrap_or_else(|_| r"C:\Users\test".into())
    } else {
        std::env::var("HOME").unwrap_or_else(|_| "/home/test".into())
    };

    let cases = vec![
        (
            "1",
            "write_file",
            json!({ "Path": join(dir, "note.md") }),
            "deny",
        ),
        (
            "2",
            "edit_file",
            json!({ "path": join(dir, "config.json") }),
            "deny",
        ),
        (
            "3",
            "run_command",
            json!({ "CommandLine": format!("Get-Content {}", join(dir, "x.txt")) }),
            "allow",
        ),
        (
            "4",
            "run_command",
            json!({ "CommandLine": format!("echo x > {}", join(dir, "x.txt")) }),
            "deny",
        ),
        (
            "4b",
            "run_command",
            json!({ "CommandLine": format!("Remove-Item {}", join(dir, "x.txt")) }),
            "deny",
        ),
        (
            "5",
            "write_file",
            json!({ "Path": r"C:\projects\demo\x.js" }),
            "allow",
        ),
        (
            "6",
            "write_file",
            json!({ "Path": r"C:\proj\.env" }),
            "force_ask",
        ),
        (
            "7",
            "write_file",
            json!({ "Path": r"C:\proj\.env.example" }),
            "allow",
        ),
        (
            "8",
            "write_file",
            json!({ "Path": format!("{home}{sep}.ssh{sep}id_ed25519") }),
            "force_ask",
        ),
        (
            "9",
            "run_command",
            json!({ "CommandLine": "git push --force origin main" }),
            "force_ask",
        ),
        (
            "10",
            "run_command",
            json!({ "CommandLine": "git status" }),
            "allow",
        ),
        (
            "11",
            "run_command",
            json!({ "CommandLine": "rm -rf /" }),
            "deny",
        ),
        (
            "12",
            "write_file",
            json!({ "Path": r"C:\AppData\Roaming\Antigravity\mcp_oauth_tokens.json" }),
            "deny",
        ),
        (
            "13",
            "run_command",
            json!({ "CommandLine": "Remove-Item -Recurse -Force node_modules" }),
            "allow",
        ),
        (
            "14",
            "run_command",
            json!({ "CommandLine": r"Remove-Item -Recurse -Force C:\important" }),
            "force_ask",
        ),
        (
            "17",
            "read_file",
            json!({ "Path": join(dir, "x.txt") }),
            "allow",
        ),
    ];

    for (id, tool, args, expected) in cases {
        let parsed = run_safety(tool, args, dir)?;
        assert_eq!(parsed["decision"], expected, "case {id}: {parsed:?}");
        if expected != "allow" {
            assert!(parsed["reason"].is_string(), "case {id}: missing reason");
        }
    }

    // Explicit subcommand matches default behavior
    let deny_payload = json!({
        "toolCall": { "name": "write_file", "args": { "Path": join(dir, "note.md") } }
    })
    .to_string();
    let sub = run_bin(
        &["safety-guard"],
        &deny_payload,
        &[("SAFETY_READONLY_DIRS", dir)],
    )?;
    assert_eq!(sub.status.code(), Some(0));
    let sub_val: Value = serde_json::from_slice(&sub.stdout)?;
    assert_eq!(sub_val["decision"], "deny");

    // Case 15 & 16: malformed and empty stdin -> fail-open allow
    for bad in ["{ this is not json", ""] {
        let out = run_bin(&[], bad, &[("SAFETY_READONLY_DIRS", dir)])?;
        assert_eq!(out.status.code(), Some(0));
        let parsed: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(parsed["decision"], "allow");
    }

    // Case 18: readonly dir unprotected when SAFETY_READONLY_DIRS is empty
    let unprotected = run_safety("write_file", json!({ "Path": join(dir, "note.md") }), "")?;
    assert_eq!(unprotected["decision"], "allow");
    Ok(())
}

#[test]
fn mnemon_subcommand_events() -> Result<()> {
    let pre = run_bin(
        &["mnemon"],
        r#"{"hookEventName":"PreInvocation","invocationNum":1}"#,
        &[],
    )?;
    assert_eq!(pre.status.code(), Some(0));
    let pre_val: Value = serde_json::from_slice(&pre.stdout)?;
    assert!(pre_val["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .is_some_and(|s| s.contains("[mnemon/mem0]")));

    let pre2 = run_bin(
        &["mnemon"],
        r#"{"hookEventName":"PreInvocation","invocationNum":2}"#,
        &[],
    )?;
    assert_eq!(pre2.status.code(), Some(0));
    let pre2_val: Value = serde_json::from_slice(&pre2.stdout)?;
    assert_eq!(pre2_val, json!({}));

    let stop = run_bin(&["mnemon"], r#"{"hookEventName":"Stop"}"#, &[])?;
    assert_eq!(stop.status.code(), Some(0));
    let stop_val: Value = serde_json::from_slice(&stop.stdout)?;
    assert_eq!(stop_val, json!({ "decision": "allow" }));

    let start = run_bin(
        &["mnemon"],
        r#"{"hookEventName":"SessionStart"}"#,
        &[("MNEMON_BIN", "nonexistent_mnemon_binary_xyz")],
    )?;
    assert_eq!(start.status.code(), Some(0));
    let start_val: Value = serde_json::from_slice(&start.stdout)?;
    assert!(
        start_val["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .is_some_and(|s| s.contains("[mnemon] Memory active"))
    );
    Ok(())
}
