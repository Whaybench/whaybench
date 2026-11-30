//! The bundled Antigravity add-on: `whaybench addons` writes it with its agy plugin, and the plugin's hook script turns
//! agy's events into the ones `whaybench hook antigravity` reads. Needs python3 (skipped without it).
use std::{io::Write, path::Path, process::{Command, Stdio}};

use serde_json::{Value, json};

fn python() -> bool { Command::new("python3").arg("--version").output().is_ok_and(|o| o.status.success()) }

#[test]
fn the_plugin_is_written_and_its_hook_records_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_whaybench")).args(["addons", "--data-dir"]).arg(dir.path()).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let addons = String::from_utf8(out.stdout).unwrap();
    let plugin = Path::new(addons.trim()).join("agents/antigravity/plugin");
    for f in ["plugin.json", "hooks.json", "mcp_config.json", "agy_hook.py"] { assert!(plugin.join(f).is_file(), "{f}"); }
    assert!(Path::new(addons.trim()).join("agents/antigravity/agent.json").is_file());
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
}
