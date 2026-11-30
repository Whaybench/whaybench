//! The agent side of the command: `whaybench map` (the conversation map, for every agent),
//! and `whaybench hook <agent>`.
use std::io;

use wb_core::{agents, map, paths::Data, session_record as rec};

pub fn map(data: &Data, words: &[String]) -> Result<(), String> {
    let input = || serde_json::from_reader::<_, serde_json::Value>(io::stdin().lock()).map_err(|e| e.to_string());
    let map = match words {
        [f, path] if f == "--file" => map::view_file(&data.root, std::path::Path::new(path)),
        [id] => map::command(&data.root, id, None),
        [id, w] if w == "--write" => map::command(&data.root, id, Some(input()?)),
        [id, w] if w == "--take-over" => map::take_over(&data.root, id, &input()?),
        [id, w] if w == "--start-from" => map::start_from(&data.root, id, &input()?),
        [id, w] if w == "--end-turn" => map::end_turn(&data.root, id),
        _ => return Err("map SESSION [--write | --take-over | --start-from | --end-turn] | map --file MAP.json".into()),
    };
    println!("{}", map.map_err(|e| e.to_string())?);
    Ok(())
}

/// `whaybench record SESSION ...`: the session's record, state, heartbeat and answers (wb_core::session_record).
pub fn record(data: &Data, words: &[String]) -> Result<(), String> {
    let usage = "record SESSION|- touch [--prompt TEXT] [--tab TAB] [--cwd DIR] | state working|waiting|done [--note TEXT] | alive | off | answer < ANSWER.json | moved TO [--empty-carried ID] | carry-from OLD | file read|edit|attach PATH [--node ID] | task start|alive|done ID [--source NAME] [--name NAME]";
    let (Some(id), Some(op)) = (words.first(), words.get(1)) else { return Err(usage.into()) };
    // `-`: the session of the agent this runs under, as the map tool finds it.
    let found;
    let id = if id == "-" {
        found = wb_core::hook::session_of_agent(&data.root).or_else(|| std::env::var("WHAYBENCH_TAB").ok().and_then(|t| wb_core::sessions::session_of_tab(data, &t)))
            .ok_or("no session: not run under an agent in Whaybench")?;
        &found
    } else { id };
    let rest = &words[2..];
    // --name VALUE pairs after the words an operation takes.
    let opt = |from: usize, name: &str| -> Result<Option<&str>, String> {
        let mut it = rest[from.min(rest.len())..].iter();
        let mut found = None;
        while let Some(k) = it.next() {
            if !k.starts_with("--") { return Err(usage.into()); }
            let v = it.next().ok_or(usage)?;
            if k == name { found = Some(v.as_str()); }
        }
        Ok(found)
    };
    let root = &data.root;
    let done = match op.as_str() {
        "touch" => rec::touch(root, id, rec::Touch { prompt: opt(0, "--prompt")?, tab: opt(0, "--tab")?, cwd: opt(0, "--cwd")?, agent: None }).map(|_| ()),
        "state" => { let s = rest.first().ok_or(usage)?; rec::state(root, id, s, opt(1, "--note")?) }
        "alive" | "off" if rest.is_empty() => rec::alive(root, id, op == "alive"),
        "answer" if rest.is_empty() => {
            let input = serde_json::from_reader(io::stdin().lock()).map_err(|e| e.to_string())?;
            rec::answer(root, id, &input).map(|_| ())
        }
        "moved" => { let to = rest.first().ok_or(usage)?; rec::moved(root, id, to, opt(1, "--empty-carried")?) }
        "carry-from" if rest.len() == 1 => rec::carry_from(root, id, &rest[0]),
        "task" if rest.len() >= 2 && ["start", "alive", "done"].contains(&rest[0].as_str()) =>
            wb_core::hook::task(root, id, &rest[0], opt(2, "--source")?.unwrap_or("script"), &rest[1], opt(2, "--name")?),
        "file" if rest.len() >= 2 => wb_core::memory::file_touched(root, id, &rest[0], &rest[1], opt(2, "--node")?.filter(|n| !n.is_empty())),
        _ => return Err(usage.into()),
    };
    done.map_err(|e| e.to_string())
}

/// `whaybench memory ...`: what the memory holds for a session (3.19).
pub fn memory(data: &Data, words: &[String]) -> Result<(), String> {
    let usage = "memory list SESSION | changes SESSION | show NUMBER|MEMID|SESSION/NODE (a #number without the #) | search WORD...";
    let root = &data.root;
    let lines = match words {
        [op, id] if op == "list" => { let l = wb_core::memory::list(root, id, 100); wb_core::memory::mark_seen(root, id); l }
        [op, id] if op == "changes" => wb_core::memory::delta(root, id),
        [op, key] if op == "show" => vec![serde_json::to_string_pretty(&wb_core::memory::show(root, key)).unwrap_or_default()],
        [op, words @ ..] if op == "search" && !words.is_empty() => wb_core::memory::search(root, words, 50),
        _ => return Err(usage.into()),
    };
    for l in lines { println!("{l}"); }
    Ok(())
}

/// Claude Code's status line command: the line it shows, and the numbers kept for the notifications panel. Never fails,
/// so a bad input only leaves the line empty.
pub fn statusline(data: &Data) -> Result<(), String> {
    let input: serde_json::Value = serde_json::from_reader(io::stdin().lock()).unwrap_or_default();
    println!("{}", wb_core::usage::record(&data.root, &input, wb_core::agents::active().as_deref()));
    Ok(())
}

pub fn hook(data: &Data, words: &[String]) -> Result<(), String> {
    let name = match words { [a] if wb_core::addons::valid_id(a) => a.as_str(), _ => return Err("hook claude|ID".into()) };
    let event = serde_json::from_reader(io::stdin().lock()).map_err(|e| e.to_string())?;
    let tab = std::env::var("WHAYBENCH_TAB").ok();
    // Add-on agents run only inside Whaybench; Claude Code's plugin hooks also run in plain Claude Code sessions.
    let inside = name != agents::CLAUDE || std::env::var("WHAYBENCH").is_ok_and(|v| v == "1");
    let agent = wb_core::hook::Agent { name, tab: tab.as_deref(), inside };
    match wb_core::hook::run(&data.root, &agent, &event) {
        Ok(out) => println!("{out}"),
        // A failed start or prompt still gives the map note (an agent ignores the output of a failed hook); the error goes to stderr.
        Err(e) => match wb_core::hook::fallback(&event) {
            Some(note) => { eprintln!("whaybench: {e}"); println!("{note}"); }
            None => return Err(e.to_string()),
        },
    }
    Ok(())
}
