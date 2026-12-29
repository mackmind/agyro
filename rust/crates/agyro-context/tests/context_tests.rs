use std::fs;

use agyro_context::{
    apply_patch_blocks, build_acp_file_context, build_one_hop_symbol_block, compact_text,
    compress_handoff_context, extract_outline, has_large_context_files, normalize_context_mode,
    pack_rest_files, parse_patch_blocks, slice_around_symbols, tier_file_budget,
    AcpFileContextOptions, ApplyPatchOptions, CompressHandoffOptions, ContextMode,
    ExtractOutlineOptions, HandoffAttempt, HandoffContext, OneHopSymbolOptions, PackRestOptions,
    PatchBlock, CONTEXT_MODES, REST_PATCH_INSTRUCTIONS,
};
use tempfile::TempDir;

fn make_large_js(fn_count: usize) -> String {
    let mut parts = vec![
        "import fs from \"node:fs\";".to_string(),
        "import path from \"node:path\";".to_string(),
        String::new(),
    ];
    for i in 0..fn_count {
        parts.push(format!("export function computeMetric_{i}(input) {{"));
        for j in 0..18 {
            parts.push(format!(
                "  const step_{j} = String(input || '').trim() + '_{i}_{j}';"
            ));
        }
        parts.push("  return step_0.length;".to_string());
        parts.push("}".to_string());
        parts.push(String::new());
    }
    parts.join("\n")
}

fn make_large_py(fn_count: usize) -> String {
    let mut parts = vec![
        "import os".to_string(),
        "import sys".to_string(),
        String::new(),
    ];
    for i in 0..fn_count {
        parts.push(format!("class Processor{i}:"));
        parts.push(format!("    def run_task_{i}(self, value):"));
        for j in 0..8 {
            parts.push(format!("        tmp_{j} = f\"{{value}}-{i}-{j}\""));
        }
        parts.push("        return tmp_0".to_string());
        parts.push(String::new());
    }
    parts.join("\n")
}

fn make_large_rs(fn_count: usize) -> String {
    let mut parts = vec![
        "use std::fs;".to_string(),
        "use std::path::Path;".to_string(),
        String::new(),
    ];
    for i in 0..fn_count {
        parts.push(format!("pub struct Item{i} {{ pub id: usize }}"));
        parts.push(format!("pub fn handle_item_{i}(id: usize) -> usize {{"));
        for j in 0..8 {
            parts.push(format!("    let v{j} = id + {i} + {j};"));
        }
        parts.push("    v0".to_string());
        parts.push("}".to_string());
        parts.push(String::new());
    }
    parts.join("\n")
}

fn make_large_go(fn_count: usize) -> String {
    let mut parts = vec![
        "package worker".to_string(),
        String::new(),
        "import \"fmt\"".to_string(),
        String::new(),
    ];
    for i in 0..fn_count {
        parts.push(format!("type Job{i} struct {{ ID int }}"));
        parts.push(format!("func RunJob{i}(j Job{i}) string {{"));
        for j in 0..8 {
            parts.push(format!(
                "\ts{j} := fmt.Sprintf(\"%d-%d-%d\", j.ID, {i}, {j})"
            ));
        }
        parts.push("\treturn s0".to_string());
        parts.push("}".to_string());
        parts.push(String::new());
    }
    parts.join("\n")
}

fn make_large_md() -> String {
    let mut parts = Vec::new();
    for i in 0..20 {
        parts.push(format!("## Section {i}"));
        for j in 0..10 {
            parts.push(format!(
                "This is paragraph {j} under section {i} with enough prose to exceed the small-file threshold cleanly."
            ));
        }
        parts.push(String::new());
    }
    parts.join("\n")
}

#[test]
fn context_pack_normalize_mode_and_budgets() {
    assert_eq!(
        CONTEXT_MODES,
        &["auto", "full", "compact", "outline", "off"]
    );
    assert_eq!(
        normalize_context_mode(Some("outline"), ContextMode::Auto),
        ContextMode::Outline
    );
    assert_eq!(
        normalize_context_mode(Some("FULL"), ContextMode::Auto),
        ContextMode::Full
    );
    assert_eq!(
        normalize_context_mode(Some("bogus"), ContextMode::Auto),
        ContextMode::Auto
    );
    assert_eq!(
        normalize_context_mode(None, ContextMode::Compact),
        ContextMode::Compact
    );

    assert_eq!(tier_file_budget("routine").threshold_chars, 16_000);
    assert_eq!(tier_file_budget("routine").target_chars, 32_000);
    assert_eq!(tier_file_budget("coder").threshold_chars, 24_000);
    assert_eq!(tier_file_budget("coder").target_chars, 80_000);
    assert_eq!(tier_file_budget("multimodal").target_chars, 64_000);
    assert_eq!(tier_file_budget("advanced").threshold_chars, 36_000);
    assert_eq!(tier_file_budget("advanced").target_chars, 160_000);
    assert_eq!(tier_file_budget("reviewer").threshold_chars, usize::MAX);
    assert_eq!(tier_file_budget("reviewer").target_chars, usize::MAX);
    assert_eq!(tier_file_budget("unknown").target_chars, 80_000);
}

#[test]
fn context_pack_compact_text_strips_base64_and_preserves_eol() {
    let b64 = "A".repeat(400);
    let long_min = "x".repeat(2500);
    let input = [
        "const a = 1;   ",
        "",
        "",
        "",
        "",
        &format!("const img = \"data:image/png;base64,{b64}\";"),
        &long_min,
        "const b = 2;",
    ]
    .join("\n");

    let out = compact_text(&input);
    assert!(out.contains("const a = 1;\n\nconst img ="));
    assert!(out.contains("data:image/png;base64,[base64 omitted: 400 chars]"));
    assert!(out.contains("... [line truncated: 2500 chars]"));
    assert!(out.contains("const b = 2;"));
    assert!(out.len() < input.len() / 5);

    // Normal code untouched
    let normal = "export function add(a, b) {\n  return a + b;\n}\n";
    assert_eq!(compact_text(normal), normal);

    // CRLF preserved
    let crlf_input = "line1   \r\n\r\n\r\n\r\nline2\r\n";
    assert_eq!(compact_text(crlf_input), "line1\r\n\r\nline2\r\n");

    // Short base64 (< 200 chars) preserved
    let short_b64 = format!("data:image/png;base64,{}", "A".repeat(100));
    assert_eq!(compact_text(&short_b64), short_b64);

    // UTF-8 multi-byte long line safe
    let utf8_long = "ż".repeat(2100);
    let utf8_out = compact_text(&utf8_long);
    assert!(utf8_out.contains("... [line truncated: 2100 chars]"));
}

#[test]
fn context_pack_extract_outline_covers_languages_and_fallback() {
    let opts = ExtractOutlineOptions::default();

    let small = "export function tiny() { return 1; }\n";
    let small_out = extract_outline(small, "tiny.mjs", &opts);
    assert!(!small_out.outlined);
    assert_eq!(small_out.text, small);

    let js_src = make_large_js(30);
    let js_out = extract_outline(&js_src, "big.mjs", &opts);
    assert!(js_out.outlined);
    assert!(js_out.text.contains("[outline: big.mjs"));
    assert!(js_out.text.contains("export function computeMetric_0"));
    assert!(js_out.text.len() < (js_src.len() * 35) / 100);

    let py_out = extract_outline(&make_large_py(15), "worker.py", &opts);
    assert!(py_out.outlined);
    assert!(py_out.text.contains("class Processor0"));
    assert!(py_out.text.contains("def run_task_0"));

    let rs_out = extract_outline(&make_large_rs(15), "lib.rs", &opts);
    assert!(rs_out.outlined);
    assert!(rs_out.text.contains("pub struct Item0"));
    assert!(rs_out.text.contains("pub fn handle_item_0"));

    let go_out = extract_outline(&make_large_go(15), "worker.go", &opts);
    assert!(go_out.outlined);
    assert!(go_out.text.contains("type Job0 struct"));
    assert!(go_out.text.contains("func RunJob0"));

    let md_out = extract_outline(&make_large_md(), "README.md", &opts);
    assert!(md_out.outlined);
    assert!(md_out.text.contains("## Section 0"));

    // JSON
    let json_lines: Vec<String> = (0..120)
        .map(|i| {
            format!(
                "  \"key_{i}\": {{ \"value\": {i}, \"text\": \"{}\" }},",
                "x".repeat(40)
            )
        })
        .collect();
    let json_src = format!("{{\n{}\n}}", json_lines.join("\n"));
    let json_out = extract_outline(&json_src, "config.json", &opts);
    assert!(json_out.outlined);
    assert!(json_out.text.contains("\"key_0\":"));

    // TOML
    let toml_src: String = (0..80)
        .map(|i| format!("[section_{i}]\nkey = \"{}\"\n\n", "x".repeat(40)))
        .collect();
    let toml_out = extract_outline(&toml_src, "Cargo.toml", &opts);
    assert!(toml_out.outlined);
    assert!(toml_out.text.contains("[section_0]"));

    // YAML
    let yaml_src: String = (0..80)
        .map(|i| format!("service_{i}:\n  image: \"{}\"\n", "y".repeat(40)))
        .collect();
    let yaml_out = extract_outline(&yaml_src, "docker.yml", &opts);
    assert!(yaml_out.outlined);
    assert!(yaml_out.text.contains("service_0:"));

    // PowerShell
    let ps_src: String = (0..30)
        .map(|i| {
            format!(
                "Function Invoke-Step{i} {{\n  param([string]$Input)\n  Write-Output \"{}\"\n}}\n",
                "p".repeat(60)
            )
        })
        .collect();
    let ps_out = extract_outline(&ps_src, "script.ps1", &opts);
    assert!(ps_out.outlined);
    assert!(ps_out.text.contains("Function Invoke-Step0"));

    // Shell
    let sh_src: String = (0..30)
        .map(|i| {
            format!(
                "step_{i}() {{\n  echo \"{}\"\n  return 0\n}}\n",
                "s".repeat(60)
            )
        })
        .collect();
    let sh_out = extract_outline(&sh_src, "run.sh", &opts);
    assert!(sh_out.outlined);
    assert!(sh_out.text.contains("step_0() {"));

    // C# / Java / C++
    let cs_src: String = (0..25)
        .map(|i| {
            format!(
                "public class Service{i} {{\n  public string Run() {{ return \"{}\"; }}\n}}\n",
                "c".repeat(60)
            )
        })
        .collect();
    let cs_out = extract_outline(&cs_src, "App.cs", &opts);
    assert!(cs_out.outlined);
    assert!(cs_out.text.contains("public class Service0"));

    let cpp_src: String = (0..25)
        .map(|i| {
            format!(
                "struct Node{i} {{\n  int val;\n}};\nint compute_{i}(int x) {{\n  int acc = x + {i};\n  acc += {};\n  return acc;\n}}\n",
                "1 + 1; /* filler */ ".len()
            )
        })
        .collect();
    // Ensure it exceeds small_file_chars (2500) so outlining kicks in
    let cpp_src = format!("{cpp_src}\n// {}", "padding ".repeat(200));
    let cpp_out = extract_outline(&cpp_src, "main.cpp", &opts);
    assert!(cpp_out.outlined);
    assert!(cpp_out.text.contains("struct Node0"));

    // Head/tail fallback for unknown extension
    let plain_lines: String = (0..200)
        .map(|i| format!("log line {i}: payload={}", "z".repeat(30)))
        .collect::<Vec<_>>()
        .join("\n");
    let fallback_out = extract_outline(&plain_lines, "dump.log", &opts);
    assert!(fallback_out.outlined);
    assert!(fallback_out.text.contains("head/tail excerpt"));
    assert!(fallback_out.text.contains("lines omitted"));
    assert!(fallback_out.text.contains("log line 0:"));
    assert!(fallback_out.text.contains("log line 199:"));
}

#[test]
fn context_pack_pack_rest_files_modes_and_force_tight() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("small.mjs"), "export const small = 42;\n").unwrap();
    fs::write(tmp.path().join("big.mjs"), make_large_js(45)).unwrap();
    fs::write(tmp.path().join("huge.mjs"), make_large_js(90)).unwrap();

    // Under threshold -> verbatim
    let f1 = vec!["small.mjs".to_string()];
    let mut o1 = PackRestOptions::new(&f1, tmp.path());
    o1.mode = ContextMode::Auto;
    o1.tier = "coder";
    let under = pack_rest_files(&o1);
    assert_eq!(under.stats.files_full, 1);
    assert_eq!(under.stats.files_outlined, 0);
    assert_eq!(under.stats.saved_chars, 0);
    assert!(under.text.contains("export const small = 42;"));
    assert!(!under.text.contains("[context-pack:"));

    // Over threshold in auto/routine -> large files outlined, small file full
    let f_all = vec![
        "small.mjs".to_string(),
        "big.mjs".to_string(),
        "huge.mjs".to_string(),
    ];
    let mut o2 = PackRestOptions::new(&f_all, tmp.path());
    o2.mode = ContextMode::Auto;
    o2.tier = "routine";
    let over = pack_rest_files(&o2);
    assert_eq!(over.stats.files_full, 1);
    assert!(over.stats.files_outlined >= 1);
    assert!(
        over.stats.saved_pct > 60,
        "expected >60% reduction, got {}%",
        over.stats.saved_pct
    );
    assert!(over.text.contains("export const small = 42;"));
    assert!(over.text.contains("big.mjs"));
    assert!(over.text.contains("huge.mjs"));
    assert!(!over.text.contains("omitted: size cap reached"));
    assert!(over.text.contains("[context-pack: mode=auto"));

    // Reviewer tier in auto -> verbatim under max_file_chars
    let f_two = vec!["small.mjs".to_string(), "big.mjs".to_string()];
    let mut o3 = PackRestOptions::new(&f_two, tmp.path());
    o3.mode = ContextMode::Auto;
    o3.tier = "reviewer";
    o3.max_file_chars = 400_000;
    let rev = pack_rest_files(&o3);
    assert_eq!(rev.stats.files_outlined, 0);
    assert_eq!(rev.stats.files_full, 2);

    // full and off -> verbatim
    let f_big = vec!["big.mjs".to_string()];
    let mut o_full = PackRestOptions::new(&f_big, tmp.path());
    o_full.mode = ContextMode::Full;
    o_full.tier = "routine";
    let full = pack_rest_files(&o_full);
    assert_eq!(full.stats.files_outlined, 0);
    assert_eq!(full.stats.packed_chars, full.stats.raw_chars);

    let mut o_off = PackRestOptions::new(&f_big, tmp.path());
    o_off.mode = ContextMode::Off;
    o_off.tier = "routine";
    let off = pack_rest_files(&o_off);
    assert_eq!(off.stats.files_outlined, 0);
    assert_eq!(off.stats.packed_chars, off.stats.raw_chars);

    // force_tight shrinks aggressively even on advanced
    let mut o_tight = PackRestOptions::new(&f_all, tmp.path());
    o_tight.mode = ContextMode::Auto;
    o_tight.tier = "advanced";
    o_tight.force_tight = true;
    let tight = pack_rest_files(&o_tight);
    assert!(tight.stats.force_tight);
    assert!(tight.text.contains("mode=auto/tight"));
    assert!(tight.stats.packed_chars < (tight.stats.raw_chars * 3) / 10);
}

#[test]
fn context_pack_build_acp_file_context() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("tiny.mjs"), "export const a = 1;\n").unwrap();
    fs::write(tmp.path().join("large.mjs"), make_large_js(45)).unwrap();

    let f_tiny = vec!["tiny.mjs".to_string()];
    let mut o_small = AcpFileContextOptions::new(&f_tiny, tmp.path());
    o_small.engine_name = "commandcode";
    let small_res = build_acp_file_context(&o_small);
    assert_eq!(small_res.stats.outlined_files, 0);
    assert!(small_res.text.contains("- tiny.mjs (2 lines,"));
    assert!(!small_res.text.contains("[Context hint:"));

    let f_both = vec!["tiny.mjs".to_string(), "large.mjs".to_string()];
    let mut o_large = AcpFileContextOptions::new(&f_both, tmp.path());
    o_large.engine_name = "commandcode";
    let large_res = build_acp_file_context(&o_large);
    assert_eq!(large_res.stats.outlined_files, 1);
    assert!(large_res.text.contains("[outline: large.mjs"));
    assert!(large_res.text.contains("[Context hint:"));
    assert!(large_res.stats.packed_chars <= 4500);

    let f_large = vec!["large.mjs".to_string()];
    let mut o_dirac = AcpFileContextOptions::new(&f_large, tmp.path());
    o_dirac.engine_name = "dirac";
    let dirac_res = build_acp_file_context(&o_dirac);
    assert_eq!(dirac_res.stats.outlined_files, 1);
    assert!(dirac_res.stats.packed_chars <= 2500);

    let mut o_off = AcpFileContextOptions::new(&f_large, tmp.path());
    o_off.mode = ContextMode::Off;
    let off_res = build_acp_file_context(&o_off);
    assert_eq!(off_res.stats.outlined_files, 0);
    assert_eq!(
        off_res.text,
        format!(
            "\n\nRelevant files (relative to {}):\n- large.mjs",
            tmp.path().display()
        )
    );

    let mut o_full = AcpFileContextOptions::new(&f_large, tmp.path());
    o_full.mode = ContextMode::Full;
    let full_res = build_acp_file_context(&o_full);
    assert_eq!(full_res.stats.outlined_files, 0);
    assert_eq!(full_res.text, off_res.text);
}

#[test]
fn context_pack_compress_handoff_and_large_files() {
    let long_err = "E".repeat(500);
    let git_lines: String = (0..45)
        .map(|i| format!("M file_{i}.mjs"))
        .collect::<Vec<_>>()
        .join("\n");
    let handoff = HandoffContext {
        route_id: Some("r1".to_string()),
        error: Some(long_err.clone()),
        tools: Some(
            ["read", "read", "read", "read", "read", "edit", "read"]
                .into_iter()
                .map(ToString::to_string)
                .collect(),
        ),
        git_status: Some(git_lines),
        attempts: Some(
            (0..9)
                .map(|i| HandoffAttempt {
                    route_id: Some(format!("r{i}")),
                    reason_type: Some("error".to_string()),
                    error: Some(long_err.clone()),
                    ..Default::default()
                })
                .collect(),
        ),
        last_output: Some("Z".repeat(3000)),
        ..Default::default()
    };

    let compressed = compress_handoff_context(&handoff, &CompressHandoffOptions::default());
    assert_eq!(
        compressed.tools.as_deref(),
        Some(
            &[
                "read ×5".to_string(),
                "edit".to_string(),
                "read".to_string()
            ][..]
        )
    );
    assert!(compressed.error.as_deref().unwrap().chars().count() <= 240);
    assert!(compressed
        .git_status
        .as_deref()
        .unwrap()
        .contains("... (+15 more files)"));
    let attempts = compressed.attempts.as_ref().unwrap();
    assert_eq!(attempts.len(), 6);
    assert!(attempts[0].error.as_deref().unwrap().chars().count() <= 240);
    assert_eq!(compressed.last_output.as_deref().unwrap().len(), 1500);

    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.txt"), "hi").unwrap();
    fs::write(tmp.path().join("big.txt"), "x".repeat(17_000)).unwrap();
    assert!(!has_large_context_files(
        &["a.txt".to_string()],
        tmp.path(),
        3,
        16_000
    ));
    assert!(has_large_context_files(
        &["big.txt".to_string()],
        tmp.path(),
        3,
        16_000
    ));
    assert!(has_large_context_files(
        &[
            "a.txt".to_string(),
            "b.txt".to_string(),
            "c.txt".to_string()
        ],
        tmp.path(),
        3,
        16_000
    ));
}

#[test]
fn symbol_graph_resolves_all_languages_and_skips_ignored_dirs() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // JS/TS including /index.js and skip node_modules
    fs::write(
        root.join("helper.mjs"),
        "export function computeScore(x) { return x * 2; }\nexport const MAGIC = 7;\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("pkg")).unwrap();
    fs::write(root.join("pkg/index.js"), "export const FROM_INDEX = 1;\n").unwrap();
    fs::create_dir_all(root.join("node_modules/evil")).unwrap();
    fs::write(
        root.join("node_modules/evil/index.js"),
        "export const SHOULD_SKIP = 1;\n",
    )
    .unwrap();
    fs::write(
        root.join("main.mjs"),
        "import { computeScore } from './helper';\nimport { FROM_INDEX } from './pkg';\nimport { SHOULD_SKIP } from './node_modules/evil';\nconsole.log(computeScore(3));\n",
    )
    .unwrap();

    // Python relative import
    fs::create_dir_all(root.join("pyapp/sub")).unwrap();
    fs::write(
        root.join("pyapp/util.py"),
        "def py_helper():\n    return 42\n",
    )
    .unwrap();
    fs::write(
        root.join("pyapp/sub/mod_a.py"),
        "from ..util import py_helper\nprint(py_helper())\n",
    )
    .unwrap();

    // Rust mod + use crate::
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/engine.rs"),
        "pub fn start_engine() -> bool { true }\n",
    )
    .unwrap();
    fs::write(
        root.join("src/config.rs"),
        "pub struct AppConfig { pub port: u16 }\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "pub mod engine;\nuse crate::config::AppConfig;\n",
    )
    .unwrap();

    // Go relative import
    fs::create_dir_all(root.join("gpkg")).unwrap();
    fs::write(
        root.join("gpkg/worker.go"),
        "package gpkg\nfunc DoWork() int { return 1 }\n",
    )
    .unwrap();
    fs::write(
        root.join("gpkg/worker_test.go"),
        "package gpkg\nfunc TestSkip() {}\n",
    )
    .unwrap();
    fs::write(
        root.join("main.go"),
        "package main\nimport (\n\t\"./gpkg\"\n)\nfunc main() {}\n",
    )
    .unwrap();

    // GDScript res://
    fs::create_dir_all(root.join("scripts")).unwrap();
    fs::write(
        root.join("scripts/base.gd"),
        "class_name BaseActor\nfunc tick():\n\tpass\n",
    )
    .unwrap();
    fs::write(
        root.join("scripts/player.gd"),
        "extends 'res://scripts/base.gd'\n",
    )
    .unwrap();

    // JS check
    let js_files = vec!["main.mjs".to_string()];
    let js_block = build_one_hop_symbol_block(&OneHopSymbolOptions::new(&js_files, root));
    assert!(js_block.contains("Imported Local Signatures"));
    assert!(js_block.contains("computeScore"));
    assert!(js_block.contains("FROM_INDEX"));
    assert!(!js_block.contains("SHOULD_SKIP"));

    // Symbol-anchored slicing + pack_rest_files integration
    let long_lines: String = (0..300)
        .map(|i| {
            if i == 150 {
                "function targetSymbolNeedle() { return 99; }".to_string()
            } else {
                format!("const line_{i} = {i};")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let sliced = slice_around_symbols(&long_lines, 1200, &["targetSymbolNeedle".to_string()], 5);
    assert!(sliced.contains("targetSymbolNeedle"));

    let mut pack_opts = PackRestOptions::new(&js_files, root);
    pack_opts.task_query = "computeScore";
    let packed = pack_rest_files(&pack_opts);
    assert!(packed.text.contains("computeScore"));

    // Python check
    let py_files = vec!["pyapp/sub/mod_a.py".to_string()];
    let py_block = build_one_hop_symbol_block(&OneHopSymbolOptions::new(&py_files, root));
    assert!(py_block.contains("py_helper"));

    // Rust check
    let rs_files = vec!["src/lib.rs".to_string()];
    let rs_block = build_one_hop_symbol_block(&OneHopSymbolOptions::new(&rs_files, root));
    assert!(rs_block.contains("start_engine"));
    assert!(rs_block.contains("AppConfig"));

    // Go check
    let go_files = vec!["main.go".to_string()];
    let go_block = build_one_hop_symbol_block(&OneHopSymbolOptions::new(&go_files, root));
    assert!(go_block.contains("DoWork"));
    assert!(!go_block.contains("TestSkip"));

    // GDScript check
    let gd_files = vec!["scripts/player.gd".to_string()];
    let gd_block = build_one_hop_symbol_block(&OneHopSymbolOptions::new(&gd_files, root));
    assert!(gd_block.contains("BaseActor"));
}

#[test]
fn patch_applier_three_tier_atomic_and_security_guards() {
    assert!(REST_PATCH_INSTRUCTIONS.contains("<<<<<<< SEARCH"));
    assert!(REST_PATCH_INSTRUCTIONS.contains("SEARCH/REPLACE"));

    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Tier 1 exact + CRLF preservation + new file creation
    fs::write(root.join("f.js"), "function hi() {\r\n  return 1;\r\n}\r\n").unwrap();
    let txt = [
        "FILE: `f.js`",
        "<<<<<<< SEARCH",
        "function hi() {",
        "  return 1;",
        "}",
        "=======",
        "function hi() {",
        "  return 2;",
        "}",
        ">>>>>>> REPLACE",
        "FILE: sub/created.js",
        "<<<<<<< SEARCH",
        "=======",
        "export const created = true;",
        ">>>>>>> REPLACE",
    ]
    .join("\n");
    let blocks = parse_patch_blocks(&txt);
    assert_eq!(blocks.len(), 2);
    let res = apply_patch_blocks(&ApplyPatchOptions::new(&blocks, root));
    assert!(res.ok, "failed: {:?}", res.failed_blocks);
    assert_eq!(res.applied_files, vec!["f.js", "sub/created.js"]);
    let updated_f = fs::read_to_string(root.join("f.js")).unwrap();
    assert_eq!(updated_f, "function hi() {\r\n  return 2;\r\n}\r\n");
    assert_eq!(
        fs::read_to_string(root.join("sub/created.js")).unwrap(),
        "export const created = true;"
    );

    // Tier 2 trailing whitespace normalized
    fs::write(root.join("ws.js"), "const a = 1;   \nconst b = 2;\t\n").unwrap();
    let t2_blocks = vec![PatchBlock {
        file: "ws.js".to_string(),
        search: "const a = 1;\nconst b = 2;".to_string(),
        replace: "const a = 10;\nconst b = 20;".to_string(),
    }];
    let t2_res = apply_patch_blocks(&ApplyPatchOptions::new(&t2_blocks, root));
    assert!(t2_res.ok);
    assert_eq!(
        fs::read_to_string(root.join("ws.js")).unwrap(),
        "const a = 10;\nconst b = 20;\n"
    );

    // Tier 3 relative indentation stripping & re-indenting
    fs::write(
        root.join("indent.py"),
        "class Foo:\n    def bar(self):\n        x = 1\n        return x\n",
    )
    .unwrap();
    let t3_blocks = vec![PatchBlock {
        file: "indent.py".to_string(),
        search: "x = 1\nreturn x".to_string(),
        replace: "x = 42\ny = x + 1\nreturn y".to_string(),
    }];
    let t3_res = apply_patch_blocks(&ApplyPatchOptions::new(&t3_blocks, root));
    assert!(t3_res.ok, "failed: {:?}", t3_res.failed_blocks);
    assert_eq!(
        fs::read_to_string(root.join("indent.py")).unwrap(),
        "class Foo:\n    def bar(self):\n        x = 42\n        y = x + 1\n        return y\n"
    );

    // Atomic per-file: if second block fails, first block must NOT be written
    fs::write(root.join("atomic.js"), "const one = 1;\nconst two = 2;\n").unwrap();
    let atomic_blocks = vec![
        PatchBlock {
            file: "atomic.js".to_string(),
            search: "const one = 1;".to_string(),
            replace: "const one = 999;".to_string(),
        },
        PatchBlock {
            file: "atomic.js".to_string(),
            search: "does not exist".to_string(),
            replace: "boom".to_string(),
        },
    ];
    let atomic_res = apply_patch_blocks(&ApplyPatchOptions::new(&atomic_blocks, root));
    assert!(!atomic_res.ok);
    assert_eq!(atomic_res.failed_blocks[0].reason, "search_block_not_found");
    assert_eq!(
        fs::read_to_string(root.join("atomic.js")).unwrap(),
        "const one = 1;\nconst two = 2;\n"
    );

    // Empty search on existing file rejected
    let dup_blocks = vec![PatchBlock {
        file: "atomic.js".to_string(),
        search: String::new(),
        replace: "overwrite".to_string(),
    }];
    let dup_res = apply_patch_blocks(&ApplyPatchOptions::new(&dup_blocks, root));
    assert!(!dup_res.ok);
    assert_eq!(
        dup_res.failed_blocks[0].reason,
        "file_already_exists_for_empty_search"
    );

    // Path traversal blocked
    let trav_blocks = vec![PatchBlock {
        file: "../escape.js".to_string(),
        search: String::new(),
        replace: "bad".to_string(),
    }];
    let trav_res = apply_patch_blocks(&ApplyPatchOptions::new(&trav_blocks, root));
    assert!(!trav_res.ok);
    assert_eq!(trav_res.failed_blocks[0].reason, "path_traversal_blocked");

    // blocked_write_paths enforcement & allow_protected override
    let protected_dir = root.join(".qoder");
    let blocked_list = vec![protected_dir.to_string_lossy().to_string()];
    let prot_blocks = vec![PatchBlock {
        file: ".qoder/note.md".to_string(),
        search: String::new(),
        replace: "secret".to_string(),
    }];
    let mut prot_opts = ApplyPatchOptions::new(&prot_blocks, root);
    prot_opts.blocked_write_paths = &blocked_list;
    let prot_res = apply_patch_blocks(&prot_opts);
    assert!(!prot_res.ok);
    assert_eq!(prot_res.failed_blocks[0].reason, "protected_path_blocked");

    prot_opts.allow_protected = true;
    let prot_allow_res = apply_patch_blocks(&prot_opts);
    assert!(prot_allow_res.ok);
    assert!(root.join(".qoder/note.md").exists());

    // Optional decide_file_fn policy callback
    let policy_blocks = vec![PatchBlock {
        file: "denied.js".to_string(),
        search: String::new(),
        replace: "nope".to_string(),
    }];
    let mut policy_opts = ApplyPatchOptions::new(&policy_blocks, root);
    let deny_cb = |_path: &str| Err("blocked_by_safety".to_string());
    policy_opts.decide_file_fn = Some(&deny_cb);
    let policy_res = apply_patch_blocks(&policy_opts);
    assert!(!policy_res.ok);
    assert_eq!(
        policy_res.failed_blocks[0].reason,
        "policy_rejected:blocked_by_safety"
    );
    assert!(!root.join("denied.js").exists());
}
