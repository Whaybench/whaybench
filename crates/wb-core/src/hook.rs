//! The agents' hooks, `whaybench hook claude|<add-on id>`: one handler for the standard events Claude Code and the agent add-ons
//! send (session start, prompt, tool use, notification, stop, end), so the session's record, what the agent is told
//! each turn, its file records and answers are the same whatever the agent. The map tool itself is `whaybench mcp`.
use std::{collections::{HashMap, HashSet}, fs, path::Path};

use serde_json::{Value, json};

use crate::{i18n, map::{self, Result, now_ms, read_json, safe_id, text, write_json}, memory, session_record};

pub const EVENTS: [&str; 14] = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PermissionRequest", "PostToolUse", "PostToolUseFailure",
    "Notification", "Stop", "StopFailure", "Interrupt", "SessionEnd", "PreCompact", "SubagentStart", "SubagentStop"];
/// Claude Code's notifications that wait for the person; the others (signed in, an agent done, a quota resumed) do not.
/// An agent add-on's notification carries no type and counts as waiting.
const ASKS: [&str; 5] = ["permission_prompt", "worker_permission_prompt", "elicitation_dialog", "elicitation_url_dialog", "agent_needs_input"];
const EDITS_KEPT: usize = 200;
const TEXT_KEPT: usize = 40_000;

/// Who runs the hook, and whether it runs inside Whaybench (the view panel is there).
pub struct Agent<'a> { pub name: &'a str, pub tab: Option<&'a str>, pub inside: bool }

fn files_dir(data: &Path) -> std::path::PathBuf { data.join("files") }
pub(crate) fn state_file(data: &Path, kind: &str, sid: &str) -> std::path::PathBuf { data.join("cache").join("hook").join(format!("{sid}.{kind}.json")) }

/// One event; the result is what the agent reads on stdout.
pub fn run(data: &Path, a: &Agent, event: &Value) -> Result<Value> {
    let done = handle(data, a, event);
    // Whatever of a turn's end could not be kept, the turn is over: else it counts as working for hours.
    if done.is_err() && event["hook_event_name"] == "Stop" && let Some(sid) = event["session_id"].as_str().filter(|s| safe_id(s).is_ok()) {
        let _ = session_record::state(data, sid, "done", None);
    }
    done
}

fn handle(data: &Path, a: &Agent, event: &Value) -> Result<Value> {
    let sid = safe_id(text(event, "session_id")?)?;
    let name = text(event, "hook_event_name")?;
    if !EVENTS.contains(&name) { return Err("unsupported hook event".into()); }
    // A subagent an API error ended: Claude Code sends this in place of its SubagentStop, and the session works on.
    let name = if name == "StopFailure" && event["agent_id"].is_string() { "SubagentStop" } else { name };
    // The session list shows what the person asked: neither commands nor Whaybench's own requests.
    let prompt = if name == "UserPromptSubmit" { Some(text(event, "prompt")?) } else { None };
    // Another agent's message counts too: `ctl` types it only into a conversation an open tab shows, so one the person
    // set up for agents to talk in stays listed, while one running in the background with no tab gets none. Not told
    // by this hook's own tab: a conversation attached after /background may run without it. Its text is taken whole
    // (it may begin with '['; the agent cannot send a command), after the conversation it came from, so the list does
    // not show it as the person's.
    let by_agent = |p: &str| crate::prompt::typed_by_agent(p).and_then(|(who, t)| {
        let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
        (!t.is_empty()).then(|| format!("{who}: {t}"))
    });
    // Looked for first in the text as shown: a long one comes wrapped as pasted text (the tab pastes what it types).
    let from_agent = prompt.and_then(|p| by_agent(&crate::prompt::label(p)));
    let shown = from_agent.clone().or_else(|| prompt.and_then(crate::prompt::asked))
        .filter(|p| !p.is_empty()).map(|p| p.chars().take(200).collect::<String>());
    // A tab is this agent's only when it is the one the tab runs: a `claude -p` an agent starts there inherits the tab's
    // variable, and its record must not take the tab (the tab would show it, and messages would be named by it).
    let tab = a.tab.map(safe_id).transpose()?.filter(|t| agent_runs_tab(data, t));
    let agent = (a.name != crate::agents::CLAUDE).then_some(a.name);
    // Only a start or a prompt is activity: the other events must not undo what a record says of the past, such as
    // the person having ended the session (the end comes after Whaybench marks it).
    let existing = read_json(&data.join("sessions").join(format!("{sid}.json")), Value::Null)?;
    let mut record = if name == "SessionStart" || name == "UserPromptSubmit" || existing.is_null() {
        session_record::touch(data, sid, session_record::Touch { prompt: shown.as_deref(), tab, cwd: event.get("cwd").and_then(Value::as_str), agent })?
    } else { existing };
    let answers = crate::ask::async_answers(prompt.unwrap_or(""));
    // An answer to a question asked while the agent works joins its turn: the turn's own question stays.
    let joins = !answers.is_empty() && crate::sessions::state_of(&crate::paths::Data { root: data.to_path_buf() }, sid).as_deref() == Some("working");
    let (state, note) = match name {
        // An agent asks the person through a tool: from before the question to the answer. Claude Code's
        // AskUserQuestion and Codex's request_user_input both have their tool hooks around it (seen in a Claude Code
        // 2.1.326 transcript; Codex 0.169.0 source); a question never shown leaves it to the next event to settle.
        "PreToolUse" if matches!(event["tool_name"].as_str(), Some("AskUserQuestion" | "request_user_input")) => ("waiting", None),
        "UserPromptSubmit" | "PreToolUse" | "PostToolUse" | "PostToolUseFailure" => ("working", None),
        "PermissionRequest" => ("waiting", None),
        "Notification" if event["notification_type"].as_str().is_none_or(|t| ASKS.contains(&t)) => ("waiting", event.get("message").and_then(Value::as_str)),
        // Idle after a turn: settles a turn that ended without a Stop (interrupted).
        "Notification" if event["notification_type"] == "idle_prompt" => ("done", None),
        // Other notifications, and a subagent starting or stopping, say nothing of the session's own turn.
        "Notification" | "SubagentStart" | "SubagentStop" => ("", None),
        // A session can end mid-turn: no Stop comes, so the end settles it.
        "SessionEnd" => ("done", Some("ended")),
        // Compacted in the middle of a turn, the turn goes on; by the person's /compact, it had ended before.
        "PreCompact" => ("", None),
        "SessionStart" if event["source"] == "compact" => ("", None),
        _ => ("done", None),
    };
    // A background subagent's tool call after the turn ended is the subagent's, not a new turn: the session stays
    // done and the subagent shows (and keeps the computer awake) on its own, settled by its SubagentStop.
    let after_turn = event.get("agent_id").is_some()
        && crate::sessions::state_of(&crate::paths::Data { root: data.to_path_buf() }, sid).as_deref() == Some("done");
    // A turn's end is told once its answer is kept (below): what waits for the end finds the answer there.
    if !state.is_empty() && name != "Stop" && !(state == "working" && after_turn) { session_record::state(data, sid, state, note)?; }
    subagent(data, sid, name, event)?;
    // What a session scheduled is only shown: failing to write it down must not stop the rest of the hook.
    if let Err(e) = crate::sessions::schedules::on_event(data, sid, name, event) { eprintln!("whaybench: schedule not noted: {e}"); }
    // The turn's own question for its answer, unfiltered: the record's lastPrompt leaves out commands and Whaybench's
    // requests (they start with / or [), and the answer to one would be kept under the question before it.
    if let Some(p) = prompt.filter(|_| !joins) { write_json(&state_file(data, "prompt", sid), &json!(p))?; }
    session_record::alive(data, sid, name != "SessionEnd")?;
    if agent.is_none() && matches!(name, "SessionStart" | "SessionEnd") { crate::sessions::refresh_agents(); }
    let session_map = map::ensure(data, sid)?;
    if name == "SessionStart" || name == "UserPromptSubmit" {
        // The panel follows latest.json until the person selects a session; a resumed conversation shows its map.
        write_json(&data.join("latest.json"), &session_map)?;
    }
    // The name is looked at again five minutes from here on.
    if name == "SessionStart" && matches!(event["source"].as_str(), Some("startup" | "resume" | "fork") | None) { crate::map_tool::title_from_now(data, sid); }
    // The agent's process is this session from now on: the MCP server, its child too, finds the session by it.
    if name == "SessionStart" || name == "UserPromptSubmit" { note_agent_process(data, sid); }
    // The map a tab started from comes in once, when the agent starts; /clear starts a session in the same process.
    let starting = event["source"].as_str().is_none_or(|s| s == "startup");
    // A conversation moved to the background goes on under a new number: `sessions::locate` follows it there.
    let carried = match name {
        "SessionStart" if starting => carry_in(data, sid),
        "SessionStart" if event["source"] == "fork" => fork_in(data, sid, event),
        _ => None,
    };
    let tool = event["tool_name"].as_str().unwrap_or("");
    // Codex writes its numbers after each reply of the model: read after each tool too, they change while it works.
    if matches!(name, "Stop" | "PostToolUse") && a.name != crate::agents::CLAUDE && crate::agents::load(data, a.name).is_ok_and(|g| g.usage.as_deref() == Some("codex-rollout")) {
        crate::usage::from_codex_rollout(data, sid, a.name, event, name == "Stop");
    }
    match name {
        "Stop" => {
            crate::ask::clear_session(data, sid, crate::ask::Clear::TurnEnded);
            stop(data, a, sid, event, &mut record)?;
            session_record::state(data, sid, state, note)?;
        }
        // Codex's question cannot be answered from a hook: the answer panel shows it and sends the answer as a prompt.
        "PreToolUse" if a.inside && tool == "request_user_input" => if let Some(reason) = crate::ask::hold(data, sid, a.name, event)? {
            return Ok(json!({"hookSpecificOutput": {"hookEventName": name, "permissionDecision": "deny", "permissionDecisionReason": reason}}));
        },
        // Asked while it works on: the terminal shows it as well. (Codex may put its namespace before the name.)
        "PreToolUse" if a.inside && tool.ends_with(crate::ask::ASYNC) => crate::ask::beside_terminal(data, sid, a.name, event)?,
        // The answer panel answers; nothing from it in time and the agent asks in the terminal.
        "PermissionRequest" if a.inside => if let Some(out) = crate::ask::wait(data, sid, a.name, event)? {
            session_record::state(data, sid, "working", None)?;
            return Ok(out);
        },
        // What is answered elsewhere goes from the panel: a call that ran, what a turn left, all at a prompt, start or end.
        "UserPromptSubmit" if !answers.is_empty() => crate::ask::clear_answered(data, sid, &answers),
        "UserPromptSubmit" => crate::ask::clear_session(data, sid, crate::ask::Clear::Prompt(from_agent.is_none().then_some(&event["turn_id"]))),
        // Compacted, in the middle of a turn too: what was asked is still asked.
        "SessionStart" if event["source"] == "compact" => {}
        "SessionStart" | "SessionEnd" => crate::ask::clear_session(data, sid, crate::ask::Clear::All),
        // A turn stopped (Esc, a denial in the terminal), or idle after one where no Interrupt came: no Stop comes.
        // StopFailure: Claude Code's turn that an API error ended, with no Stop.
        "Interrupt" | "StopFailure" => crate::ask::clear_session(data, sid, crate::ask::Clear::TurnEnded),
        "Notification" if event["notification_type"] == "idle_prompt" => crate::ask::clear_session(data, sid, crate::ask::Clear::TurnEnded),
        "SubagentStop" => if let Some(agent) = event["agent_id"].as_str() { crate::ask::clear_session(data, sid, crate::ask::Clear::Subagent(agent)); },
        // A call allowed in the terminal that failed.
        "PostToolUseFailure" => crate::ask::ran(data, sid, event),
        "PreToolUse" if is_shell(tool) => write_json(&state_file(data, "bash", sid), &json!(now_ms()))?,
        "PreToolUse" => if let Some(reason) = held_back(data, sid, a, tool, event) {
            return Ok(json!({"hookSpecificOutput": {"hookEventName": name, "permissionDecision": "deny", "permissionDecisionReason": reason}}));
        },
        "PostToolUse" => {
            crate::ask::ran(data, sid, event);
            if let Some(context) = after_tool(data, sid, a, tool, event)? { return Ok(context_out(name, &context)); }
        }
        _ => {}
    }
    if name == "SessionStart" || name == "UserPromptSubmit" {
        let mut parts = Vec::new();
        if a.name != crate::agents::CLAUDE {
            parts.extend(crate::agents::load(data, a.name)?.context(sid, name == "SessionStart")?);
        } else {
            // The whole note when the conversation starts, resumes or was compacted; on a prompt, one line: the rules are in the tool's text.
            parts.push(i18n::ai(if name == "SessionStart" { "map-note" } else { "map-short" }).to_string());
        }
        if a.inside { parts.push(i18n::ai(if name == "SessionStart" { "view-note" } else { "view-short" }).to_string()); }
        // How to ask another conversation, told once: an agent knows of it only from here.
        if a.inside && name == "SessionStart" { parts.push(i18n::ai("sessions-note").to_string()); parts.push(i18n::ai("tasks-note").to_string()); }
        if let Some(c) = carried { parts.push(c); }
        // After a compaction the agent no longer has the ids it gave: its open nodes and where it stands, once.
        if name == "SessionStart" && event["source"] == "compact" && let Some(m) = map::view(data, sid).ok().as_ref().and_then(open_part) {
            parts.push(i18n::ai_f("map-after-compact", &[("map", m)]));
        }
        // The relay saw /rewind typed: the map did not roll back with the conversation.
        if name == "UserPromptSubmit" && fs::remove_file(state_file(data, "rewound", sid)).is_ok() { parts.push(i18n::ai("rewind-note").to_string()); }
        // The whole memory list when the conversation starts, resumes or was compacted; on a prompt, what changed.
        if name == "SessionStart" {
            let lines = memory::list(data, sid, 100);
            memory::mark_seen(data, sid);
            if !lines.is_empty() { parts.push(i18n::ai_f("memory-whole", &[("lines", lines.join("\n"))])); }
        } else {
            let lines = memory::delta(data, sid);
            if !lines.is_empty() { parts.push(i18n::ai_f("memory-changes", &[("lines", lines.join("\n"))])); }
            if let Some(changed) = changed_files_note(data, sid) { parts.push(changed); }
        }
        let mut out = context_out(name, &parts.join("\n\n"));
        if a.name == crate::agents::CLAUDE && let Some(t) = title(data, sid, name, event) { out["hookSpecificOutput"]["sessionTitle"] = json!(t); }
        return Ok(out);
    }
    Ok(json!({}))
}

/// A name as Claude Code keeps it: control and format characters and line breaks as spaces, trimmed, 200 characters.
pub(crate) fn title_form(t: &str) -> String {
    let odd = |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{feff}');
    t.chars().map(|c| if odd(c) { ' ' } else { c }).collect::<String>().trim().chars().take(200).collect()
}

/// The name Claude Code should give the session (`/resume`, `claude agents`): the one its map gives, sent when
/// Claude Code's name differs, on a start, resume, move or prompt (Claude Code ignores it after a compaction or
/// /clear). A name the person gave there (/rename, --name: neither the one sent last nor the map's) is theirs: it is
/// kept, Whaybench shows it too, and nothing is sent over it until the person gives the map's name back.
fn title(data: &Path, sid: &str, name: &str, event: &Value) -> Option<String> {
    let source = event["source"].as_str();
    if name == "SessionStart" && !matches!(source, Some("startup" | "resume" | "fork")) { return None; }
    let d = crate::paths::Data::new(data.to_path_buf());
    let record = crate::sessions::record_of(&d, sid).unwrap_or_default();
    let sent = record["titleSent"].as_str().map(String::from);
    // " (n)" is Claude Code's own, added when a name is taken: not told apart from one in our own name, so it is left
    // out of both.
    let have = event["session_title"].as_str().map(|t| crate::sessions::strip_count(&title_form(t))).filter(|t| !t.is_empty());
    let mine = crate::sessions::map_name(&d, sid).map(|t| crate::sessions::strip_count(&title_form(&t))).filter(|t| !t.is_empty());
    // A moved conversation's new number starts with the name it carries, before Whaybench follows the move: a name is
    // the person's only where Whaybench has sent one, or at a start or resume (--name).
    let judged = sent.is_some() || matches!(source, Some("startup" | "resume"));
    if let Some(h) = &have && judged && Some(h) != sent.as_ref() && Some(h) != mine.as_ref() {
        if record["titleByPerson"].as_str() != Some(h.as_str()) { let _ = session_record::set(data, sid, "titleByPerson", json!(h)); }
        return None;
    }
    if record.get("titleByPerson").is_some() {
        // The person gave the map's own name back: it leads again.
        if have.is_some() && have == mine {
            let _ = session_record::set(data, sid, "titleByPerson", Value::Null);
            let _ = session_record::set(data, sid, "titleSent", json!(mine));
        }
        return None;
    }
    let mine = mine?;
    // Already Claude Code's name, or sent and not told otherwise.
    if have.as_ref() == Some(&mine) || (have.is_none() && sent.as_ref() == Some(&mine)) {
        if sent.as_ref() != Some(&mine) { let _ = session_record::set(data, sid, "titleSent", json!(mine)); }
        return None;
    }
    let _ = session_record::set(data, sid, "titleSent", json!(mine));
    Some(mine)
}

/// The open nodes of a map with what is above them, and the node it is on, as the tool's `show` text; None when
/// nothing is open. shortcut: cut at 6000 characters, about 1500 tokens; page it if maps grow that large open.
fn open_part(m: &Value) -> Option<String> {
    let nodes = m["nodes"].as_array()?;
    let parent = |id: &str| nodes.iter().find(|n| n["id"] == id).and_then(|n| n["parent"].as_str()).map(String::from);
    let mut keep: std::collections::HashSet<String> = std::collections::HashSet::new();
    let starts = nodes.iter().filter(|n| map::is_open(n) || n["id"] == m["current"]).filter_map(|n| n["id"].as_str());
    for id in starts {
        let mut at = Some(id.to_string());
        while let Some(i) = at { if !keep.insert(i.clone()) { break; } at = parent(&i); }
    }
    if !nodes.iter().any(|n| map::is_open(n) && n["state"] != "removed") { return None; }
    let part = json!({"nodes": nodes.iter().filter(|n| n["id"].as_str().is_some_and(|i| keep.contains(i))).collect::<Vec<_>>(), "current": m["current"]});
    let text = crate::map_tool::as_text(&part);
    Some(if text.chars().count() > 6000 { text.chars().take(6000).collect::<String>() + "\n…" } else { text })
}

/// What a start or a prompt still gives the agent when its hook failed: the map note, so the turn's guidance is not lost.
pub fn fallback(event: &Value) -> Option<Value> {
    let name = event["hook_event_name"].as_str().filter(|n| ["SessionStart", "UserPromptSubmit"].contains(n))?;
    Some(context_out(name, i18n::ai("map-note")))
}

fn context_out(name: &str, context: &str) -> Value { json!({"hookSpecificOutput": {"hookEventName": name, "additionalContext": context}}) }

/// What each subagent of the session is doing, one file per agent so agents running at once do not overwrite each
/// other: its type, when it started, its last tool, and when it stopped with the start of its answer. Not map data.
fn subagent(data: &Path, sid: &str, name: &str, event: &Value) -> Result<()> {
    let dir = crate::sessions::subagents_dir(data, sid);
    if name == "SessionEnd" { let _ = fs::remove_dir_all(&dir); return Ok(()); }
    let Some(aid) = event["agent_id"].as_str() else { return Ok(()) };
    if name == "SubagentStart" { let_go_stopped(&dir)?; }
    let path = dir.join(format!("{}.json", safe_id(aid)?));
    let mut a = read_json(&path, json!({}))?;
    if let Some(t) = event["agent_type"].as_str() { a["type"] = json!(t); }
    if a.get("started").is_none() { a["started"] = json!(now_ms()); }
    a["at"] = json!(now_ms());
    match name {
        // Started again, or a tool used: running again (another hook can block a stop and send it back to work).
        "SubagentStart" => if let Some(o) = a.as_object_mut() { o.remove("done"); },
        "PreToolUse" | "PostToolUse" => {
            if let Some(o) = a.as_object_mut() { o.remove("done"); }
            if let Some(t) = event["tool_name"].as_str() { a["tool"] = json!(t); }
        }
        "SubagentStop" => {
            a["done"] = json!(now_ms());
            if let Some(m) = event["last_assistant_message"].as_str() { a["last"] = json!(m.chars().take(200).collect::<String>()); }
        }
        _ => {}
    }
    write_json(&path, &a)
}

/// Stopped ones are kept a while for the panel, then let go.
fn let_go_stopped(dir: &Path) -> Result<()> {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        // A file being written (its .tmp) does not parse: it is not one to let go, and no reason to fail.
        if read_json(&e.path(), Value::Null).ok().and_then(|a| a["done"].as_u64()).is_some_and(|t| now_ms().saturating_sub(t) > 600_000) { let _ = fs::remove_file(e.path()); }
    }
    Ok(())
}

/// A task another program runs for the session (`whaybench record SESSION task`), such as a review handed to another
/// agent: no hook tells of it, so the program reports its start, that it still runs (`alive`, before the 30 minutes
/// after which a silent one is no longer shown) and its end itself. Kept and shown as a subagent is.
pub fn task(data: &Path, sid: &str, op: &str, source: &str, id: &str, name: Option<&str>) -> Result<()> {
    let dir = crate::sessions::subagents_dir(data, safe_id(sid)?);
    // Dots are in no id: no two tasks, and no task and subagent, share a file.
    let path = dir.join(format!("task.{}.{}.json", safe_id(source)?, safe_id(id)?));
    let mut a = if op == "start" {
        let_go_stopped(&dir)?;
        json!({"type": name.unwrap_or(source), "source": source, "started": now_ms()})
    } else {
        let mut a = read_json(&path, Value::Null)?;
        if a.is_null() || a.get("done").is_some() { return Err(format!("no task {id} from {source} is running").into()); }
        if op == "done" { a["done"] = json!(now_ms()); }
        a
    };
    a["at"] = json!(now_ms());
    write_json(&path, &a)
}

fn is_shell(tool: &str) -> bool { ["Bash", "shell", "local_shell", "exec_command"].contains(&tool) }

/// The end of a turn: count it once, and keep its answer.
fn stop(data: &Path, a: &Agent, sid: &str, event: &Value, record: &mut Value) -> Result<()> {
    let turn = event.get("turn_id").and_then(Value::as_str);
    let counted = turn.is_some() && record.get("lastCompletedTurn").and_then(Value::as_str) == turn;
    if counted || event.get("stop_hook_active") == Some(&json!(true)) { return Ok(()); }
    map::end_turn(data, sid)?;
    if let Some(turn) = turn {
        record["lastCompletedTurn"] = json!(turn);
        write_json(&data.join("sessions").join(format!("{sid}.json")), record)?;
    }
    let last = event.get("last_assistant_message").and_then(Value::as_str).unwrap_or("");
    // Claude Code's transcript holds the turn's every block of text; the last message alone misses what came before tools.
    let whole = if a.name == "claude" { event.get("transcript_path").and_then(Value::as_str).map(|p| whole_turn(Path::new(p), last)).unwrap_or_default() } else { String::new() };
    let answer = if whole.trim().is_empty() { last.to_string() } else { whole };
    let mut input = json!({"text": answer, "turnId": turn});
    if let Some(p) = read_json(&state_file(data, "prompt", sid), Value::Null)?.as_str() { input["prompt"] = json!(p); }
    if !answer.trim().is_empty() { session_record::answer(data, sid, &input)?; }
    Ok(())
}

/// The text of the turn since the person's last message, from a Claude Code transcript.
pub fn whole_turn(transcript: &Path, last: &str) -> String {
    let asked = |d: &Value| {
        let c = &d["message"]["content"];
        if d["type"] != "user" || d["isMeta"] == true { return false; }
        // A slash command the person gave is written as `<command-name>/…`: it begins a turn too.
        if let Some(s) = c.as_str() { return !s.starts_with('<') || s.contains("<command-name>"); }
        c.as_array().is_some_and(|x| x.iter().any(|b| b["type"] == "text") && !x.iter().any(|b| b["type"] == "tool_result"))
    };
    // A long conversation's file runs to GBs (pictures): its end holds the turn, unless the turn alone is longer. Read
    // all of it and the hook runs out of time before the turn is marked done, and requests wait for the next turn.
    // shortcut: a turn of over 64 MB (many pictures) gives only its last message, raise the limit if that shows.
    let parse = |text: String| -> Vec<Value> { text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect() };
    let mut rows = parse(crate::paths::read_tail(transcript, 2 * 1024 * 1024).unwrap_or_default());
    if !rows.iter().any(asked) { rows = parse(crate::paths::read_tail(transcript, 64 * 1024 * 1024).unwrap_or_default()); }
    let Some(start) = rows.iter().rposition(asked) else { return String::new() };
    let parts: Vec<String> = rows[(start + 1).min(rows.len())..].iter().filter(|d| d["type"] == "assistant")
        .filter_map(|d| d["message"]["content"].as_array().map(|c| c.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect::<String>().trim().to_string()))
        .filter(|t| !t.is_empty()).collect();
    let whole = parts.join("\n\n");
    if whole.is_empty() || whole.ends_with(last.trim()) { whole } else { format!("{whole}\n\n{}", last.trim()) }
}

/// The files a tool call read or changed: (path, "read" | "edit").
fn touched(tool: &str, input: &Value) -> Vec<(String, &'static str)> {
    let path = input.get("file_path").or_else(|| input.get("notebook_path")).and_then(Value::as_str).map(String::from);
    match tool {
        "Read" => path.map(|p| vec![(p, "read")]).unwrap_or_default(),
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => path.map(|p| vec![(p, "edit")]).unwrap_or_default(),
        // Codex changes files with apply_patch: its patch names each file it adds, updates, deletes or moves to.
        "apply_patch" => input.to_string().replace("\\n", "\n").lines()
            .filter_map(|l| ["*** Add File: ", "*** Update File: ", "*** Delete File: ", "*** Move to: "].iter().find_map(|h| l.trim_start_matches('"').strip_prefix(h)))
            .map(|p| (p.trim().trim_end_matches('"').to_string(), "edit")).collect(),
        _ => Vec::new(),
    }
}

/// After a tool: its run time when it was a shell command, the files it read or changed with the node the
/// conversation was on, the edit itself, and the decisions that come with a file read for the first time.
fn after_tool(data: &Path, sid: &str, a: &Agent, tool: &str, event: &Value) -> Result<Option<String>> {
    if is_shell(tool) {
        let from = read_json(&state_file(data, "bash", sid), json!(now_ms()))?.as_u64().unwrap_or(now_ms());
        let file = files_dir(data).join(format!("{sid}.bash.json"));
        let mut runs = read_json(&file, json!([]))?.as_array().cloned().unwrap_or_default();
        runs.push(json!([from, now_ms()]));
        let skip = runs.len().saturating_sub(500);
        write_json(&file, &json!(runs[skip..]))?;
        return Ok(None);
    }
    let input = &event["tool_input"];
    let mut told = None;
    for (path, op) in touched(tool, input) {
        let path = if Path::new(&path).is_absolute() { path } else { Path::new(event["cwd"].as_str().unwrap_or("")).join(&path).to_string_lossy().to_string() };
        let node = map::command(data, sid, None).ok().and_then(|m| m["current"].as_str().map(String::from));
        let file = files_dir(data).join(format!("{sid}.json"));
        let mut touches = read_json(&file, json!([]))?.as_array().cloned().unwrap_or_default();
        touches.push(json!({"path": path, "op": op, "at": now_ms(), "node": node}));
        let skip = touches.len().saturating_sub(1000);
        write_json(&file, &json!(touches[skip..]))?;
        memory::file_touched(data, sid, op, &path, node.as_deref())?;
        if a.name == "claude" && (tool == "Edit" || tool == "Write") {
            let cut = |t: &str| if t.chars().count() > TEXT_KEPT { format!("{}\n…", t.chars().take(TEXT_KEPT).collect::<String>()) } else { t.to_string() };
            let (before, after, whole) = if tool == "Edit" { (input["old_string"].as_str().unwrap_or(""), input["new_string"].as_str().unwrap_or(""), false) }
                else { (event["tool_response"]["originalFile"].as_str().unwrap_or(""), input["content"].as_str().unwrap_or(""), true) };
            let edits_file = files_dir(data).join(format!("{sid}.edits.json"));
            let mut edits = read_json(&edits_file, json!([]))?.as_array().cloned().unwrap_or_default();
            edits.push(json!({"path": path, "at": now_ms(), "node": node, "before": cut(before), "after": cut(after), "whole": whole}));
            let skip = edits.len().saturating_sub(EDITS_KEPT);
            write_json(&edits_file, &json!(edits[skip..]))?;
        }
        if op == "read" {
            let told_file = state_file(data, "decisions", sid);
            let mut seen: Vec<String> = serde_json::from_value(read_json(&told_file, json!([]))?).unwrap_or_default();
            if !seen.contains(&path) {
                seen.push(path.clone());
                write_json(&told_file, &json!(seen))?;
                let lines = decisions_for(data, sid, &path);
                if !lines.is_empty() { told = Some(i18n::ai_f("file-decisions", &[("path", path.clone()), ("lines", lines.join("\n"))])); }
            }
        }
    }
    Ok(told)
}

/// The sessions whose maps this one carries on, itself first.
fn lineage(data: &Path, sid: &str) -> Vec<String> {
    let links = read_json(&data.join("forks").join("inherited.json"), json!({})).unwrap_or(json!({}));
    let mut ids = vec![sid.to_string()];
    while let Some(next) = links[ids.last().unwrap().as_str()].as_str() { if ids.len() > 30 || ids.iter().any(|i| i == next) { break; } ids.push(next.to_string()); }
    ids
}

/// `*` within a name, `**` across folders, `?` one character.
fn glob(pattern: &str, path: &str) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
        match p {
            [] => s.is_empty(),
            [b'*', b'*', rest @ ..] => (0..=s.len()).any(|i| go(rest, &s[i..])),
            [b'*', rest @ ..] => (0..=s.len()).take_while(|i| *i == 0 || s[i - 1] != b'/').any(|i| go(rest, &s[i..])),
            [b'?', rest @ ..] => !s.is_empty() && s[0] != b'/' && go(rest, &s[1..]),
            [c, rest @ ..] => s.first() == Some(c) && go(rest, &s[1..]),
        }
    }
    go(pattern.as_bytes(), path.as_bytes())
}

/// The settled decisions of the branches a file belongs to: attached to a node, or touched while the talk was on it.
pub fn decisions_for(data: &Path, sid: &str, path: &str) -> Vec<String> {
    let ids = lineage(data, sid);
    let mut nodes_of: HashSet<String> = HashSet::new();
    for id in &ids {
        let attached = read_json(&data.join("node-files").join(format!("{id}.json")), json!({})).unwrap_or(json!({}));
        for (node, patterns) in attached.as_object().into_iter().flatten() {
            if patterns.as_array().into_iter().flatten().filter_map(Value::as_str).any(|p| glob(p, path)) { nodes_of.insert(node.clone()); }
        }
        for t in read_json(&files_dir(data).join(format!("{id}.json")), json!([])).unwrap_or(json!([])).as_array().into_iter().flatten() {
            if t["path"] == path && let Some(n) = t["node"].as_str() { nodes_of.insert(n.to_string()); }
        }
    }
    let nodes = map::command(data, sid, None).ok().and_then(|m| m["nodes"].as_array().cloned()).unwrap_or_default();
    let by: HashMap<&str, &Value> = nodes.iter().filter_map(|n| Some((n["id"].as_str()?, n))).collect();
    let decision = |id: &str| by.get(id).is_some_and(|n| !map::is_open(n) && n["kind"] == "conclusion");
    let parent = |id: &str| by.get(id).and_then(|n| n["parent"].as_str()).unwrap_or("").to_string();
    let children = |id: &str| nodes.iter().filter(|c| c["parent"] == id).filter_map(|c| c["id"].as_str().map(String::from)).collect::<Vec<_>>();
    let mut found: Vec<String> = Vec::new();
    let mut add = |id: &str| if decision(id) && !found.iter().any(|f| f == id) { found.push(id.to_string()); };
    for id in &nodes_of {
        if !by.contains_key(id.as_str()) { continue; }
        add(id);
        // Below a top-level branch: its settled children, and its siblings' settled ends (the same part of the work).
        let up = parent(id);
        if by.contains_key(up.as_str()) {
            let mut stack = vec![(id.clone(), 0)];
            while let Some((pid, depth)) = stack.pop() {
                for c in children(&pid) { add(&c); if depth < 4 { stack.push((c, depth + 1)); } }
            }
            if by.contains_key(parent(&up).as_str()) { for c in children(&up) { add(&c); } }
        }
        let mut p = up;
        for _ in 0..10 { if !by.contains_key(p.as_str()) { break; } add(&p); p = parent(&p); }
    }
    found.iter().take(15).map(|id| format!("- {}", by[id.as_str()]["label"].as_str().unwrap_or(""))).collect()
}

/// Files this session read or changed that changed on disk after its last touch, and not while one of its shell
/// commands ran: most likely the person saved them. Each change once: `only` limits it to one file.
fn changed_since(data: &Path, sid: &str, only: Option<&str>) -> Vec<(String, u64)> {
    let mut last: HashMap<String, u64> = HashMap::new();
    for t in read_json(&files_dir(data).join(format!("{sid}.json")), json!([])).unwrap_or(json!([])).as_array().into_iter().flatten() {
        let (Some(p), Some(at)) = (t["path"].as_str(), t["at"].as_u64()) else { continue };
        if only.is_none_or(|o| o == p) { let e = last.entry(p.to_string()).or_default(); *e = (*e).max(at); }
    }
    let runs: Vec<(u64, u64)> = read_json(&files_dir(data).join(format!("{sid}.bash.json")), json!([])).unwrap_or(json!([])).as_array().into_iter().flatten()
        .filter_map(|r| Some((r[0].as_u64()?, r[1].as_u64()?))).collect();
    let told = read_json(&state_file(data, "changes", sid), json!({})).unwrap_or(json!({}));
    let mut out = Vec::new();
    for (path, touched) in last {
        let Ok(at) = fs::metadata(&path).and_then(|m| m.modified()) else { continue };
        let at = at.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let own = runs.iter().any(|(f, t)| at + 500 >= *f && at <= t + 1500);
        if at > touched + 1500 && told[&path].as_u64() != Some(at) && !own { out.push((path, at)); }
    }
    out
}

fn tell_changes(data: &Path, sid: &str, changes: &[(String, u64)]) {
    let file = state_file(data, "changes", sid);
    let mut told = read_json(&file, json!({})).unwrap_or(json!({}));
    for (p, at) in changes { told[p] = json!(at); }
    let _ = write_json(&file, &told);
}

fn clock(ms: u64) -> String { crate::clock::local(ms as i64, "%H:%M:%S") }

/// For the next prompt: files the person changed since the agent read or changed them.
fn changed_files_note(data: &Path, sid: &str) -> Option<String> {
    let changes = changed_since(data, sid, None);
    if changes.is_empty() { return None; }
    tell_changes(data, sid, &changes);
    let lines: Vec<String> = changes.iter().map(|(p, at)| {
        let vim = vim_holding(p).map(|(_, dirty)| format!(", still open in vim{}", if dirty { " with unsaved changes" } else { "" })).unwrap_or_default();
        format!("- {p} (changed at {}{vim})", clock(*at))
    }).collect();
    Some(i18n::ai_f("files-changed", &[("lines", lines.join("\n"))]))
}

/// A file open in vim has a swap file beside it naming vim's pid (bytes 24..28) and whether it has unsaved changes.
fn vim_holding(path: &str) -> Option<(u32, bool)> {
    let p = Path::new(path);
    let (dir, base) = (p.parent()?, p.file_name()?.to_string_lossy().to_string());
    for ext in ["swp", "swo", "swn"] {
        let Ok(b) = fs::read(dir.join(format!(".{base}.{ext}"))) else { continue };
        if b.len() < 28 { continue; }
        let pid = u32::from_le_bytes([b[24], b[25], b[26], b[27]]);
        if pid != 0 && Path::new(&format!("/proc/{pid}")).exists() { return Some((pid, b.get(1007) == Some(&b'U'))); }
    }
    None
}

/// Before an edit: held back when the file changed on disk since the agent's last look, and the first time it is open in vim.
/// Claude Code's edit tools name one file; Codex's apply_patch names every file its patch changes. Both agents take
/// the same refusal (`permissionDecision: deny` with the reason), and the reason is what the agent reads.
fn held_back(data: &Path, sid: &str, _a: &Agent, tool: &str, event: &Value) -> Option<String> {
    // A path in a patch can be relative: it is the one in the agent's folder, as the file records have it.
    let paths: Vec<String> = touched(tool, &event["tool_input"]).into_iter().filter(|(_, how)| *how == "edit").map(|(p, _)| p)
        .map(|p| if Path::new(&p).is_absolute() { p } else { Path::new(event["cwd"].as_str().unwrap_or("")).join(&p).to_string_lossy().to_string() })
        .collect();
    for path in &paths {
        if let Some(change) = changed_since(data, sid, Some(path)).into_iter().next() {
            tell_changes(data, sid, std::slice::from_ref(&change));
            return Some(i18n::ai_f("edit-changed", &[("path", path.to_string()), ("at", clock(change.1))]));
        }
    }
    for path in &paths {
        let Some((pid, dirty)) = vim_holding(path) else { continue };
        let file = state_file(data, "vim", sid);
        let mut warned: Vec<String> = serde_json::from_value(read_json(&file, json!([])).ok()?).unwrap_or_default();
        let key = format!("{path}:{pid}");
        if warned.contains(&key) { continue; }
        warned.push(key);
        let _ = write_json(&file, &json!(warned));
        return Some(i18n::ai_f("edit-in-vim", &[("path", path.to_string()), ("pid", pid.to_string()), ("dirty", (if dirty { "with unsaved changes" } else { "no unsaved changes" }).to_string())]));
    }
    None
}

/// The map in short for a session that took it over: none of the conversation behind it comes along.
pub fn carried_summary(m: &Value, from: &str) -> String {
    let nodes: Vec<&Value> = m["nodes"].as_array().into_iter().flatten().collect();
    let by: HashMap<&str, &Value> = nodes.iter().filter_map(|n| Some((n["id"].as_str()?, *n))).collect();
    let mut path = Vec::new();
    let mut at = m["current"].as_str().and_then(|c| by.get(c));
    while let Some(n) = at { if path.len() > 50 { break; } path.insert(0, n["label"].as_str().unwrap_or("").to_string()); at = n["parent"].as_str().and_then(|p| by.get(p)); }
    let pick = |f: &dyn Fn(&Value) -> bool, cap: usize| { let v: Vec<&&Value> = nodes.iter().filter(|n| f(n)).collect(); let skip = v.len().saturating_sub(cap); v[skip..].iter().map(|n| {
        let why = n["detail"].as_str().or(n["reason"].as_str()).map(|r| format!(" (reason: {})", r.split(['.', '\n']).next().unwrap_or("").trim())).unwrap_or_default();
        format!("- {}{why}", n["label"].as_str().unwrap_or("")) }).collect::<Vec<_>>().join("\n") };
    let state = |n: &Value| n["state"].as_str().unwrap_or("").to_string();
    let parts = [
        i18n::ai_f("carried-head", &[("from", from.to_string())]),
        if path.is_empty() { String::new() } else { i18n::ai_f("carried-position", &[("path", path.join(" › "))]) },
        Some(pick(&|n| map::is_open(n) && state(n) != "plan" && state(n) != "doing", 20)).filter(|l| !l.is_empty()).map(|l| i18n::ai_f("carried-open", &[("lines", l)])).unwrap_or_default(),
        Some(pick(&|n| map::is_open(n) && state(n) == "plan", 10)).filter(|l| !l.is_empty()).map(|l| i18n::ai_f("carried-later", &[("lines", l)])).unwrap_or_default(),
        Some(pick(&|n| !map::is_open(n) && n["kind"] == "conclusion", 20)).filter(|l| !l.is_empty()).map(|l| i18n::ai_f("carried-decided", &[("lines", l)])).unwrap_or_default(),
    ];
    parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n")
}

/// A conversation forked from another (Codex: `codex fork`, `/fork`) takes the map it branched from, as a new
/// conversation from a map does; the other goes on with its own. Codex names the source in the first `session_meta`
/// of the new transcript (`forked_from_id`), written before the start hook runs.
fn fork_in(data: &Path, sid: &str, event: &Value) -> Option<String> {
    use std::io::BufRead;
    let file = fs::File::open(event["transcript_path"].as_str()?).ok()?;
    // Only the first, this session's own: copied history further down can hold its ancestors' metadata.
    let meta = std::io::BufReader::new(file).lines().take(20).map_while(std::result::Result::ok)
        .filter_map(|l| serde_json::from_str::<Value>(&l).ok()).find(|r| r["type"] == "session_meta")?;
    if meta["payload"]["id"].as_str() != Some(sid) { return None; }
    let from = meta["payload"]["forked_from_id"].as_str().filter(|f| *f != sid)?.to_string();
    if !map_is_empty(data, sid) { return None; }
    let source = read_json(&data.join(format!("{}.json", safe_id(&from).ok()?)), Value::Null).ok()?;
    if source["nodes"].as_array().is_none_or(Vec::is_empty) { return None; }
    crate::map_tool::call(data, sid, &json!({"inherit": from})).ok()?;
    Some(carried_summary(&map::command(data, sid, None).ok()?, &i18n::ai_f("carried-session", &[("id", from.chars().take(8).collect())])))
}

fn map_is_empty(data: &Path, sid: &str) -> bool {
    map::command(data, sid, None).ok().and_then(|m| m["nodes"].as_array().map(Vec::is_empty)).unwrap_or(true)
}

/// A tab started from another map (`WHAYBENCH_MAP_FROM`: a saved map's file, or a session id): it becomes this
/// session's map. The program's first prompt (`WHAYBENCH_MAP_PROMPT`) goes to the tab with the summary, for the
/// relay to type; without one the summary is told at the start.
fn carry_in(data: &Path, sid: &str) -> Option<String> {
    let from = std::env::var("WHAYBENCH_MAP_FROM").ok().filter(|f| !f.is_empty())?;
    if !map_is_empty(data, sid) { return None; }
    // Passed on as the main map panel showed it: the screen itself is what the agent works from.
    let mut screen = None;
    let label = if from.starts_with('/') {
        let body = map::view_file(data, Path::new(&from)).ok()?;
        if body["nodes"].as_array().is_none_or(Vec::is_empty) { return None; }
        // A part of a session's map passed on in a display style keeps where that conversation was.
        if body.get("style").is_some() {
            map::take_over(data, sid, &body).ok()?;
            if body["partial"] != false { let _ = crate::paths::write_atomic(&crate::memory::part_carried(data, sid), body["style"].as_str().unwrap_or("")); }
        } else { map::start_from(data, sid, &body).ok()?; }
        match (body["from"].as_str(), body["screen"].as_str()) {
            (Some(source), Some(text)) => {
                screen = Some(i18n::ai_f("carried-screen", &[("style", body["style"].as_str().unwrap_or("").to_string()), ("screen", text.to_string()), ("source", source.to_string())]));
                i18n::ai_f("carried-session", &[("id", source.chars().take(8).collect())])
            }
            _ => format!("imported map '{}'", body["title"].as_str().unwrap_or(&from)),
        }
    } else {
        let source = read_json(&data.join(format!("{}.json", safe_id(&from).ok()?)), Value::Null).ok()?;
        source.get("nodes")?;
        crate::map_tool::call(data, sid, &json!({"inherit": from})).ok()?;
        i18n::ai_f("carried-session", &[("id", from.chars().take(8).collect())])
    };
    let summary = match screen {
        Some(screen) => format!("{}\n\n{screen}", i18n::ai_f("carried-head", &[("from", label)])),
        None => carried_summary(&map::command(data, sid, None).ok()?, &label),
    };
    match std::env::var("WHAYBENCH_MAP_PROMPT").ok().filter(|p| !p.is_empty()) {
        // No tab to type it in yet: the summary is told at the start instead.
        Some(asked) if crate::sessions::queue_prompt(&crate::paths::Data::new(data.to_path_buf()), sid, &format!("{asked}\n\n{summary}")) => None,
        _ => Some(summary),
    }
}

/// The relay saw /rewind: the next prompt asks the agent to set the map straight.
pub fn note_rewind(data: &Path, sid: &str) { let _ = write_json(&state_file(data, "rewound", sid), &json!(now_ms())); }

/// One process: its name, parent and start time (`/proc/<pid>/stat`).
fn proc_stat(pid: u32) -> Option<(String, u32, u64)> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (open, close) = (text.find('(')?, text.rfind(')')?);
    let rest: Vec<&str> = text[close + 1..].split_whitespace().collect();
    Some((text[open + 1..close].to_string(), rest.get(1)?.parse().ok()?, rest.get(19)?.parse().ok()?))
}

/// What stands between an agent and what it runs, or a program and the agent that ran it. python3: an agent add-on's
/// hook script that turns the agent's events into the ones `whaybench hook` reads (Antigravity's).
const SHELLS: [&str; 7] = ["sh", "bash", "dash", "zsh", "env", "timeout", "python3"];

/// The agent this program runs under: the nearest process above it that is not a shell. A hook runs through a
/// shell, the MCP server straight from the agent, so both arrive at the same process. Its id and start time
/// (an id can be used again later).
pub fn agent_process() -> Option<(u32, u64)> {
    let mut pid = std::os::unix::process::parent_id();
    for _ in 0..8 {
        let (comm, parent, start) = proc_stat(pid)?;
        if !SHELLS.contains(&comm.as_str()) { return Some((pid, start)); }
        pid = parent;
    }
    None
}

/// Whether the agent this hook runs under is the one tab `tab` runs, not one another agent started there: no other
/// agent (a process whose hooks noted it) stands between it and the tab's program. A launcher that is no agent (a
/// node wrapper) does not count; where the tab's program is not seen (a Briefsafe's container) it is taken as the tab's.
/// The tab's program is told by the variable it gives its agent, else by its note (in the host's root only).
fn agent_runs_tab(data: &Path, tab: &str) -> bool {
    let file = crate::sessions::tab_file(&crate::paths::Data::new(data.to_path_buf()), tab);
    let noted = || read_json(&file, Value::Null).ok().and_then(|v| v["pid"].as_u64()).map(|p| p as u32);
    let Some(relay) = std::env::var("WHAYBENCH_TAB_PID").ok().and_then(|p| p.parse().ok()).or_else(noted) else { return true };
    if !Path::new(&format!("/proc/{relay}")).exists() { return true; }
    let noted = |pid: u32| proc_stat(pid).is_some_and(|(_, _, start)| read_json(&agent_file(data, pid), Value::Null).is_ok_and(|v| v["start"].as_u64() == Some(start)));
    agent_process().is_none_or(|(agent, _)| !agent_between(agent, relay, noted))
}

/// Whether a process `is_agent` says is one stands above `pid` before `top` (looked at up to twelve levels).
fn agent_between(pid: u32, top: u32, is_agent: impl Fn(u32) -> bool) -> bool {
    let Some((_, mut up, _)) = proc_stat(pid) else { return false };
    for _ in 0..12 {
        if up == top || up <= 1 { return false; }
        if is_agent(up) { return true; }
        let Some((_, parent, _)) = proc_stat(up) else { return false };
        up = parent;
    }
    false
}

fn agent_file(data: &Path, pid: u32) -> std::path::PathBuf { data.join("cache").join("agent-process").join(format!("{pid}.json")) }

fn note_agent_process(data: &Path, sid: &str) {
    let Some((pid, start)) = agent_process() else { return };
    let _ = write_json(&agent_file(data, pid), &json!({"session": sid, "start": start}));
    // A note outlives its process; a week on, nothing asks for it.
    let week = std::time::Duration::from_secs(7 * 86_400);
    for f in fs::read_dir(data.join("cache").join("agent-process")).into_iter().flatten().flatten() {
        if f.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > week) { let _ = fs::remove_file(f.path()); }
    }
}

/// The session of the agent this program runs under, as its hooks last noted it.
pub fn session_of_agent(data: &Path) -> Option<String> {
    let (pid, start) = agent_process()?;
    let noted = read_json(&agent_file(data, pid), Value::Null).ok()?;
    (noted["start"].as_u64() == Some(start)).then(|| noted["session"].as_str().map(String::from)).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(sid: &str, name: &str, extra: Value) -> Value {
        let mut e = json!({"session_id": sid, "hook_event_name": name, "cwd": "/w"});
        for (k, v) in extra.as_object().unwrap() { e[k] = v.clone(); }
        e
    }

    #[test]
    fn a_turn_past_the_last_2_mb_is_read_from_a_bounded_end() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("t.jsonl");
        let row = |v: Value| v.to_string() + "\n";
        let said = |t: &str| row(json!({"type": "assistant", "message": {"content": [{"type": "text", "text": t}]}}));
        let picture = row(json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": "x".repeat(3 << 20)}]}}));
        let asked = row(json!({"type": "user", "message": {"content": "question"}}));
        fs::write(&file, said("old turn") + &asked + &said("first") + &picture + &said("last")).unwrap();
        assert_eq!(whole_turn(&file, "last"), "first\n\nlast", "the person's message is found past 2 MB");
        let command = row(json!({"type": "user", "message": {"content": "<command-name>/review</command-name>"}}));
        fs::write(&file, said("old turn") + &command + &said("first") + &said("last")).unwrap();
        assert_eq!(whole_turn(&file, "last"), "first\n\nlast", "a turn begun with a slash command");
        fs::write(&file, said("no question in this file")).unwrap();
        assert_eq!(whole_turn(&file, "x"), "", "none found: the caller keeps the last message");
    }

    #[test]
    fn an_agent_started_inside_a_tabs_agent_is_not_the_tabs() {
        let me = std::process::id();
        let mut direct = std::process::Command::new("sleep").arg("5").spawn().unwrap();
        let mut wrapped = std::process::Command::new("python3").args(["-c", "import subprocess; subprocess.run(['sleep', '5'])"]).spawn().unwrap();
        // The wrapper's child, once it has started it (a slow machine takes a while).
        let child = |p: u32| fs::read_to_string(format!("/proc/{p}/task/{p}/children")).ok()?.split_whitespace().next()?.parse::<u32>().ok();
        let mut inner = None;
        for _ in 0..100 { inner = child(wrapped.id()); if inner.is_some() { break; } std::thread::sleep(std::time::Duration::from_millis(50)); }
        let inner = inner.expect("the wrapper started its child");
        assert!(!agent_between(direct.id(), me, |_| true), "run by the tab's program");
        assert!(!agent_between(inner, me, |_| false), "through a launcher that is no agent");
        assert!(agent_between(inner, me, |p| p == wrapped.id()), "inside another agent");
        for c in [&mut direct, &mut wrapped] { let _ = c.kill(); let _ = c.wait(); }
    }

    #[test]
    fn a_compacted_conversation_gets_its_open_nodes_back_once() {
        let dir = tempfile::tempdir().unwrap();
        let a = Agent { name: crate::agents::CLAUDE, tab: None, inside: false };
        map::command(dir.path(), "s", Some(json!({"upsert": [{"id": "t", "label": "Topic"}, {"id": "q", "label": "Which?", "parent": "t"},
            {"id": "old", "label": "Settled", "parent": "t", "state": "done"}], "current": "q"}))).unwrap();
        let ctx = |source: &str| run(dir.path(), &a, &ev("s", "SessionStart", json!({"source": source}))).unwrap()["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_string();
        let after = ctx("compact");
        assert!(after.contains("◇ Topic [t]") && after.contains("● Which? [q]") && !after.contains("Settled"), "{after}");
        assert!(!ctx("resume").contains("Which? [q]"), "a resumed conversation still has its ids");
    }

    #[test]
    fn a_failed_start_or_prompt_still_has_the_map_note() {
        let note = fallback(&ev("s", "UserPromptSubmit", json!({}))).unwrap();
        assert_eq!(note["hookSpecificOutput"]["additionalContext"], i18n::ai("map-note").to_string());
        assert!(fallback(&ev("s", "Stop", json!({}))).is_none());
    }

    #[test]
    fn a_turn_whose_end_could_not_be_kept_is_over_all_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let a = Agent { name: crate::agents::CLAUDE, tab: None, inside: false };
        for name in ["SessionStart", "UserPromptSubmit"] { run(dir.path(), &a, &ev("s", name, json!({"prompt": "hi"}))).unwrap(); }
        // Its answers folder cannot be written to: a file is in its place.
        let _ = fs::remove_dir_all(dir.path().join("answers"));
        fs::write(dir.path().join("answers"), "").unwrap();
        assert!(run(dir.path(), &a, &ev("s", "Stop", json!({"last_assistant_message": "x"}))).is_err());
        let d = crate::paths::Data::new(dir.path().to_path_buf());
        assert_eq!(crate::sessions::state_of(&d, "s").as_deref(), Some("done"));
    }

    #[test]
    fn an_answer_is_kept_with_its_own_question_even_a_request() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let a = Agent { name: "codex", tab: None, inside: true };
        let sid = "s-ask";
        let ev = |name: &str, extra: Value| { let mut e = json!({"session_id": sid, "hook_event_name": name, "cwd": "w"}); for (k, v) in extra.as_object().unwrap() { e[k] = v.clone(); } e };
        crate::addons::install_bundled(&crate::paths::Data::new(data.to_path_buf()));
        run(data, &a, &ev("UserPromptSubmit", json!({"prompt": "install it"}))).unwrap();
        run(data, &a, &ev("Stop", json!({"last_assistant_message": "installed", "turn_id": "t1"}))).unwrap();
        run(data, &a, &ev("UserPromptSubmit", json!({"prompt": "[from another session] does read work?"}))).unwrap();
        run(data, &a, &ev("Stop", json!({"last_assistant_message": "it works", "turn_id": "t2"}))).unwrap();
        let log = fs::read_to_string(data.join("answer-log/s-ask.jsonl")).unwrap();
        let rows: Vec<Value> = log.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!((rows[0]["prompt"].as_str(), rows[1]["prompt"].as_str()), (Some("install it"), Some("[from another session] does read work?")));
        assert_eq!(read_json(&data.join("sessions/s-ask.json"), Value::Null).unwrap()["lastPrompt"], "install it", "the list still leaves requests out");
    }

    #[test]
    fn a_codex_patch_on_a_file_the_person_changed_is_held_back_once() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let a = Agent { name: "codex", tab: None, inside: true };
        let sid = "s-patch";
        // The patch names the file relative to the agent's folder, as Codex may.
        let ev = |name: &str, extra: Value| { let mut e = json!({"session_id": sid, "hook_event_name": name, "cwd": data}); for (k, v) in extra.as_object().unwrap() { e[k] = v.clone(); } e };
        crate::addons::install_bundled(&crate::paths::Data::new(data.to_path_buf()));
        let file = data.join("g.rs");
        fs::write(&file, "x").unwrap();
        let patch = json!({"tool_name": "apply_patch", "tool_input": {"command": "*** Begin Patch\n*** Update File: g.rs\n@@\n-x\n+y\n*** End Patch"}});
        run(data, &a, &ev("PostToolUse", patch.clone())).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1600));
        fs::write(&file, "person").unwrap();
        let held = run(data, &a, &ev("PreToolUse", patch.clone())).unwrap();
        assert_eq!(held["hookSpecificOutput"]["permissionDecision"], "deny", "{held}");
        let why = held["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap();
        assert!(why.contains("was changed on disk") && why.contains("Keep what the person changed"), "{why}");
        assert_eq!(run(data, &a, &ev("PreToolUse", patch)).unwrap(), json!({}), "told once; the patch made again goes through");
    }

    #[test]
    fn a_claude_session_is_recorded_told_and_kept_from_clashing() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let a = Agent { name: "claude", tab: Some("t1"), inside: true };
        let sid = "aaaaaaaa-0000-0000-0000-000000000001";
        let start = run(data, &a, &ev(sid, "SessionStart", json!({"source": "startup"}))).unwrap();
        let told = start["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
        assert!(told.contains("call the context_map tool") && told.contains("view panel beside this conversation"), "{told}");
        run(data, &a, &ev(sid, "UserPromptSubmit", json!({"prompt": "/clear"}))).unwrap();
        assert!(read_json(&data.join("sessions").join(format!("{sid}.json")), Value::Null).unwrap().get("firstPrompt").is_none(), "commands are not what was asked");
        // Another agent's message is what was asked (it reaches only a conversation shown in a tab).
        let typed = format!("{} does read work?", crate::i18n::ai_f("typed-from-session", &[("session", "Codex 01a21a7e".into())]));
        let first = |sid: &str| read_json(&data.join("sessions").join(format!("{sid}.json")), Value::Null).unwrap()["firstPrompt"].clone();
        run(data, &a, &ev(sid, "UserPromptSubmit", json!({"prompt": typed}))).unwrap();
        assert_eq!(first(sid), json!("Codex 01a21a7e: does read work?"), "said who sent it");
        let bracket = "aaaaaaaa-0000-0000-0000-000000000008";
        run(data, &a, &ev(bracket, "UserPromptSubmit", json!({"prompt": typed.replace("does", "[Bug] does")}))).unwrap();
        assert_eq!(first(bracket), json!("Codex 01a21a7e: [Bug] does read work?"), "its own '[' is kept");
        let pasted = "aaaaaaaa-0000-0000-0000-000000000007";
        run(data, &a, &ev(pasted, "UserPromptSubmit", json!({"prompt": format!("<pasted_content id=\"7bc2\">\n{typed}\nmore</pasted_content>")}))).unwrap();
        assert_eq!(first(pasted), json!("Codex 01a21a7e: does read work? more"), "a long one, pasted");
        let attached = "aaaaaaaa-0000-0000-0000-000000000009";
        run(data, &Agent { tab: None, ..a }, &ev(attached, "UserPromptSubmit", json!({"prompt": typed}))).unwrap();
        assert_eq!(first(attached), json!("Codex 01a21a7e: does read work?"), "a process run without the tab's variable (attached after /background)");
        // A decision attached to the files of a branch comes with the first read of such a file.
        map::command(data, sid, Some(json!({"upsert": [{"id": "t", "label": "App"}, {"id": "b", "parent": "t", "label": "Store"}, {"id": "d", "parent": "b", "label": "Store → SQLite", "kind": "conclusion", "state": "done"}], "current": "b"}))).unwrap();
        let file = data.join("f.rs");
        fs::write(&file, "x").unwrap();
        let path = file.to_string_lossy().to_string();
        write_json(&data.join("node-files").join(format!("{sid}.json")), &json!({"b": [format!("{}/*.rs", data.display())]})).unwrap();
        let read = |r: &Agent| run(data, r, &ev(sid, "PostToolUse", json!({"tool_name": "Read", "tool_input": {"file_path": path}}))).unwrap();
        let first = read(&a);
        assert!(first["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("- Store → SQLite"), "{first}");
        assert_eq!(read(&a), json!({}), "told once per file");
        let touches = read_json(&data.join("files").join(format!("{sid}.json")), json!([])).unwrap();
        assert_eq!((touches[0]["op"].as_str(), touches[0]["node"].as_str()), (Some("read"), Some("b")));
        // Changed on disk after the read, not by a shell command of the agent: the next edit is held back once.
        std::thread::sleep(std::time::Duration::from_millis(1600));
        fs::write(&file, "person").unwrap();
        let edit = ev(sid, "PreToolUse", json!({"tool_name": "Edit", "tool_input": {"file_path": path, "old_string": "x", "new_string": "y"}}));
        let held = run(data, &a, &edit).unwrap();
        assert_eq!(held["hookSpecificOutput"]["permissionDecision"], "deny");
        assert!(held["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap().contains("was changed on disk"));
        assert_eq!(run(data, &a, &edit).unwrap(), json!({}), "the same change is told once");
        // Open in vim: held back the first time only.
        let mut swap = vec![0u8; 1008];
        swap[24..28].copy_from_slice(&std::process::id().to_le_bytes());
        swap[1007] = b'U';
        fs::write(data.join(".f.rs.swp"), swap).unwrap();
        assert!(run(data, &a, &edit).unwrap()["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap().contains("open in vim"));
        assert_eq!(run(data, &a, &edit).unwrap(), json!({}));
        run(data, &a, &ev(sid, "PostToolUse", json!({"tool_name": "Edit", "tool_input": {"file_path": path, "old_string": "x", "new_string": "y"}}))).unwrap();
        assert_eq!(read_json(&data.join("files").join(format!("{sid}.edits.json")), json!([])).unwrap()[0]["after"], "y");
        // The turn's whole text comes from the transcript, not only its last block.
        let transcript = data.join("t.jsonl");
        fs::write(&transcript, [json!({"type": "user", "message": {"content": "do it"}}), json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "First part."}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result"}]}}), json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Done."}]}})]
            .iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n")).unwrap();
        run(data, &a, &ev(sid, "Stop", json!({"transcript_path": transcript, "last_assistant_message": "Done."}))).unwrap();
        let answer = read_json(&data.join("answers").join(format!("{sid}.json")), Value::Null).unwrap();
        assert!(answer.to_string().contains("First part.\\n\\nDone."), "{answer}");
    }

    #[test]
    fn a_session_the_person_ended_stays_ended() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let a = Agent { name: "claude", tab: Some("t1"), inside: true };
        let sid = "aaaaaaaa-0000-0000-0000-000000000002";
        run(data, &a, &ev(sid, "SessionStart", json!({}))).unwrap();
        let d = crate::paths::Data::new(data.to_path_buf());
        crate::sessions::mark_ended(&d, sid);
        for name in ["Stop", "SessionEnd"] { run(data, &a, &ev(sid, name, json!({}))).unwrap(); }
        assert_eq!(read_json(&data.join("sessions").join(format!("{sid}.json")), Value::Null).unwrap()["ended"], true, "the end does not undo the person's end");
        run(data, &a, &ev(sid, "UserPromptSubmit", json!({"prompt": "again"}))).unwrap();
        assert!(read_json(&data.join("sessions").join(format!("{sid}.json")), Value::Null).unwrap().get("ended").is_none(), "talked to again: active");
    }

    #[test]
    fn a_tab_started_from_a_map_takes_it_once() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let a = Agent { name: "claude", tab: None, inside: true };
        let from = "aaaaaaaa-0000-0000-0000-00000000000f";
        map::command(data, from, Some(json!({"upsert": [{"id": "t", "label": "Kept"}]}))).unwrap();
        // shortcut: the process environment is shared by the tests; only this test sets the variable.
        unsafe { std::env::set_var("WHAYBENCH_MAP_FROM", from) };
        let (first, cleared) = ("aaaaaaaa-0000-0000-0000-0000000000a1", "aaaaaaaa-0000-0000-0000-0000000000a2");
        run(data, &a, &ev(first, "SessionStart", json!({"source": "startup"}))).unwrap();
        run(data, &a, &ev(cleared, "SessionStart", json!({"source": "clear"}))).unwrap();
        unsafe { std::env::remove_var("WHAYBENCH_MAP_FROM") };
        assert!(!map_is_empty(data, first), "the tab's first session takes the map");
        assert!(map_is_empty(data, cleared), "/clear in the same process does not take it again");
    }

    #[test]
    fn the_session_is_found_by_the_agent_process() {
        let dir = tempfile::tempdir().unwrap();
        assert!(agent_process().is_some(), "a process above the tests");
        assert_eq!(session_of_agent(dir.path()), None);
        note_agent_process(dir.path(), "s1");
        assert_eq!(session_of_agent(dir.path()).as_deref(), Some("s1"), "a hook and the MCP server under the same agent agree");
    }

    #[test]
    fn codex_patches_name_their_files_and_globs_match_folders() {
        let patch = json!({"input": "*** Begin Patch\n*** Update File: src/a.rs\n@@\n*** Add File: b.md\n*** End Patch"});
        assert_eq!(touched("apply_patch", &patch), vec![("src/a.rs".to_string(), "edit"), ("b.md".to_string(), "edit")]);
        let moved = json!({"input": "*** Begin Patch\n*** Update File: a.rs\n*** Move to: b.rs\n*** End Patch"});
        assert_eq!(touched("apply_patch", &moved), vec![("a.rs".to_string(), "edit"), ("b.rs".to_string(), "edit")], "the file moved onto is changed too");
        assert!(glob("/w/src/**", "/w/src/a/b.rs") && glob("/w/*.rs", "/w/a.rs") && !glob("/w/*.rs", "/w/a/b.rs") && glob("a?c", "abc"));
    }

    #[test]
    fn only_a_notification_that_asks_the_person_marks_the_session_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let a = Agent { name: crate::agents::CLAUDE, tab: None, inside: false };
        let d = crate::paths::Data { root: dir.path().to_path_buf() };
        let after = |kind: Option<&str>| {
            run(dir.path(), &a, &ev("s", "UserPromptSubmit", json!({"prompt": "go"}))).unwrap();
            let extra = kind.map(|k| json!({"notification_type": k, "message": "m"})).unwrap_or_else(|| json!({"message": "m"}));
            run(dir.path(), &a, &ev("s", "Notification", extra)).unwrap();
            crate::sessions::state_of(&d, "s").unwrap()
        };
        assert_eq!(after(Some("permission_prompt")), "waiting");
        assert_eq!(after(Some("agent_needs_input")), "waiting");
        assert_eq!(after(None), "waiting", "an add-on's notification has no type");
        assert_eq!(after(Some("auth_success")), "working", "signing in asks nothing");
        assert_eq!(after(Some("agent_completed")), "working");
        assert_eq!(after(Some("idle_prompt")), "done", "idle settles a turn that ended without a stop");
        run(dir.path(), &a, &ev("s", "UserPromptSubmit", json!({"prompt": "go"}))).unwrap();
        // The turn's own card goes with it; a held-back question and a subagent's card wait on.
        let cards = [("s-1-1-1", json!({})), ("s-1-1-2", json!({"via": "prompt"})), ("s-1-1-3", json!({"subagent": "a1"}))];
        for (id, more) in &cards {
            let mut r = json!({"id": id, "session": "s"});
            r.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            write_json(&crate::ask::request_file(dir.path(), id), &r).unwrap();
        }
        run(dir.path(), &a, &ev("s", "Interrupt", json!({"source": "user", "reason": "stop", "via": "terminal"}))).unwrap();
        let left: Vec<bool> = cards.iter().map(|(id, _)| crate::ask::request_file(dir.path(), id).exists()).collect();
        assert_eq!(left, [false, true, true], "Esc takes the turn's card away, not a held question or a subagent's");
        assert_eq!(crate::sessions::state_of(&d, "s").unwrap(), "done", "Esc settles the turn at once: the input panel's text goes in");
    }

    #[test]
    fn a_subagent_is_followed_without_ending_the_session_turn() {
        let dir = tempfile::tempdir().unwrap();
        let a = Agent { name: crate::agents::CLAUDE, tab: None, inside: false };
        let d = crate::paths::Data { root: dir.path().to_path_buf() };
        let sub = |name: &str, extra: Value| {
            let mut e = json!({"agent_id": "a1", "agent_type": "Explore"});
            for (k, v) in extra.as_object().unwrap() { e[k] = v.clone(); }
            run(dir.path(), &a, &ev("s", name, e)).unwrap();
        };
        run(dir.path(), &a, &ev("s", "UserPromptSubmit", json!({"prompt": "go"}))).unwrap();
        sub("SubagentStart", json!({}));
        sub("PreToolUse", json!({"tool_name": "Grep", "tool_input": {}}));
        let running = crate::sessions::subagents_running(&d, "s");
        assert_eq!((running.len(), running[0]["type"].as_str(), running[0]["tool"].as_str()), (1, Some("Explore"), Some("Grep")));
        run(dir.path(), &a, &ev("s", "PreToolUse", json!({"tool_name": "Read", "tool_input": {}}))).unwrap();
        assert_eq!(crate::sessions::subagents_running(&d, "s")[0]["tool"], "Grep", "the session's own tools are not the subagent's");
        sub("SubagentStop", json!({"last_assistant_message": "Found it."}));
        assert!(crate::sessions::subagents_running(&d, "s").is_empty());
        sub("PreToolUse", json!({"tool_name": "Read", "tool_input": {}}));
        assert_eq!(crate::sessions::subagents_running(&d, "s").len(), 1, "a stop another hook blocked: it works on");
        sub("SubagentStop", json!({}));
        sub("SubagentStart", json!({}));
        assert_eq!(crate::sessions::subagents_running(&d, "s").len(), 1, "started again under the same id");
        sub("SubagentStop", json!({}));
        assert_eq!(crate::sessions::state_of(&d, "s").as_deref(), Some("working"), "a subagent's stop is not the turn's");
        run(dir.path(), &a, &ev("s", "Stop", json!({}))).unwrap();
        sub("PostToolUse", json!({"tool_name": "Read", "tool_input": {}}));
        assert_eq!(crate::sessions::state_of(&d, "s").as_deref(), Some("done"), "a background subagent after the turn is no new turn");
        run(dir.path(), &a, &ev("s", "SessionEnd", json!({}))).unwrap();
        assert!(!crate::sessions::subagents_dir(dir.path(), "s").exists());
    }

    #[test]
    fn a_task_run_elsewhere_is_shown_as_a_subagent() {
        let dir = tempfile::tempdir().unwrap();
        let d = crate::paths::Data { root: dir.path().to_path_buf() };
        assert!(task(dir.path(), "s", "done", "codex-ask", "1", None).is_err(), "ending one never started");
        task(dir.path(), "s", "start", "codex-ask", "1", Some("codex")).unwrap();
        task(dir.path(), "s", "start", "codex-ask", "2", Some("codex")).unwrap();
        task(dir.path(), "s", "start", "codex", "ask-1", None).unwrap();
        let running = crate::sessions::subagents_running(&d, "s");
        assert_eq!((running.len(), running[0]["type"].as_str()), (3, Some("codex")), "codex-ask 1 and codex ask-1 are two");
        let file = crate::sessions::subagents_dir(dir.path(), "s").join("task.codex-ask.2.json");
        let mut old = read_json(&file, Value::Null).unwrap();
        old["at"] = json!(now_ms() - 1_900_000);
        write_json(&file, &old).unwrap();
        assert_eq!(crate::sessions::subagents_running(&d, "s").len(), 2, "silent for over 30 minutes: not shown");
        task(dir.path(), "s", "alive", "codex-ask", "2", None).unwrap();
        assert_eq!(crate::sessions::subagents_running(&d, "s").len(), 3, "alive again");
        task(dir.path(), "s", "done", "codex-ask", "1", None).unwrap();
        assert_eq!(crate::sessions::subagents_running(&d, "s").len(), 2);
        assert!(task(dir.path(), "s", "alive", "codex-ask", "1", None).is_err(), "a done one does not come back");
        assert!(task(dir.path(), "s", "start", "../x", "1", None).is_err(), "names make a file name");
        assert!(task(dir.path(), "/tmp/x", "start", "a", "1", None).is_err(), "so does the session");
    }

    #[test]
    fn claude_code_is_given_the_maps_name_and_a_persons_name_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let a = Agent { name: crate::agents::CLAUDE, tab: None, inside: false };
        let d = crate::paths::Data::new(dir.path().to_path_buf());
        let named = |e: Value| run(dir.path(), &a, &e).unwrap()["hookSpecificOutput"].get("sessionTitle").and_then(Value::as_str).map(String::from);
        assert_eq!(named(ev("s", "SessionStart", json!({"source": "startup"}))), None, "no map yet: Claude Code's own name");
        map::command(dir.path(), "s", Some(json!({"upsert": [{"id": "t", "label": "Store choice"}], "current": "t"}))).unwrap();
        assert_eq!(named(ev("s", "UserPromptSubmit", json!({"prompt": "go"}))).as_deref(), Some("Store choice"));
        assert_eq!(named(ev("s", "UserPromptSubmit", json!({"prompt": "on"}))), None, "sent once");
        assert_eq!(named(ev("s", "SessionStart", json!({"source": "resume", "session_title": "Store choice"}))), None, "already its name");
        // The person renames it in Claude Code: kept, shown, not sent over.
        assert_eq!(named(ev("s", "SessionStart", json!({"source": "resume", "session_title": "my db work"}))), None);
        assert_eq!(crate::sessions::session_name(&d, "s"), "my db work");
        map::command(dir.path(), "s", Some(json!({"upsert": [{"id": "t", "label": "Store → SQLite"}]}))).unwrap();
        assert_eq!(named(ev("s", "UserPromptSubmit", json!({"prompt": "more"}))), None, "the person's name stays");
    }
    #[test]
    fn a_name_is_not_taken_for_the_persons_where_claude_code_carried_or_reshaped_it() {
        let dir = tempfile::tempdir().unwrap();
        let a = Agent { name: crate::agents::CLAUDE, tab: None, inside: false };
        let d = crate::paths::Data::new(dir.path().to_path_buf());
        let named = |e: Value| run(dir.path(), &a, &e).unwrap()["hookSpecificOutput"].get("sessionTitle").and_then(Value::as_str).map(String::from);
        let by_person = |s: &str| crate::sessions::record_of(&d, s).and_then(|r| r.get("titleByPerson").cloned());
        // A moved conversation's new number starts with the carried name, and no map or record yet.
        assert_eq!(named(ev("f", "SessionStart", json!({"source": "fork", "session_title": "Store choice (2)"}))), None);
        assert_eq!(named(ev("f", "UserPromptSubmit", json!({"prompt": "go", "session_title": "Store choice (2)"}))), None);
        assert!(by_person("f").is_none(), "carried, not the person's");
        // After a compaction Claude Code ignores a name: none is sent or noted.
        map::command(dir.path(), "c", Some(json!({"upsert": [{"id": "t", "label": "A"}], "current": "t"}))).unwrap();
        assert_eq!(named(ev("c", "UserPromptSubmit", json!({"prompt": "go"}))).as_deref(), Some("A"));
        map::command(dir.path(), "c", Some(json!({"upsert": [{"id": "t", "label": "B"}]}))).unwrap();
        assert_eq!(named(ev("c", "SessionStart", json!({"source": "compact", "session_title": "A"}))), None);
        assert_eq!(named(ev("c", "UserPromptSubmit", json!({"prompt": "on", "session_title": "A"}))).as_deref(), Some("B"), "still ours: sent after all");
        // A topic with a line break comes back as Claude Code keeps it.
        map::command(dir.path(), "n", Some(json!({"upsert": [{"id": "t", "label": "two\nlines "}], "current": "t"}))).unwrap();
        assert_eq!(named(ev("n", "UserPromptSubmit", json!({"prompt": "go"}))).as_deref(), Some("two lines"));
        assert_eq!(named(ev("n", "UserPromptSubmit", json!({"prompt": "on", "session_title": "two lines"}))), None);
        assert!(by_person("n").is_none());
        // The person renames, then gives the map's name back: it leads again.
        named(ev("n", "UserPromptSubmit", json!({"prompt": "x", "session_title": "mine"})));
        assert_eq!(by_person("n"), Some(json!("mine")));
        named(ev("n", "UserPromptSubmit", json!({"prompt": "y", "session_title": "two lines"})));
        assert!(by_person("n").is_none());
        map::command(dir.path(), "n", Some(json!({"upsert": [{"id": "t", "label": "three"}]}))).unwrap();
        assert_eq!(named(ev("n", "UserPromptSubmit", json!({"prompt": "z", "session_title": "two lines"}))).as_deref(), Some("three"));
        // An agent's name that ends like Claude Code's own count is not the person's, and a later one is sent.
        map::set_title(dir.path(), "n", "Issue cleanup (12)").unwrap();
        assert_eq!(named(ev("n", "UserPromptSubmit", json!({"prompt": "a", "session_title": "three"}))).as_deref(), Some("Issue cleanup"));
        assert_eq!(named(ev("n", "UserPromptSubmit", json!({"prompt": "b", "session_title": "Issue cleanup"}))), None);
        assert_eq!(named(ev("n", "UserPromptSubmit", json!({"prompt": "c", "session_title": "Issue cleanup (12)"}))), None);
        assert!(by_person("n").is_none());
        map::set_title(dir.path(), "n", "Other work").unwrap();
        assert_eq!(named(ev("n", "UserPromptSubmit", json!({"prompt": "d", "session_title": "Issue cleanup"}))).as_deref(), Some("Other work"));
    }

    #[test]
    fn a_forked_codex_conversation_takes_the_map_it_branched_from() {
        let dir = tempfile::tempdir().unwrap();
        map::command(dir.path(), "p", Some(json!({"upsert": [{"id": "t", "label": "Store choice"}], "current": "t"}))).unwrap();
        // As Codex 0.169.0 writes a fork's transcript: its first session_meta names the source.
        let t = dir.path().join("rollout.jsonl");
        fs::write(&t, format!("{}\n{}\n", json!({"type": "session_meta", "payload": {"id": "c", "forked_from_id": "p"}}),
            json!({"type": "session_meta", "payload": {"id": "p"}}))).unwrap();
        let out = crate::hook::fork_in(dir.path(), "c", &json!({"transcript_path": t, "source": "fork"}));
        assert!(out.is_some_and(|o| o.contains("Store choice")));
        assert_eq!(map::command(dir.path(), "c", None).unwrap()["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(map::command(dir.path(), "p", None).unwrap()["nodes"].as_array().unwrap().len(), 1, "the source keeps its own");
        // Started again later: a map of its own is left alone; a transcript without a source carries nothing.
        assert!(crate::hook::fork_in(dir.path(), "c", &json!({"transcript_path": t})).is_none());
        fs::write(&t, format!("{}\n", json!({"type": "session_meta", "payload": {"id": "d"}}))).unwrap();
        assert!(crate::hook::fork_in(dir.path(), "d", &json!({"transcript_path": t})).is_none());
        fs::write(&t, format!("{}\n", json!({"type": "session_meta", "payload": {"id": "other", "forked_from_id": "p"}}))).unwrap();
        assert!(crate::hook::fork_in(dir.path(), "e", &json!({"transcript_path": t})).is_none(), "metadata of another session");
    }

    #[test]
    fn codex_questions_asked_while_it_works_have_a_card_each() {
        let dir = tempfile::tempdir().unwrap();
        let a = Agent { name: "codex", tab: None, inside: true };
        let d = crate::paths::Data::new(dir.path().to_path_buf());
        crate::addons::install_bundled(&d);
        let prompt = |turn: &str, p: &str| { run(dir.path(), &a, &ev("s", "UserPromptSubmit", json!({"prompt": p, "turn_id": turn}))).unwrap(); };
        let ask = |call: &str, tool: &str| run(dir.path(), &a, &ev("s", "PreToolUse", json!({"tool_name": tool, "tool_use_id": call, "turn_id": "t1",
            "tool_input": {"questions": [{"title": "Which $one?", "options": ["A", "B"]}, {"title": "Anything else?"}]}}))).unwrap();
        let cards = || crate::ask::pending(dir.path());
        prompt("t1", "go");
        ask("c0", "request_user_input_async");
        assert!(cards().is_empty(), "no answer panel: the terminal alone asks");
        crate::ask::panel_alive(&d);
        let out = ask("c1", "request_user_input_async");
        assert!(out["hookSpecificOutput"]["permissionDecision"].is_null(), "not held back: {out}");
        assert_eq!(crate::sessions::state_of(&d, "s").as_deref(), Some("working"), "it works on");
        // Cards come in the order asked, by the clock.
        std::thread::sleep(std::time::Duration::from_millis(5));
        ask("c2", "message_user__request_user_input_async");
        let c = cards();
        assert_eq!(c.len(), 4, "one a question");
        assert_eq!(c[0]["input"]["questions"][0], json!({"question": "Which $one?", "options": [{"label": "A"}, {"label": "B"}]}));
        assert_eq!(c[1]["input"]["questions"][0]["options"], json!([]), "one answered in words only");
        assert_eq!(c[1]["item"], r#"["request_user_input_async","c1",1]"#);
        // Answered, here or in the terminal: that card goes, the others stay, also when the person writes more, at a
        // compaction and at the turn's end.
        let reply = crate::ask::async_reply(c[0]["item"].as_str().unwrap(), "Which $one?", "B, \"now\"");
        assert_eq!(reply, "<send_user_message_question_reply>\n[{\"answer\":\"B, \\\"now\\\"\",\"question\":\"Which \\u0024one?\",\"questionItemId\":\"[\\\"request_user_input_async\\\",\\\"c1\\\",0]\"}]\n</send_user_message_question_reply>");
        assert_eq!(crate::prompt::asked(&reply).as_deref(), Some("B, \"now\""), "listed by the person's words");
        prompt("t1", "and one more thing");
        prompt("t1", &reply);
        let compacted = || { run(dir.path(), &a, &ev("s", "SessionStart", json!({"source": "compact"}))).unwrap(); crate::sessions::state_of(&d, "s") };
        assert_eq!(compacted().as_deref(), Some("working"), "the turn goes on");
        run(dir.path(), &a, &ev("s", "Stop", json!({"turn_id": "t1", "last_assistant_message": "done"}))).unwrap();
        assert_eq!(compacted().as_deref(), Some("done"), "none was running");
        prompt("t1", "again");
        run(dir.path(), &a, &ev("s", "SubagentStart", json!({"agent_id": "sub"}))).unwrap();
        assert_eq!(crate::sessions::subagents_running(&d, "s").len(), 1);
        run(dir.path(), &a, &ev("s", "StopFailure", json!({"agent_id": "sub", "error": "server_error"}))).unwrap();
        assert!(crate::sessions::subagents_running(&d, "s").is_empty());
        assert_eq!(crate::sessions::state_of(&d, "s").as_deref(), Some("working"), "only the subagent ended");
        run(dir.path(), &a, &ev("s", "StopFailure", json!({"error": "server_error"}))).unwrap();
        assert_eq!(compacted().as_deref(), Some("done"), "an API error ended it");
        assert_eq!(cards().iter().map(|r| r["item"].clone()).collect::<Vec<_>>(), c[1..].iter().map(|r| r["item"].clone()).collect::<Vec<_>>());
        assert_eq!(read_json(&dir.path().join("answers/s.json"), Value::Null).unwrap()["prompt"], "and one more thing", "the answer is not the turn's question");
        // Another conversation's words are not held up by these cards, and leave them for the person.
        assert!(!crate::ask::held(dir.path(), "s"));
        prompt("t1b", &format!("{} do this", crate::i18n::ai_f("typed-from-session", &[("session", "Codex 01a21a7e".into())])));
        assert_eq!(cards().len(), 3);
        prompt("t2", "something new");
        assert!(cards().is_empty(), "a new turn leaves the old questions behind");
    }

    #[test]
    fn a_question_to_the_person_waits_until_answered() {
        let dir = tempfile::tempdir().unwrap();
        let a = Agent { name: crate::agents::CLAUDE, tab: None, inside: false };
        let d = crate::paths::Data::new(dir.path().to_path_buf());
        run(dir.path(), &a, &ev("s", "UserPromptSubmit", json!({"prompt": "go"}))).unwrap();
        for question in ["request_user_input", "AskUserQuestion"] {
            let tool = |name: &str| run(dir.path(), &a, &ev("s", name, json!({"tool_name": question, "tool_input": {}}))).unwrap();
            tool("PreToolUse");
            assert_eq!(crate::sessions::state_of(&d, "s").as_deref(), Some("waiting"), "{question}");
            tool("PostToolUse");
            assert_eq!(crate::sessions::state_of(&d, "s").as_deref(), Some("working"), "answered");
        }
    }
}
