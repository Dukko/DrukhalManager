//! Stdio MCP (Model Context Protocol) JSON-RPC 2.0 server for `dmctl`.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ops, run};

#[derive(Deserialize)]
struct RpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

/// Runs the MCP server over stdin/stdout until EOF.
pub fn run_stdio() -> i32 {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(e) => {
                eprintln!("dmctl mcp: read error: {e}");
                return 1;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: RpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                let _ = write_json_line(&mut out, &err);
                continue;
            }
        };

        // Notifications have no `id` and must not receive a response.
        let Some(id) = req.id else {
            continue;
        };

        let response = handle_request(id, &req.method, &req.params);
        if let Err(e) = write_json_line(&mut out, &response) {
            eprintln!("dmctl mcp: write error: {e}");
            return 1;
        }
    }
    0
}

fn write_json_line(out: &mut impl Write, val: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *out, val)?;
    out.write_all(b"\n")?;
    out.flush()
}

fn handle_request(id: Value, method: &str, params: &Value) -> Value {
    handle_request_with(id, method, params, run::kill_game)
}

fn handle_request_with(id: Value, method: &str, params: &Value, kill_game_fn: impl FnOnce() -> Result<run::KillResult, String>) -> Value {
    match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "dmctl",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        }),
        "ping" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": tool_definitions() }
        }),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let (text, is_error) = match call_tool_with(name, &args, kill_game_fn) {
                Ok(v) => (serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()), false),
                Err(msg) => (msg, true),
            };
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{ "type": "text", "text": text }],
                    "isError": is_error
                }
            })
        }
        other => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {other}") }
        }),
    }
}

fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "status",
            "description": "Read-only: active collection, patch folder, pinned-last state, and mod counts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "collection": { "type": "string", "description": "Optional collection name (defaults to active)." }
                }
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "scan",
            "description": "Read-only: run conflict scan on enabled mods (same as GUI scan).",
            "inputSchema": {
                "type": "object",
                "properties": {}
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "freshness",
            "description": "Read-only: recompute drukhal_merges.json source prints[] hashes vs current provider files.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "collection": { "type": "string", "description": "Optional collection name (defaults to active)." }
                }
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "validate",
            "description": "Read-only: validate patch for brace-balance, duplicate keys, redundant merges, and cross-file conflicts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "patch_dir": { "type": "string", "description": "Optional patch directory (defaults to active collection patch)." },
                    "check_freshness": { "type": "boolean", "description": "Also check source print freshness (default true)." }
                }
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "crash_parse",
            "description": "Read-only: parse a Stellaris crashes/stellaris_* directory into JSON (stack signature, session length, mod diff, error.log patch files).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "crash_dir": { "type": "string", "description": "Path to the crashes/stellaris_* directory." }
                },
                "required": ["crash_dir"]
            },
            "annotations": { "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "rebuild",
            "description": "Mutating: backup patch to timestamped tarball, regenerate, validate, and re-pin last. Requires confirm: true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "collection": { "type": "string", "description": "Optional collection name (defaults to active)." },
                    "backup_dir": { "type": "string", "description": "Optional backup directory (defaults to ~/stellaris-patch-backups)." },
                    "dry_run": { "type": "boolean", "description": "Print planned writes without modifying disk." },
                    "confirm": { "type": "boolean", "description": "Must be true to execute mutating rebuild." }
                },
                "required": ["confirm"]
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": true }
        }),
        json!({
            "name": "stash",
            "description": "Mutating: move patch files to a staging set for bisecting and record manifest. Requires confirm: true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "set": { "type": "string", "description": "Staging set name." },
                    "files": { "type": "array", "items": { "type": "string" }, "description": "Relative patch file paths to stash." },
                    "collection": { "type": "string", "description": "Optional collection name." },
                    "confirm": { "type": "boolean", "description": "Must be true to execute mutating stash." }
                },
                "required": ["set", "files", "confirm"]
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": true }
        }),
        json!({
            "name": "restore",
            "description": "Mutating: restore stashed patch files from a staging set. Requires confirm: true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "set": { "type": "string", "description": "Staging set name to restore." },
                    "collection": { "type": "string", "description": "Optional collection name." },
                    "confirm": { "type": "boolean", "description": "Must be true to execute mutating restore." }
                },
                "required": ["set", "confirm"]
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": true }
        }),
        json!({
            "name": "game_boot",
            "description": "Mutating: supervised Stellaris launch (exit/timeout/crash sensing only). Requires confirm: true and allow_display_disruption: true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": { "type": "string", "enum": ["steam", "direct"], "description": "Launch mode (default \"steam\")." },
                    "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 1200, "description": "Timeout in seconds (default 300, max 1200)." },
                    "env": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "Extra environment variables for the game process."
                    },
                    "dry_run": { "type": "boolean", "description": "Return planned argv, env, and GL renderer without spawning." },
                    "confirm": { "type": "boolean", "description": "Must be true to execute mutating game_boot." },
                    "allow_display_disruption": { "type": "boolean", "description": "Must be true (fullscreen game hijacks the display)." }
                },
                "required": ["confirm", "allow_display_disruption"]
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": true }
        }),
        json!({
            "name": "game_kill",
            "description": "Mutating: terminate running stellaris/dowser processes after a successful boot. Requires confirm: true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "confirm": { "type": "boolean", "description": "Must be true to execute mutating game_kill." }
                },
                "required": ["confirm"]
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": true }
        }),
    ]
}

fn require_confirm(args: &Value, tool: &str) -> Result<(), String> {
    if args.get("confirm").and_then(Value::as_bool) == Some(true) {
        Ok(())
    } else {
        Err(format!("Refusing mutating tool `{tool}` without explicit `confirm: true`"))
    }
}

fn require_display_disruption(args: &Value, tool: &str) -> Result<(), String> {
    if args.get("allow_display_disruption").and_then(Value::as_bool) == Some(true) {
        Ok(())
    } else {
        Err(format!(
            "Refusing mutating tool `{tool}`: requires both `confirm: true` and `allow_display_disruption: true` (fullscreen game hijacks the display)"
        ))
    }
}

fn read_meta_yml_head(crash_dir: Option<&Path>) -> Option<String> {
    let dir = crash_dir?;
    let raw = std::fs::read_to_string(dir.join("meta.yml")).ok()?;
    let head: String = raw.lines().take(20).collect::<Vec<_>>().join("\n");
    (!head.is_empty()).then_some(head)
}

fn call_tool_with(name: &str, args: &Value, kill_game_fn: impl FnOnce() -> Result<run::KillResult, String>) -> Result<Value, String> {
    match name {
        "status" => {
            let collection = args.get("collection").and_then(Value::as_str);
            serde_json::to_value(ops::status(collection)?).map_err(|e| e.to_string())
        }
        "scan" => serde_json::to_value(ops::run_scan()?).map_err(|e| e.to_string()),
        "freshness" => {
            let collection = args.get("collection").and_then(Value::as_str);
            serde_json::to_value(ops::freshness(collection)?).map_err(|e| e.to_string())
        }
        "validate" => {
            let patch_dir = args.get("patch_dir").and_then(Value::as_str).map(Path::new);
            let check_freshness = args.get("check_freshness").and_then(Value::as_bool).unwrap_or(true);
            serde_json::to_value(ops::validate_patch(patch_dir, check_freshness)?).map_err(|e| e.to_string())
        }
        "crash_parse" => {
            let crash_dir = args
                .get("crash_dir")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing required argument `crash_dir`".to_owned())?;
            serde_json::to_value(ops::crash_parse(Path::new(crash_dir))?).map_err(|e| e.to_string())
        }
        "rebuild" => {
            let dry_run = args.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
            if !dry_run {
                require_confirm(args, "rebuild")?;
            }
            let collection = args.get("collection").and_then(Value::as_str);
            let backup_dir = args.get("backup_dir").and_then(Value::as_str).map(Path::new);
            serde_json::to_value(ops::rebuild(collection, backup_dir, dry_run)?).map_err(|e| e.to_string())
        }
        "stash" => {
            require_confirm(args, "stash")?;
            let set = args
                .get("set")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing required argument `set`".to_owned())?;
            let files: Vec<String> = args
                .get("files")
                .and_then(Value::as_array)
                .ok_or_else(|| "Missing required argument `files`".to_owned())?
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            let collection = args.get("collection").and_then(Value::as_str);
            serde_json::to_value(ops::stash_files(set, &files, collection)?).map_err(|e| e.to_string())
        }
        "restore" => {
            require_confirm(args, "restore")?;
            let set = args
                .get("set")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing required argument `set`".to_owned())?;
            let collection = args.get("collection").and_then(Value::as_str);
            serde_json::to_value(ops::restore_files(set, collection)?).map_err(|e| e.to_string())
        }
        "game_boot" => {
            let dry_run = args.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
            if !dry_run {
                require_confirm(args, "game_boot")?;
                require_display_disruption(args, "game_boot")?;
            }
            let mode = match args.get("mode").and_then(Value::as_str).unwrap_or("steam") {
                "steam" => run::RunMode::Steam,
                "direct" => run::RunMode::Direct,
                other => return Err(format!("Invalid `mode`: `{other}` (expected \"steam\" or \"direct\")")),
            };
            let timeout_secs = args.get("timeout_secs").and_then(Value::as_u64).unwrap_or(300);
            if timeout_secs == 0 || timeout_secs > 1200 {
                return Err(format!("`timeout_secs` must be between 1 and 1200 (got {timeout_secs})"));
            }
            let mut env = BTreeMap::new();
            if let Some(obj) = args.get("env").and_then(Value::as_object) {
                for (k, v) in obj {
                    let val = v.as_str().ok_or_else(|| format!("`env.{k}` must be a string"))?;
                    env.insert(k.clone(), val.to_owned());
                }
            }
            run::validate_env_overrides(&env)?;
            let res = run::execute_run(&run::RunOptions {
                mode,
                timeout_secs,
                env,
                dry_run,
            })?;
            let new_crash_dir = res.new_crash_dirs.first().cloned();
            let meta_yml_head = read_meta_yml_head(new_crash_dir.as_deref());
            Ok(json!({
                "exit_code": res.exit_code,
                "wall_seconds": res.wall_seconds,
                "timed_out": res.timed_out,
                "renderer": res.gl_renderer,
                "is_software_gl": res.is_software_gl,
                "display": res.display,
                "dry_run": res.dry_run,
                "argv": res.argv,
                "cwd": res.cwd,
                "env": res.env,
                "new_crash_dir": new_crash_dir,
                "meta_yml_head": meta_yml_head,
                "crash": res.crash_report,
            }))
        }
        "game_kill" => {
            require_confirm(args, "game_kill")?;
            serde_json::to_value(kill_game_fn()?).map_err(|e| e.to_string())
        }
        other => Err(format!("Unknown tool `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_read_only_and_mutating_tools() {
        let resp = handle_request(json!(1), "tools/list", &json!({}));
        let tools = resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 10);
        let mutating: Vec<_> = tools
            .iter()
            .filter(|t| t["annotations"]["readOnlyHint"] == false)
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(mutating, vec!["rebuild", "stash", "restore", "game_boot", "game_kill"]);
    }

    #[test]
    fn mutating_tools_refuse_without_confirm() {
        let resp = handle_request(json!(2), "tools/call", &json!({ "name": "rebuild", "arguments": {} }));
        assert_eq!(resp["result"]["isError"], true);
        let msg = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(msg.contains("confirm: true"));

        let resp2 = handle_request(
            json!(3),
            "tools/call",
            &json!({ "name": "stash", "arguments": { "set": "s1", "files": ["a.txt"] } }),
        );
        assert_eq!(resp2["result"]["isError"], true);
    }

    #[test]
    fn game_boot_refuses_without_confirm() {
        let resp = handle_request(
            json!(4),
            "tools/call",
            &json!({ "name": "game_boot", "arguments": { "allow_display_disruption": true } }),
        );
        assert_eq!(resp["result"]["isError"], true);
        let msg = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(msg.contains("confirm: true"));
    }

    #[test]
    fn game_boot_refuses_without_allow_display_disruption() {
        let resp = handle_request(json!(5), "tools/call", &json!({ "name": "game_boot", "arguments": { "confirm": true } }));
        assert_eq!(resp["result"]["isError"], true);
        let msg = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(msg.contains("confirm: true"));
        assert!(msg.contains("allow_display_disruption: true"));
    }

    #[test]
    fn game_boot_dry_run_returns_argv_env_without_spawning() {
        let resp = handle_request(
            json!(6),
            "tools/call",
            &json!({
                "name": "game_boot",
                "arguments": {
                    "mode": "steam",
                    "env": { "MESA_SHADER_CACHE_DISABLE": "1" },
                    "dry_run": true
                }
            }),
        );
        assert_eq!(resp["result"]["isError"], false);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        let body: Value = serde_json::from_str(text).unwrap();
        assert_eq!(body["dry_run"], true);
        assert_eq!(body["argv"], json!(["steam", "-applaunch", "281990"]));
        assert_eq!(body["env"], json!({ "MESA_SHADER_CACHE_DISABLE": "1" }));
        assert!(body.get("renderer").is_some());
    }

    #[test]
    fn game_boot_dry_run_rejects_disallowed_env_overrides() {
        for bad_key in ["LD_PRELOAD", "PATH"] {
            let mut env_obj = serde_json::Map::new();
            env_obj.insert(bad_key.to_owned(), json!("/tmp/evil"));
            let resp = handle_request(
                json!(9),
                "tools/call",
                &json!({
                    "name": "game_boot",
                    "arguments": {
                        "mode": "steam",
                        "env": env_obj,
                        "dry_run": true
                    }
                }),
            );
            assert_eq!(resp["result"]["isError"], true, "expected `{bad_key}` error");
        }
    }

    #[test]
    fn game_kill_refuses_without_confirm() {
        let resp = handle_request(json!(7), "tools/call", &json!({ "name": "game_kill", "arguments": {} }));
        assert_eq!(resp["result"]["isError"], true);
        let msg = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(msg.contains("confirm: true"));
    }

    #[test]
    fn game_kill_succeeds_with_confirm_and_never_takes_collection_lock() {
        let mut called = false;
        let resp = handle_request_with(
            json!(8),
            "tools/call",
            &json!({ "name": "game_kill", "arguments": { "confirm": true } }),
            || {
                called = true;
                if cfg!(target_os = "linux") {
                    Ok(run::KillResult {
                        was_running: false,
                        targeted: Vec::new(),
                        reaped: Vec::new(),
                        survivors: Vec::new(),
                        still_alive: false,
                    })
                } else {
                    Err("game kill is only supported on Linux (/proc)".to_owned())
                }
            },
        );
        assert!(called, "expected confirm: true to invoke kill_game handler");
        if cfg!(target_os = "linux") {
            assert_eq!(resp["result"]["isError"], false);
            let text = resp["result"]["content"][0]["text"].as_str().unwrap();
            let body: Value = serde_json::from_str(text).unwrap();
            assert_eq!(body["still_alive"], false);
        } else {
            assert_eq!(resp["result"]["isError"], true);
            let msg = resp["result"]["content"][0]["text"].as_str().unwrap();
            assert!(msg.contains("Linux"), "{msg}");
        }
    }
}
