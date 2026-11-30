//! The bundled Antigravity add-on: written with its agy plugin, and the plugin's hook script turns
//! agy's events into the ones `whaybench hook antigravity` reads. Needs python3 (skipped without it).
use std::{io::Write, path::Path, process::{Command, Stdio}};

use serde_json::{Value, json};

fn python() -> bool { Command::new("python3").arg("--version").output().is_ok_and(|o| o.status.success()) }

#[test]
fn the_plugin_is_written_and_its_hook_records_the_session() {
    let dir = tempfile::tempdir().unwrap();
    wb_core::addons::install_bundled(&wb_core::paths::Data::new(dir.path().to_path_buf()));
    let addon = dir.path().join("addons/agents/antigravity");
    let plugin = addon.join("plugin");
    for f in ["plugin.json", "hooks.json", "mcp_config.json", "agy_hook.py"] { assert!(plugin.join(f).is_file(), "{f}"); }
    // Each tab first installs the plugin from where the add-on is, into the agy it starts.
    let agent = wb_core::agents::load(dir.path(), "antigravity").unwrap();
    assert_eq!(agent.setup_args(&addon).unwrap(), ["python3", &format!("{}/plugin/agy_hook.py", addon.display()), "setup"]);
    if !python() { return; }

    // The converter's own checks, from the repository's copy.
    let tests = concat!(env!("CARGO_MANIFEST_DIR"), "/../../addons/agents/antigravity/plugin/test_agy_hook.py");
    let t = Command::new("python3").args(["-I", "-B", tests]).output().unwrap();
    assert!(t.status.success(), "{}", String::from_utf8_lossy(&t.stderr));

    // As agy runs it in a Whaybench Antigravity tab: from the plugin's folder, the event on stdin.
    let bin = Path::new(env!("CARGO_BIN_EXE_whaybench")).parent().unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let sid = "aaaaaaaa-0000-0000-0000-000000000001";
    let event = json!({"hookEventName": "PreInvocation", "invocationNum": 0, "conversationId": sid, "cwd": "/w", "lastUserInput": "hello"});
    let mut child = Command::new("python3").args(["-I", "-B", "./agy_hook.py"]).current_dir(&plugin)
        .env("PATH", path).env("WHAYBENCH_DATA_DIR", dir.path()).env("WHAYBENCH_AGENT", "antigravity").env_remove("WHAYBENCH_TAB")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(event.to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
    assert!(reply["injectSteps"][0]["systemMessage"]["systemMessage"].as_str().is_some_and(|t| t.contains(sid)), "the prompt's note: {reply}");
    let record: Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("sessions").join(format!("{sid}.json"))).unwrap()).unwrap();
    assert_eq!((record["agent"].as_str(), record["lastPrompt"].as_str()), (Some("antigravity"), Some("hello")));

    // Its status line: agy's quota kept as this agent's plan windows, and the line printed for agy to show.
    let status = json!({"session_id": sid, "context_window": {"used_percentage": 12.0}, "model": {"id": "Gemini 4 Neon (High)"},
        "quota": {"gemini-5h": {"remaining_fraction": 0.75, "reset_in_seconds": 3600}, "gemini-weekly": {"remaining_fraction": 0.9, "reset_in_seconds": 86400}}});
    let mut child = Command::new("python3").args(["-I", "-B", "./agy_hook.py", "statusline"]).current_dir(&plugin)
        .env("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default())).env("WHAYBENCH_DATA_DIR", dir.path())
        .env("WHAYBENCH_AGENT", "antigravity").env("WHAYBENCH_LANG", "en")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(status.to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    let line = String::from_utf8_lossy(&out.stdout);
    assert!(line.contains("12%") && line.contains("25%") && line.contains("10%"), "{line} {}", String::from_utf8_lossy(&out.stderr));
    let kept: Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("cache/usage").join(format!("{sid}.json"))).unwrap()).unwrap();
    assert_eq!((kept["agent"].as_str(), kept["five_hour"]["used"].as_f64(), kept["seven_day"]["used"].as_f64()), (Some("antigravity"), Some(25.0), Some(10.0)));
}
