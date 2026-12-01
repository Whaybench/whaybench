//! What the records say about Claude Code sessions: where a session lives now, whether
//! it runs and where, which tab holds it. Records are written through `whaybench record`.
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::Value;

use crate::{log as record, paths::{Data, write_atomic}, versions};

pub mod asked;
mod names;
pub mod schedules;
mod retention;
mod tabs;
pub use names::*;
pub use retention::*;
pub use tabs::*;

pub fn sessions_dir(d: &Data) -> PathBuf { d.root.join("sessions") }
pub fn alive_dir(d: &Data) -> PathBuf { d.cache().join("alive") }
pub fn state_dir(d: &Data) -> PathBuf { d.cache().join("state") }
/// The session's subagents, one file each (written by the hooks; `root` is the data folder).
pub fn subagents_dir(root: &Path, id: &str) -> PathBuf { root.join("cache").join("subagents").join(id) }

/// The session's subagents still running, the earliest started first. One silent for half an hour is taken for
/// stopped: an interrupted turn may never send its stop.
pub fn subagents_running(d: &Data, id: &str) -> Vec<Value> {
    let mut v: Vec<Value> = crate::paths::list_dir(&subagents_dir(&at(d, id).root, id)).into_iter()
        .filter_map(|p| read_json(&p)).filter(|a| a.get("done").is_none() && crate::map::now_ms().saturating_sub(a["at"].as_u64().unwrap_or(0)) < 1_800_000).collect();
    v.sort_by_key(|a| a["started"].as_u64().unwrap_or(0));
    v
}
pub fn focus_file(d: &Data) -> PathBuf { d.root.join("focus.json") }
pub fn tabs_dir(d: &Data) -> PathBuf { d.cache().join("term") }

fn read_json(p: &Path) -> Option<Value> { serde_json::from_str(&crate::paths::read_text(p).ok()?).ok() }

/// The data root holding a session's files (spec 3.22): the host's, or the Briefsafe's it belongs to. Everything below
/// that reads or writes one session's files goes through this, so a host program holding the host's root reaches a
/// Briefsafe's sessions too.
fn at(d: &Data, id: &str) -> Data { crate::roots::for_session(d, id) }

/// A session number as Whaybench and Claude Code make them; anything else (a path, `..`) names no session.
fn plain_id(id: &str) -> bool { crate::map::safe_id(id).is_ok() }

pub fn record_of(d: &Data, id: &str) -> Option<Value> { if !plain_id(id) { return None; } read_json(&sessions_dir(&at(d, id)).join(format!("{id}.json"))) }

/// Where a session lives now: /background carries it on under a new id and the old record says where it
/// moved, possibly more than once.
/// Whether a conversation may be taken to have gone on under `next`: a plain number of the same root. A host
/// conversation may move to a number with no record yet; a Briefsafe's only to one of its own.
fn same_root_step(d: &Data, from: &str, next: &str) -> bool {
    if !plain_id(next) { return false; }
    let (here, there) = (crate::roots::known_session(d, from).map(|r| r.root), crate::roots::known_session(d, next).map(|r| r.root));
    there == here || (there.is_none() && here.as_ref().is_none_or(|h| !crate::roots::is_briefsafe_root(&Data::new(h.clone()))))
}

pub fn current_id(d: &Data, id: &str) -> String {
    let mut now = id.to_string();
    let mut seen = vec![];
    while !seen.contains(&now) {
        seen.push(now.clone());
        match record_of(d, &now).and_then(|r| r.get("movedTo").and_then(Value::as_str).map(String::from)) {
            // A move stays in the conversation's own root: a Briefsafe's record does not lead to a host conversation.
            Some(next) if same_root_step(d, &now, &next) => now = next,
            _ => break,
        }
    }
    now
}

/// The numbers this conversation had before, nearest first. Only moves of the conversation itself: a new session that
/// took over another's map is a conversation of its own.
pub fn moved_from(d: &Data, id: &str) -> Vec<String> {
    // In the conversation's own root: another root's records do not move it.
    let records = all_here(&crate::roots::for_session(d, id));
    let (mut out, mut frontier) = (Vec::new(), vec![id.to_string()]);
    while let Some(here) = frontier.pop() {
        for r in &records {
            if r.get("movedTo").and_then(Value::as_str) != Some(&here) { continue; }
            let Some(old) = r.get("id").and_then(Value::as_str) else { continue };
            if old != id && !out.iter().any(|o| o == old) { out.push(old.to_string()); frontier.push(old.to_string()); }
        }
    }
    out
}

/// The newest session recorded for this tab that has not moved on. A tab can hold several in turn.
pub fn session_of_tab(d: &Data, tab: &str) -> Option<String> {
    let mut best: Option<(i64, String)> = None;
    // A tab's sessions are in the root it runs for: the host's, or its Briefsafe's (as the host's terminal noted it).
    // A Briefsafe's record naming a host tab does not make that tab its own.
    let roots: Vec<Data> = if crate::roots::is_briefsafe_root(d) { vec![d.clone()] } else {
        match tab_briefsafe(d, tab) {
            Some(bid) => crate::roots::Roots::new(d.clone()).briefsafes().into_iter().filter(|(id, _)| *id == bid).map(|p| p.1).collect(),
            None => vec![d.clone()],
        }
    };
    for (root, f) in roots.iter().flat_map(|r| crate::paths::list_dir(&sessions_dir(r)).into_iter().map(move |f| (r, f))) {
        let Some(r) = read_json(&f) else { continue };
        if r.get("tab").and_then(Value::as_str) != Some(tab) || r.get("movedTo").and_then(Value::as_str).is_some_and(|m| !m.is_empty()) { continue; }
        let at = r.get("lastActive").and_then(Value::as_i64).unwrap_or(0);
        let Some(id) = r.get("id").and_then(Value::as_str) else { continue };
        // A record is its file's: the number it says is the file's name, a plain one, and of that root (a Briefsafe
        // cannot hand its tab a host conversation's number).
        if !plain_id(id) || f.file_stem().and_then(|s| s.to_str()) != Some(id) || crate::roots::known_session(d, id).is_none_or(|k| k.root != root.root) { continue; }
        if best.as_ref().is_none_or(|(b, _)| at >= *b) { best = Some((at, id.to_string())); }
    }
    best.map(|b| b.1)
}

/// Where Claude Code says a conversation carried on: the last `continuedInSessionId` in its transcript.
fn continued_in_text(text: &str) -> Option<String> {
    const KEY: &str = "\"continuedInSessionId\":\"";
    let at = text.rfind(KEY)? + KEY.len();
    let rest = &text[at..];
    let id = &rest[..rest.find('"')?];
    (id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')).then(|| id.to_string())
}

fn transcript_of(d: &Data, id: &str) -> Option<PathBuf> {
    let cwd = record_of(d, id)?.get("cwd")?.as_str()?.to_string();
    let folder: String = cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    Some(at(d, id).claude_dir()?.join("projects").join(folder).join(format!("{id}.jsonl")))
}

/// After /resume picked a session that runs in the background, Claude Code does not move it into this tab: this
/// tab's program becomes a window onto it, its own number stands for nothing, and the session the tab was in goes on
/// in the background, empty when nobody spoke in it. Claude Code notes the opening in the transcript as a system
/// row; only that row counts (the same words can be in the conversation), and only from the last 90 seconds.
/// The session opened, and the empty one carried on, if any.
pub fn resumed_elsewhere(d: &Data, me: &str) -> Option<(String, Option<String>)> {
    // The last 90 seconds are at the end of the file; 2 MB leaves room for large tool results in them.
    let text = crate::paths::read_tail(&transcript_of(d, me)?, 2 * 1024 * 1024).ok()?;
    let short = opened_short(&text, crate::clock::now_ms())?;
    let target = crate::paths::list_dir(&sessions_dir(&at(d, me))).into_iter().filter_map(|f| f.file_name()?.to_string_lossy().strip_suffix(".json").map(String::from))
        .find(|n| n.starts_with(&short))?;
    if target == me { return None; }
    let carried = continued_in_text(&text).filter(|c| c != &target && !has_conversation(d, c));
    Some((target, carried))
}

/// The short number of the background session a transcript says was opened in the last 90 seconds.
fn opened_short(text: &str, now: i64) -> Option<String> {
    let mut short = None;
    for line in text.lines().filter(|l| l.contains("running in the background (")) {
        let Ok(row) = serde_json::from_str::<Value>(line) else { continue };
        if row["type"] != "system" || row["subtype"] != "local_command" { continue; }
        let content = row["content"].as_str().unwrap_or("");
        let Some(rest) = content.strip_prefix("<local-command-stdout>Opening ") else { continue };
        let Some(at) = rest.find("running in the background (") else { continue };
        let id = &rest[at + "running in the background (".len()..];
        let id = id.split(')').next().unwrap_or("");
        if id.len() != 8 || !id.bytes().all(|b| b.is_ascii_hexdigit()) { continue; }
        let when = row["timestamp"].as_str().and_then(crate::clock::parse_ms);
        if when.is_some_and(|t| now - t < 90_000) { short = Some(id.to_string()); }
    }
    short
}

/// The session a conversation carried on in, by Claude Code's own record. Needed when /background came right
/// after /resume: the new session has no transcript yet, so the mod takes it for a spare process and does not
/// take the conversation over.
/// A note followed by the person's or the tools' rows does not hold: the conversation went on under this number.
pub fn continued_in(d: &Data, id: &str) -> Option<String> {
    carried_on(&crate::paths::read_tail(&transcript_of(d, id)?, 256 * 1024).ok()?).filter(|n| n != id)
}

fn carried_on(text: &str) -> Option<String> {
    let id = continued_in_text(text)?;
    let after = &text[text.rfind("\"continuedInSessionId\":\"")?..];
    // Claude Code records the /background command itself (its caveat, name and empty output) after the note: those
    // rows are not the conversation going on here.
    let own = |l: &str| ["\"content\":\"<local-command-caveat>", "<command-name>/background</command-name>", "\"content\":\"<local-command-stdout>"].iter().any(|k| l.contains(k));
    (!after.lines().skip(1).any(|l| (l.contains("\"type\":\"user\"") && !own(l)) || l.contains("\"type\":\"assistant\""))).then_some(id)
}

/// A number that already holds another conversation: its record moved on, or another record moved into it. Claude
/// Code has named such a number as the continuation of a different session handed to the background at the same time.
fn taken(d: &Data, n: &str, from: &str) -> bool {
    record_of(d, n).and_then(|r| r.get("movedTo")?.as_str().map(|m| !m.is_empty())).unwrap_or(false)
        || all(d).iter().any(|r| r.get("movedTo").and_then(Value::as_str) == Some(n) && r.get("id").and_then(Value::as_str) != Some(from))
}

/// Whether Claude Code keeps a conversation under this number (its transcript). An add-on agent keeps its own, elsewhere.
pub fn saved(d: &Data, id: &str) -> bool {
    record_of(d, id).is_some_and(|r| r.get("agent").is_some())
        || transcript_of(d, id).is_some_and(|p| holds_conversation(&p))
}

/// Whether a transcript has the person's words in it. Claude Code also leaves files with only its own bookkeeping
/// lines, which it cannot resume ("No conversation found"). The first person's line comes early, so only the start
/// is read.
fn holds_conversation(path: &Path) -> bool {
    use std::io::{BufRead, Read};
    let Ok(f) = crate::paths::open_read(path) else { return false };
    std::io::BufReader::new(f.take(256 * 1024)).split(b'\n').map_while(Result::ok)
        .any(|line| String::from_utf8_lossy(&line).contains("\"type\":\"user\""))
}

/// A number nothing can be opened by: not running, nothing saved under it, and no earlier number carried on into it
/// with its conversation. Left behind when a session handed to the background ended before it saved anything; the
/// conversation itself lives on under another number.
pub fn ghost(d: &Data, all: &[Value], id: &str) -> bool {
    !alive(d, id) && !saved(d, id)
        && !all.iter().any(|r| r.get("movedTo").and_then(Value::as_str) == Some(id) && r.get("id").and_then(Value::as_str).is_some_and(|p| saved(d, p)))
}

/// The number to resume a conversation by. A session carried on in the background that ended before it
/// wrote anything has no transcript, and Claude Code answers "No conversation found"; the conversation is
/// then in the nearest earlier number that has one.
pub fn resumable(d: &Data, id: &str) -> String {
    if record_of(d, id).is_some_and(|r| r.get("agent").is_some()) { return id.into(); }
    resumable_by(d, id, |n| transcript_of(d, n).is_some_and(|p| holds_conversation(&p)))
}

fn resumable_by(d: &Data, id: &str, saved: impl Fn(&str) -> bool) -> String {
    if saved(id) { return id.into(); }
    moved_from(d, id).into_iter().find(|n| saved(n)).unwrap_or_else(|| id.into())
}

/// Finishes the take-over the mod did not do: the new record gets the conversation's name and tab, its map, and
/// the old record says where it went.
pub fn adopt(d: &Data, old: &str, new: &str) {
    if old == new { return; }
    // A conversation moves within its own root: a Briefsafe's stays in the Briefsafe.
    let Some(d) = &crate::roots::known_session(d, old) else { return };
    let Some(mut from) = record_of(d, old) else { return };
    let mut to = record_of(d, new).unwrap_or_else(|| serde_json::json!({"id": new}));
    for key in ["cwd", "firstPrompt", "lastPrompt", "tab", "titleSent", "titleByPerson"] {
        if to.get(key).and_then(Value::as_str).is_none_or(str::is_empty)
            && let Some(v) = from.get(key) { to[key] = v.clone(); }
    }
    if to.get("lastActive").and_then(Value::as_i64).unwrap_or(0) == 0
        && let Some(v) = from.get("lastActive") { to["lastActive"] = v.clone(); }
    let _ = write_atomic(&sessions_dir(d).join(format!("{new}.json")), to.to_string());
    let (map_old, map_new) = (d.root.join(format!("{old}.json")), d.root.join(format!("{new}.json")));
    // The new number's start hook may have made it an empty map first; one with nodes of its own is kept.
    let empty = |p: &Path| crate::paths::read_text(p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .is_none_or(|m| m["nodes"].as_array().is_none_or(Vec::is_empty));
    // Copied as text, the safe way in a Briefsafe: never written through a link the new number's file may be.
    if empty(&map_new) && let Ok(t) = crate::paths::read_text(&map_old) { let _ = write_atomic(&map_new, t); }
    schedules::carry(&d.root, old, new);
    from["movedTo"] = Value::String(new.to_string());
    let _ = write_atomic(&sessions_dir(d).join(format!("{old}.json")), from.to_string());
    mark_off(d, old);
    record::decide("session", "number change seen", "the old transcript's continuedInSessionId points to it and that session runs", &[("old", old.to_string()), ("new", new.to_string()), ("source", "continuedIn".into())]);
}

/// Where a session lives now, also when the mod missed the move: if the session itself is not running and Claude
/// Code says it continued in one that is, that one takes over.
/// A recorded move can be stale: a number the conversation moved to that ended before saving anything, after which
/// the conversation went on under an older number. So each number on the way is asked, newest first.
pub fn locate(d: &Data, id: &str) -> String {
    let now = current_id(d, id);
    if agent(&now).is_some() { return now; }
    let mut way = vec![id.to_string()];
    while let Some(next) = record_of(d, way.last().unwrap()).and_then(|r| r.get("movedTo")?.as_str().map(String::from)).filter(|n| !n.is_empty() && !way.contains(n) && same_root_step(d, way.last().unwrap(), n)) {
        way.push(next);
    }
    for from in way.iter().rev() {
        // A carried-on conversation's own transcript names itself too: that is not a move.
        // Only within its root: a Briefsafe's transcript naming a host conversation is not followed, nor written down.
        if let Some(next) = continued_in(d, from).filter(|n| n != from && same_root_step(d, from, n) && agent(n).is_some() && !taken(d, n, from)) { adopt(d, from, &next); return next; }
    }
    now
}

/// The conversation goes on under this number again: a move recorded on it did not hold.
pub fn moved_back(d: &Data, id: &str) {
    let Some(d) = &crate::roots::known_session(d, id) else { return };
    let Some(mut r) = record_of(d, id) else { return };
    if r.as_object_mut().and_then(|o| o.remove("movedTo")).is_some() {
        let _ = write_atomic(&sessions_dir(d).join(format!("{id}.json")), r.to_string());
    }
}

/// Whether the person set this Claude Code setting themselves (`language`, `statusLine`): in their own settings
/// (`$CLAUDE_CONFIG_DIR`, else ~/.claude) or the Briefsafe's in `cwd`. What Whaybench passes at the start outranks all
/// of these, so a setting in any of them must be seen here or it is covered over.
pub fn claude_setting_set(key: &str, cwd: &Path) -> bool {
    let own = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()).map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude")));
    let files = [own.map(|d| d.join("settings.json")), Some(cwd.join(".claude/settings.json")), Some(cwd.join(".claude/settings.local.json"))];
    files.into_iter().flatten().any(|f| setting_in(&f, key))
}

fn setting_in(file: &Path, key: &str) -> bool {
    crate::paths::read_untrusted(file, 1 << 20).ok()
        .and_then(|t| serde_json::from_slice::<serde_json::Value>(&t).ok())
        .is_some_and(|v| match &v[key] { Value::Null => false, Value::String(s) => !s.is_empty(), _ => true })
}

pub fn claude_program() -> PathBuf {
    let path = std::env::var("PATH").unwrap_or_default();
    let home = std::env::var("HOME").ok();
    versions::find_program("claude", &path, home.as_deref().map(Path::new)).unwrap_or_else(|| "claude".into())
}

/// How long the list of running sessions is kept while nothing is known to have changed it. Asking costs Claude Code a
/// third of a second of CPU, so it is asked when something happened (`refresh_agents`, a listed process gone); this is
/// for what no one told.
const KEPT: Duration = Duration::from_secs(50);
/// After a change the list is looked at again every `RECENT` for this long: a session's start or end is told a moment
/// before Claude Code lists it so.
const SETTLING: Duration = Duration::from_secs(20);
const RECENT: Duration = Duration::from_secs(3);

/// The list a process has: when it was asked for (the shared file's time), whether Claude Code answered, whether it
/// would be told of a change, the sessions.
struct Kept { at: SystemTime, answered: bool, told: bool, list: Vec<Value> }
static AGENTS: Mutex<Option<Kept>> = Mutex::new(None);

/// Something changed which sessions run: lists asked for before now are not used again, in any process.
pub fn refresh_agents() {
    *AGENTS.lock().unwrap() = None;
    if let Some(f) = shared_agents() { let _ = write_atomic(&changed_file(&f), "1"); }
}

/// Asks Claude Code now, and whether it answered: for what must not be decided on an old list. Without Claude Code on
/// this computer none of its sessions runs.
pub fn asked_anew() -> bool {
    if crate::agents::other() { return true; }
    refresh_agents();
    agents();
    AGENTS.lock().unwrap().as_ref().is_some_and(|k| k.answered)
}

/// The list kept for every process of this person (the panels, the program, the hooks), so that not each of them asks
/// Claude Code. In the runtime folder, which only they can read; without one, each process keeps its own for `RECENT`,
/// as no one could tell it of a change. wb-core's own tests tell the person's Whaybench nothing.
fn shared_agents() -> Option<PathBuf> {
    if cfg!(test) { return None; }
    std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(|d| PathBuf::from(d).join("whaybench-agents.json"))
}

/// Written when the list is known to have changed: its time is the change's. A name of its own, not the list's with
/// another ending: `write_atomic` names its temporary file by the name without it.
fn changed_file(shared: &Path) -> PathBuf { shared.with_file_name("whaybench-agents-changed") }

fn file_time(f: &Path) -> Option<SystemTime> { fs::metadata(f).and_then(|m| m.modified()).ok() }

/// Gives the list to the other processes, with the time it was asked for, unless they have a later one.
fn publish(f: &Path, list: &[Value], asked: SystemTime) -> std::io::Result<()> {
    if file_time(f).is_some_and(|t| t > asked && t <= SystemTime::now()) { return Ok(()); }
    let tmp = f.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, Value::from(list.to_vec()).to_string())?;
    fs::File::options().write(true).open(&tmp)?.set_modified(asked)?;
    fs::rename(tmp, f)
}

/// Whether a list of time `at` still holds: asked after the last change, and recent, or old only within `KEPT` with the
/// change settled and every listed process still there. A change later than now (the clock was set back) is none.
fn holds(at: SystemTime, changed: Option<SystemTime>, now: SystemTime, gone: impl Fn() -> bool) -> bool {
    let changed = changed.filter(|c| *c <= now);
    let Ok(age) = now.duration_since(at) else { return false };
    if changed.is_some_and(|c| at <= c) { return false; }
    age < RECENT || (age < KEPT && changed.is_none_or(|c| at.duration_since(c).is_ok_and(|d| d >= SETTLING)) && !gone())
}

/// Whether a process the list names has ended. Background sessions without a process name none.
fn process_gone(list: &[Value]) -> bool {
    list.iter().filter_map(|a| a.get("pid")?.as_u64()).any(|p| !Path::new(&format!("/proc/{p}")).exists())
}

/// What the thread of `watch_agents` was last told.
static WATCHED: Mutex<Vec<Value>> = Mutex::new(Vec::new());
thread_local! { static WATCHES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

/// From here on `agents()` on this thread (a panel's own loop) gives what another thread was last told, and never waits
/// for Claude Code: its answer takes up to half a second, in which a panel would neither draw nor take input. `told`
/// runs on that thread when the list changed (a session started or ended): nothing else says so.
pub fn watch_agents(told: impl Fn() + Send + 'static) {
    let ask = || { let list = agents(); let mut w = WATCHED.lock().unwrap(); let changed = *w != list; *w = list; changed };
    ask();
    WATCHES.set(true);
    std::thread::spawn(move || loop { std::thread::sleep(Duration::from_secs(2)); if ask() { told(); } });
}

/// When the soonest heartbeat of an add-on agent's session (30 seconds) runs out, from now: a session shown running
/// is shown ended then, though no file changes.
pub fn next_stale(d: &Data) -> Option<Duration> {
    let now = SystemTime::now();
    crate::roots::all_of(d).iter().flat_map(|r| crate::paths::list_dir(&alive_dir(r))).filter_map(|p| {
        let age = now.duration_since(crate::paths::meta(&p).and_then(|m| m.modified()).ok()?).ok()?;
        Duration::from_secs(30).checked_sub(age).filter(|_| !crate::paths::read_text(&p).is_ok_and(|t| t.trim() == "0"))
    }).min()
}

/// Running sessions as Claude Code reports them, kept as `holds` says. `kind` "interactive" is held by a
/// terminal; anything else runs in the background.
pub fn agents() -> Vec<Value> {
    if WATCHES.get() { return WATCHED.lock().unwrap().clone(); }
    if crate::agents::other() { return Vec::new(); }
    listed_agents(shared_agents().as_deref(), &mut AGENTS.lock().unwrap(), || {
        match Command::new(claude_program()).args(["agents", "--json"]).stdin(Stdio::null()).stderr(Stdio::null()).output() {
            Ok(o) => serde_json::from_slice::<Value>(&o.stdout).ok()?.as_array().cloned(),
            Err(e) => (e.kind() == std::io::ErrorKind::NotFound).then(Vec::new),
        }
    })
}

/// The list in hand or in the shared file, else asked for; one Claude Code did not answer stays for `RECENT`.
fn listed_agents(shared: Option<&Path>, kept: &mut Option<Kept>, ask: impl FnOnce() -> Option<Vec<Value>>) -> Vec<Value> {
    if let Some(f) = shared && let Some(at) = file_time(f) && kept.as_ref().is_none_or(|k| at > k.at)
        && let Some(list) = fs::read_to_string(f).ok().and_then(|t| serde_json::from_str::<Vec<Value>>(&t).ok()) {
            *kept = Some(Kept { at, answered: true, told: true, list });
        }
    let changed = shared.and_then(|f| file_time(&changed_file(f)));
    if let Some(k) = kept.as_ref() && holds(k.at, changed, SystemTime::now(), || !k.told || process_gone(&k.list)) { return k.list.clone(); }
    // The time before it is asked: a change meanwhile may not be in the answer.
    let at = SystemTime::now();
    let answer = ask();
    let told = answer.is_some() && shared.is_some();
    if let (Some(list), Some(f)) = (&answer, shared) { let _ = publish(f, list, at); }
    let answered = answer.is_some();
    let list = answer.or_else(|| kept.take().map(|k| k.list)).unwrap_or_default();
    *kept = Some(Kept { at, answered, told, list: list.clone() });
    list
}

/// The name `claude attach` knows a background session by. An agent keeps its first short id when the conversation
/// in it moves to a new session number, so it cannot be taken from the session number.
pub fn attach_name(id: &str) -> String {
    agent(id).and_then(|a| a.get("id")?.as_str().map(String::from)).unwrap_or_else(|| id.chars().take(8).collect())
}

/// Whether the person has said anything in this session. Without that there is nothing to come back to.
pub fn has_conversation(d: &Data, id: &str) -> bool {
    if record_of(d, id).and_then(|r| r.get("firstPrompt")?.as_str().map(|p| !p.is_empty())).unwrap_or(false) { return true; }
    // The record can miss a prompt; Claude Code's own record cannot. Ending a session is not to be undone on a guess.
    let Some(claude) = at(d, id).claude_dir() else { return true };
    let name = format!("{id}.jsonl");
    crate::paths::list_dir(&claude.join("projects")).into_iter().any(|dir| holds_conversation(&dir.join(&name)))
}

pub fn agent(id: &str) -> Option<Value> { agents().into_iter().find(|a| a.get("sessionId").and_then(Value::as_str) == Some(id)) }

/// The agent program a running session's process is on and the one installed now, when they differ: after an update
/// Claude Code moves only idle sessions that no tab shows onto the new one, an add-on agent none. None when current or
/// not running.
pub fn old_version(d: &Data, id: &str) -> Option<(String, String)> {
    let exe = |pid: &str| Some(fs::read_link(format!("/proc/{pid}/exe")).ok()?.to_string_lossy().to_string());
    if let Some(a) = agent(id) {
        return older(&exe(&a.get("pid")?.as_u64()?.to_string())?, &fs::canonicalize(claude_program()).ok()?);
    }
    // An add-on agent's tab leaves its process number as the heartbeat (the hooks keep it).
    if !plain_id(id) { return None; }
    let beat = alive_dir(&at(d, id)).join(id);
    if !heartbeat(&beat) { return None; }
    let pid: u32 = crate::paths::read_text(&beat).ok()?.trim().parse().ok()?;
    let agent = crate::agents::load(&d.root, record_of(d, id)?["agent"].as_str()?).ok()?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let program = versions::find_program(&agent.command, &std::env::var("PATH").unwrap_or_default(), home.as_deref())?;
    older_release(&exe(&pid.to_string())?, &fs::canonicalize(program).ok()?)
}

/// The version file a process runs (as /proc shows it) against the one installed now: both names when it is older.
/// Only Claude Code's own version files are compared, side by side in its versions folder: a launcher script, node (a
/// package-manager install) or a process id taken by another program says nothing. A file removed since the process
/// started reads "<path> (deleted)": old even when the new one took its name.
fn older(running: &str, now: &Path) -> Option<(String, String)> {
    let deleted = running.ends_with(" (deleted)");
    let running = Path::new(running.trim_end_matches(" (deleted)"));
    if running.parent() != now.parent() || (running == now && !deleted) { return None; }
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_string());
    Some((name(running)?, name(now)?))
}

/// The same for a program with a folder for each version (Codex: `releases/<version>/bin/codex`): the paths differ in
/// that folder alone. The build's name both share after the version is left out. Anything else says nothing: node, a
/// Briefsafe's container (podman).
fn older_release(running: &str, now: &Path) -> Option<(String, String)> {
    let deleted = running.ends_with(" (deleted)");
    let running = Path::new(running.trim_end_matches(" (deleted)"));
    if running == now { return deleted.then(|| older(&format!("{} (deleted)", running.display()), now)).flatten(); }
    if running.file_name() != now.file_name() || running.components().count() != now.components().count() { return None; }
    let mut differ = running.components().zip(now.components()).filter(|(a, b)| a != b);
    let (Some((a, b)), None) = (differ.next(), differ.next()) else { return None };
    let (a, b) = (a.as_os_str().to_string_lossy().to_string(), b.as_os_str().to_string_lossy().to_string());
    Some(match (a.split_once('-'), b.split_once('-')) {
        (Some((x, build)), Some((y, other))) if build == other && x != y => (x.to_string(), y.to_string()),
        _ => (a, b),
    })
}

/// Restarts a background session's process on the Claude Code installed now; the conversation goes on. Given up after
/// a minute.
pub fn respawn(id: &str) -> std::result::Result<(), String> {
    let mut child = Command::new(claude_program()).args(["respawn", &attach_name(id)]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped())
        .spawn().map_err(|e| e.to_string())?;
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            if status.success() { return Ok(()); }
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() { let _ = std::io::Read::read_to_string(&mut e, &mut err); }
            return Err(format!("{status}: {}", err.trim()));
        }
        if Instant::now() > until { let _ = child.kill(); let _ = child.wait(); return Err("no answer in a minute".into()); }
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub fn background(id: &str) -> bool { agent(id).is_some_and(|a| a.get("kind").and_then(Value::as_str) != Some("interactive")) }

/// Whether a process holds this session: Claude Code's list, else the mod's heartbeat (30 seconds).
pub fn alive(d: &Data, id: &str) -> bool {
    if !plain_id(id) { return false; }
    if agent(id).is_some() { return true; }
    heartbeat(&alive_dir(&at(d, id)).join(id))
}

fn heartbeat(p: &Path) -> bool {
    if crate::paths::read_text(p).is_ok_and(|t| t.trim() == "0") { return false; }
    crate::paths::meta(p).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|a| a < Duration::from_secs(30))
}

pub fn mark_off(d: &Data, id: &str) {
    if !plain_id(id) { return; }
    // About an existing session only: a closed Briefsafe's is left alone, not noted in the host's root.
    let own = crate::roots::known_session(d, id).or_else(|| alive_dir(d).join(id).exists().then(|| d.clone()));
    if let Some(r) = own { let _ = write_atomic(&alive_dir(&r).join(id), "0"); }
}

/// A session the person ended: kept on disk, listed under the hidden ones, never left as "working".
pub fn mark_ended(d: &Data, id: &str) {
    if !plain_id(id) { return; }
    let Some(d) = &crate::roots::known_session(d, id) else { return };
    let p = sessions_dir(d).join(format!("{id}.json"));
    if let Some(mut r) = read_json(&p) {
        r["ended"] = Value::Bool(true);
        let _ = write_atomic(&p, r.to_string());
    }
    let at = SystemTime::now().duration_since(UNIX_EPOCH).map(|t| t.as_millis() as u64).unwrap_or(0);
    let _ = write_atomic(&state_dir(d).join(format!("{id}.json")), serde_json::json!({"state":"done","note":"ended","at":at}).to_string());
}

pub fn stop(id: &str) {
    let short: String = id.chars().take(8).collect();
    let _ = Command::new(claude_program()).args(["stop", &short]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    refresh_agents();
}

/// Every recorded session, most recently active first: the host's and the open Briefsafes' for a host program.
pub fn all(d: &Data) -> Vec<Value> { listed(crate::roots::all_of(d)) }

/// The sessions of this one root: what cleaning up a root may touch.
pub(crate) fn all_here(d: &Data) -> Vec<Value> { listed(vec![d.clone()]) }

fn listed(roots: Vec<Data>) -> Vec<Value> {
    // A record is taken only under its own name: one whose id differs from its file is not a session.
    let mut out: Vec<Value> = roots.iter().flat_map(|r| crate::paths::list_dir(&sessions_dir(r)))
        .filter_map(|f| { let r = read_json(&f)?; let id = r.get("id").and_then(Value::as_str)?; (f.file_stem().is_some_and(|s| s == id) && crate::map::safe_id(id).is_ok()).then_some(r) })
        .collect();
    out.sort_by_key(|r| std::cmp::Reverse(r.get("lastActive").and_then(Value::as_i64).unwrap_or(0)));
    out
}

/// A session's map with its nodes' content (`map::view`); None for a session without a map file.
/// shortcut: opens the store on every call; share one connection if a panel's refresh shows up in a profile.
pub fn map_of(d: &Data, id: &str) -> Option<Value> { crate::map::view(&at(d, id).root, id).ok().filter(|m| m.get("nodes").is_some()) }

/// When a session's map file last changed.
pub fn map_changed(d: &Data, id: &str) -> Option<SystemTime> { crate::paths::meta(&at(d, id).root.join(format!("{id}.json"))).and_then(|m| m.modified()).ok() }

pub fn unend(d: &Data, id: &str) {
    let p = sessions_dir(&at(d, id)).join(format!("{id}.json"));
    if let Some(mut r) = read_json(&p) {
        r["ended"] = Value::Bool(false);
        let _ = write_atomic(&p, r.to_string());
    }
}

pub fn state_of(d: &Data, id: &str) -> Option<String> { if !plain_id(id) { return None; } read_json(&state_dir(&at(d, id)).join(format!("{id}.json")))?.get("state")?.as_str().map(String::from) }


pub fn clear_focus(d: &Data) { let _ = fs::remove_file(focus_file(d)); }

pub fn latest(d: &Data) -> Option<String> { Some(current_id(d, &latest_id(d)?)) }

/// The session whose map changed last, over the roots a caller sees: each root keeps its own `latest.json`.
fn latest_id(d: &Data) -> Option<String> {
    crate::roots::all_of(d).iter().filter_map(|r| {
        let p = latest_map(r);
        let when = crate::paths::meta(&p).and_then(|m| m.modified()).ok()?;
        let id = read_json(&p)?.get("sessionId")?.as_str()?.to_string();
        // A Briefsafe's file is its agents' to write: only a plain number of a conversation of that Briefsafe.
        if !plain_id(&id) || (r.root != d.root && crate::roots::known_session(d, &id).is_none_or(|k| k.root != r.root)) { return None; }
        Some((when, id))
    }).max_by_key(|x| x.0).map(|x| x.1)
}

/// A conversation tab without a session yet is in front (an agent whose hooks have not told it): the panels show
/// nothing rather than the session seen before, which would pass for this tab's.
pub fn set_focus_empty(d: &Data, tab: &str, who: &str, agent: bool) {
    let v = if agent { serde_json::json!({"sessionId": null, "tab": tab, "agent": true}) } else { serde_json::json!({"sessionId": null, "tab": tab}) };
    if let Some(was) = read_json(&focus_file(d)).filter(|v| v["sessionId"].is_null() && v["tab"] == tab) {
        // The person chooses what an agent had brought.
        if !agent && was["agent"] == true { let _ = write_atomic(&focus_file(d), v.to_string()); }
        return;
    }
    record::decide("session", "session chosen", "a tab without a session in front", &[("session", String::new()), ("by", who.to_string())]);
    let _ = write_atomic(&focus_file(d), v.to_string());
}

/// Whether the tab in front has no session yet (set_focus_empty).
pub fn empty_chosen(d: &Data) -> bool { read_json(&focus_file(d)).is_some_and(|v| v["sessionId"].is_null()) }

/// The tab in front, when it has no session yet (set_focus_empty).
pub fn empty_tab(d: &Data) -> Option<String> {
    read_json(&focus_file(d)).filter(|v| v["sessionId"].is_null())?["tab"].as_str().map(String::from)
}

/// The same, when its agent waits for its first prompt.
pub fn first_prompt_tab(d: &Data) -> Option<String> {
    let tab = empty_tab(d)?;
    open_tabs(d).into_iter().find(|t| t.tab == tab && t.session.is_none() && t.ready).map(|t| t.tab)
}

pub fn set_focus(d: &Data, id: &str, who: &str) { set_focus_by(d, id, who, false) }

/// `agent`: brought to the front by an agent's request, not chosen by the person (`focus_by_agent`).
pub fn set_focus_by(d: &Data, id: &str, who: &str, agent: bool) {
    let was = read_json(&focus_file(d)).unwrap_or_default();
    let before = was["sessionId"].as_str().unwrap_or_default().to_string();
    if before == id {
        // The person chooses what an agent had brought.
        if !agent && was["agent"] == true { let _ = write_atomic(&focus_file(d), serde_json::json!({"sessionId": id}).to_string()); }
        return;
    }
    record::decide("session", "session chosen", "the session of the tab in front", &[("session", id.to_string()), ("by", who.to_string()), ("before", before)]);
    let v = if agent { serde_json::json!({"sessionId": id, "agent": true}) } else { serde_json::json!({"sessionId": id}) };
    let _ = write_atomic(&focus_file(d), v.to_string());
}

pub fn latest_map(d: &Data) -> PathBuf { d.root.join("latest.json") }

/// The chosen session, followed to where it lives now.
pub fn focus(d: &Data) -> Option<String> {
    let id = read_json(&focus_file(d))?.get("sessionId")?.as_str()?.to_string();
    Some(current_id(d, &id))
}

/// Whether the chosen session was brought to the front by an agent's request and not chosen by the person since.
pub fn focus_by_agent(d: &Data) -> bool { read_json(&focus_file(d)).is_some_and(|v| v["agent"] == true) }

/// The session the program is on: the chosen one, else the one whose map changed last.
pub fn target(d: &Data) -> Option<String> {
    if empty_chosen(d) { return None; }
    focus(d).or_else(|| latest(d))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_change_told_by_one_process_makes_another_ask() {
        use super::*;
        use std::cell::Cell;
        let b = tempfile::tempdir().unwrap();
        let file = b.path().join("agents.json");
        let asked = Cell::new(0);
        let answer = |n: i64| Some(vec![serde_json::json!({"sessionId": n.to_string()})]);
        let ask = |kept: &mut Option<Kept>, n: i64| listed_agents(Some(&file), kept, || { asked.set(asked.get() + 1); answer(n) })[0]["sessionId"].as_str().unwrap().to_string();
        let (mut one, mut two) = (None, None);
        assert_eq!((ask(&mut one, 1), ask(&mut two, 2), asked.get()), ("1".into(), "1".into(), 1), "the second takes the first's list");
        // Two's hook tells of a change, later than the list: both ask again, though both asked a moment ago.
        std::thread::sleep(Duration::from_millis(20));
        write_atomic(&changed_file(&file), "1").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!((ask(&mut two, 3), ask(&mut one, 4), asked.get()), ("3".into(), "3".into(), 2), "once for both");
        // A change while Claude Code answers: that answer is not used by the next.
        std::thread::sleep(Duration::from_millis(20));
        one = None;
        fs::remove_file(&file).unwrap();
        listed_agents(Some(&file), &mut one, || { std::thread::sleep(Duration::from_millis(20)); write_atomic(&changed_file(&file), "1").unwrap(); answer(5) });
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(ask(&mut two, 6), "6");
        // An older answer does not replace a later one.
        publish(&file, &[serde_json::json!({"sessionId": "old"})], SystemTime::now() - Duration::from_secs(30)).unwrap();
        assert!(fs::read_to_string(&file).unwrap().contains("\"6\""));
        // Not answered: what was known stays, and it is not asked again at once.
        let mut lone = None;
        assert!(listed_agents(None, &mut lone, || None).is_empty());
        assert!(listed_agents(None, &mut lone, || panic!("asked a moment ago")).is_empty() && !lone.unwrap().answered);
    }

    #[test]
    fn a_watching_thread_is_given_the_last_list_and_asks_nobody() {
        use super::*;
        std::thread::spawn(|| {
            // Were it to ask, the answer would be Claude Code's list, or the empty one when it is not installed.
            WATCHES.set(true);
            *WATCHED.lock().unwrap() = vec![serde_json::json!({"sessionId": "s1", "kind": "background"})];
            assert!(background("s1") && agent("s2").is_none());
        }).join().unwrap();
    }

    #[test]
    fn the_list_holds_until_something_changes() {
        use super::*;
        let t = |s: u64| UNIX_EPOCH + Duration::from_secs(1_000_000 + s);
        let there = || false;
        assert!(holds(t(0), None, t(49), there) && !holds(t(0), None, t(50), there), "50 seconds without a change");
        assert!(!holds(t(0), Some(t(1)), t(2), there), "asked before the change");
        assert!(holds(t(5), Some(t(1)), t(7), there) && !holds(t(5), Some(t(1)), t(8), there), "while it settles, 3 seconds");
        assert!(holds(t(21), Some(t(1)), t(60), there), "settled");
        assert!(!holds(t(0), None, t(10), || true) && holds(t(0), None, t(2), || true), "a process gone, but not asked again at once");
        assert!(holds(t(0), Some(t(100)), t(10), there), "a change of a clock that was set back");
        assert!(!holds(t(10), None, t(5), there), "a list from later than now");
        let own = serde_json::json!({"pid": std::process::id()});
        assert!(!process_gone(&[own.clone(), serde_json::json!({"kind": "background"})]));
        assert!(process_gone(&[own, serde_json::json!({"pid": u32::MAX})]));
    }

    #[test]
    fn a_host_program_reaches_a_briefsafe_session_and_writes_only_to_the_briefsafe() {
        use super::*;
        use crate::roots::{Stub, write_stub};
        let b = std::env::temp_dir().join(format!("wb-sess-roots-{}", std::process::id()));
        let _ = fs::remove_dir_all(&b);
        let host = Data::new(b.join("host"));
        let stub = Stub::new(&host, "up", "Up", &b.join("work/up"));
        write_stub(&host, &stub).unwrap();
        let st = stub.stored();
        fs::create_dir_all(st.root.join("briefsafes/up")).unwrap();
        fs::write(st.root.join("briefsafes/up/briefsafe.json"), "{}").unwrap();
        crate::roots::write_marker(&st, "up").unwrap();
        crate::roots::open_plain(&stub).unwrap();
        let pr = stub.root();
        let record = serde_json::json!({"id": "p1", "tab": "t9", "lastActive": 5, "cwd": "/w/up", "firstPrompt": "secret-plan-4q"});
        write_atomic(&sessions_dir(&pr).join("p1.json"), record.to_string()).unwrap();
        write_atomic(&state_dir(&pr).join("p1.json"), r#"{"state":"working"}"#).unwrap();
        write_atomic(&sessions_dir(&host).join("h1.json"), r#"{"id":"h1","tab":"t1","lastActive":9}"#).unwrap();

        // What the Briefsafe's agents can leave there does not block, lead out, or pass for a session.
        let fifo = std::ffi::CString::new(sessions_dir(&st).join("pipe.json").to_string_lossy().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        std::os::unix::fs::symlink(sessions_dir(&host).join("h1.json"), sessions_dir(&st).join("h2.json")).unwrap();
        fs::write(sessions_dir(&st).join("x.json"), r#"{"id":"h1"}"#).unwrap();
        let ids: Vec<String> = all(&host).iter().map(|r| r["id"].as_str().unwrap().to_string()).collect();
        assert_eq!(ids, vec!["h1", "p1"], "the host lists both, newest first");
        assert_eq!(all(&pr).len(), 1, "a Briefsafe lists only its own");
        assert_eq!(record_of(&host, "p1").unwrap()["firstPrompt"], "secret-plan-4q");
        assert_eq!(state_of(&host, "p1").as_deref(), Some("working"));
        assert_eq!(session_of_tab(&host, "t9"), None, "a host tab is not taken by a Briefsafe's record");
        set_tab_briefsafe(&host, "t9", Some("up"));
        assert_eq!(session_of_tab(&host, "t9").as_deref(), Some("p1"), "the Briefsafe's own tab");
        mark_ended(&host, "p1");
        mark_off(&host, "p1");
        assert_eq!(state_of(&pr, "p1").as_deref(), Some("done"));
        assert_eq!(record_of(&pr, "p1").unwrap()["ended"], true);
        let _ = session_name(&host, "p1");
        assert!(crate::paths::files_containing(&host.root, b"secret-plan-4q").is_empty(), "nothing of the Briefsafe in the host's root");
        assert!(!sessions_dir(&host).join("p1.json").exists() && !alive_dir(&host).join("p1").exists());
        fs::remove_dir_all(&b).unwrap();
    }

    #[test]
    fn a_setting_counts_in_the_briefsafe_too() {
        let d = std::env::temp_dir().join(format!("wb-setting-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join(".claude")).unwrap();
        assert!(!claude_setting_set("statusLineNobodySets", &d));
        fs::write(d.join(".claude/settings.local.json"), r#"{"statusLine":{"type":"command","command":"x"}}"#).unwrap();
        assert!(setting_in(&d.join(".claude/settings.local.json"), "statusLine"));
        assert!(claude_setting_set("statusLine", &d));
        fs::write(d.join(".claude/settings.local.json"), r#"{"statusLine":""}"#).unwrap();
        assert!(!setting_in(&d.join(".claude/settings.local.json"), "statusLine"));
        let _ = fs::remove_dir_all(&d);
    }

    use super::*;

    pub(crate) fn data(name: &str) -> Data {
        let d = std::env::temp_dir().join(format!("wb-s-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("sessions")).unwrap();
        Data::new(d)
    }
    pub(crate) fn rec(d: &Data, id: &str, v: Value) { fs::write(sessions_dir(d).join(format!("{id}.json")), v.to_string()).unwrap(); }

    #[test]
    fn a_process_on_another_claude_version_is_told() {
        let now = Path::new("/h/.local/share/claude/versions/2.1.327");
        let pair = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(older("/h/.local/share/claude/versions/2.1.327", now), None);
        assert_eq!(older("/h/.local/share/claude/versions/2.1.326", now), pair("2.1.326", "2.1.327"));
        assert_eq!(older("/h/.local/share/claude/versions/2.1.325 (deleted)", now), pair("2.1.325", "2.1.327"), "its file removed by the update");
        assert_eq!(older("/h/.local/share/claude/versions/2.1.327 (deleted)", now), pair("2.1.327", "2.1.327"), "replaced under the same name");
        assert_eq!(older("/usr/bin/node", Path::new("/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js")), None, "a package-manager install");
        assert_eq!(older("/usr/bin/zsh", now), None, "a process id another program took");
    }

    #[test]
    fn an_agent_with_a_folder_for_each_version_is_compared_by_that_folder() {
        let now = Path::new("/h/.codex/releases/0.172.0-x86_64-linux/bin/codex");
        let pair = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(older_release("/h/.codex/releases/0.172.0-x86_64-linux/bin/codex", now), None);
        assert_eq!(older_release("/h/.codex/releases/0.170.0-x86_64-linux/bin/codex", now), pair("0.170.0", "0.172.0"));
        assert_eq!(older_release("/h/.codex/releases/0.170.0-x86_64-linux/bin/codex (deleted)", now), pair("0.170.0", "0.172.0"), "its folder removed by the update");
        assert!(older_release("/h/.codex/releases/0.172.0-x86_64-linux/bin/codex (deleted)", now).is_some(), "replaced in the same place");
        assert_eq!(older_release("/usr/bin/node", Path::new("/usr/lib/node_modules/@openai/codex/bin/codex.js")), None, "a package-manager install");
        assert_eq!(older_release("/usr/bin/podman", Path::new("/usr/bin/codex")), None, "a Briefsafe's container");
        assert_eq!(older_release("/h/a/1/bin/codex", Path::new("/h/b/2/bin/codex")), None, "two places, not two versions");
    }

    #[test]
    fn a_moved_conversation_takes_its_map_over_an_empty_one() {
        let d = data("adopt-map");
        rec(&d, "old", serde_json::json!({"id": "old", "firstPrompt": "q"}));
        let map = |id: &str, n: usize| fs::write(d.root.join(format!("{id}.json")), serde_json::json!({"sessionId": id, "nodes": vec![serde_json::json!({"id": "a", "nid": "n"}); n]}).to_string()).unwrap();
        let nodes = |id: &str| serde_json::from_str::<Value>(&fs::read_to_string(d.root.join(format!("{id}.json"))).unwrap()).unwrap()["nodes"].as_array().unwrap().len();
        map("old", 2);
        map("new", 0);
        adopt(&d, "old", "new");
        assert_eq!(nodes("new"), 2, "the new number's start hook made an empty map first");
        assert_eq!(record_of(&d, "old").unwrap()["movedTo"], "new");
        rec(&d, "old2", serde_json::json!({"id": "old2"}));
        map("old2", 3);
        adopt(&d, "old2", "new");
        assert_eq!(nodes("new"), 2, "a map with nodes of its own is kept");
    }

    #[test]
    fn a_tab_without_a_session_in_front_shows_no_session() {
        let d = data("empty-focus");
        fs::write(latest_map(&d), r#"{"sessionId":"older"}"#).unwrap();
        assert_eq!(target(&d).as_deref(), Some("older"), "nothing chosen: the map that changed last");
        set_focus_empty(&d, "t1", "test", false);
        assert!(target(&d).is_none() && focus(&d).is_none(), "not the session seen before");
        set_focus(&d, "s1", "test");
        assert_eq!(target(&d).as_deref(), Some("s1"));
        assert!(!empty_chosen(&d));
    }

    #[test]
    fn moves_are_followed_to_the_end_and_a_loop_stops() {
        let d = data("moved");
        rec(&d, "a", serde_json::json!({"id":"a","movedTo":"b"}));
        rec(&d, "b", serde_json::json!({"id":"b","movedTo":"c"}));
        rec(&d, "c", serde_json::json!({"id":"c"}));
        assert_eq!(current_id(&d, "a"), "c");
        assert_eq!(current_id(&d, "none"), "none");
        rec(&d, "x", serde_json::json!({"id":"x","movedTo":"y"}));
        rec(&d, "y", serde_json::json!({"id":"y","movedTo":"x"}));
        assert!(["x", "y"].contains(&current_id(&d, "x").as_str()));
    }
    #[test]
    fn a_tab_is_paired_with_its_newest_session_that_has_not_moved() {
        let d = data("pair");
        rec(&d, "old", serde_json::json!({"id":"old","tab":"t1","lastActive":5}));
        rec(&d, "new", serde_json::json!({"id":"new","tab":"t1","lastActive":9}));
        rec(&d, "gone", serde_json::json!({"id":"gone","tab":"t1","lastActive":99,"movedTo":"new"}));
        rec(&d, "other", serde_json::json!({"id":"other","tab":"t2","lastActive":100}));
        assert_eq!(session_of_tab(&d, "t1").as_deref(), Some("new"));
        assert_eq!(session_of_tab(&d, "t3"), None);
    }
    #[test]
    fn a_take_over_keeps_the_time_of_last_activity() {
        let d = data("adopt-time");
        rec(&d, "x", serde_json::json!({"id":"x","lastActive":7}));
        rec(&d, "y", serde_json::json!({"id":"y"}));
        adopt(&d, "x", "y");
        assert_eq!(record_of(&d, "y").unwrap()["lastActive"], 7);
    }
    #[test]
    fn claude_codes_note_of_where_it_continued_is_read() {
        let id = "00000000-0000-4000-8000-000000000002";
        let text = format!("x\n{{\"continuedInSessionId\":\"00000000-0000-4000-8000-000000000001\"}}\n{{\"continuedInSessionId\":\"{id}\",\"a\":1}}\ny");
        assert_eq!(continued_in_text(&text).as_deref(), Some(id));
        assert_eq!(continued_in_text("nothing"), None);
        // /resume into a background session: only Claude Code's own system row counts, and only a recent one.
        let now = crate::clock::now_ms();
        let row = |kind: &str, ago: i64| serde_json::json!({"type": kind, "subtype": "local_command", "timestamp": crate::clock::rfc3339(now - ago * 1000),
            "content": "<local-command-stdout>Opening Fix the store, running in the background (5813148b)</local-command-stdout>"}).to_string();
        assert_eq!(opened_short(&row("system", 5), now).as_deref(), Some("5813148b"));
        assert_eq!(opened_short(&row("user", 5), now), None, "the same words in the conversation do not count");
        assert_eq!(opened_short(&row("system", 200), now), None, "an old opening does not count");
        assert_eq!(continued_in_text("\"continuedInSessionId\":\"short\""), None);
        assert_eq!(carried_on(&text).as_deref(), Some(id));
        assert_eq!(carried_on(&format!("{text}\n{{\"type\":\"user\"}}")), None, "the conversation went on here after the note");
        let command = [r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"<local-command-caveat>Caveat</local-command-caveat>"}}"#,
            r#"{"type":"user","message":{"role":"user","content":"<command-name>/background</command-name>\n<command-message>background</command-message>"}}"#,
            r#"{"type":"user","message":{"role":"user","content":"<local-command-stdout>(no content)</local-command-stdout>"}}"#].join("\n");
        assert_eq!(carried_on(&format!("{text}\n{command}")).as_deref(), Some(id), "the /background command's own rows after the note");
        assert_eq!(carried_on(&format!("{text}\n{command}\n{{\"type\":\"user\",\"message\":{{\"content\":\"hi\"}}}}")), None);
    }
    #[test]
    fn a_number_holding_another_conversation_is_not_taken_over() {
        let d = data("taken");
        rec(&d, "a", serde_json::json!({"id":"a","movedTo":"b"}));
        rec(&d, "b", serde_json::json!({"id":"b"}));
        rec(&d, "c", serde_json::json!({"id":"c","movedTo":"d"}));
        assert!(!taken(&d, "b", "a"), "its own continuation");
        assert!(taken(&d, "b", "x"), "another conversation moved into it");
        assert!(taken(&d, "c", "x"), "it moved on itself");
        assert!(!taken(&d, "new", "x"));
    }
    #[test]
    fn a_missed_take_over_is_finished() {
        let d = data("adopt");
        rec(&d, "old", serde_json::json!({"id":"old","cwd":"/h","firstPrompt":"question","tab":"t1","lastActive":5}));
        rec(&d, "new", serde_json::json!({"id":"new","cwd":"/h","lastActive":9}));
        fs::write(d.root.join("old.json"), "{\"nodes\":[]}").unwrap();
        adopt(&d, "old", "new");
        let n = record_of(&d, "new").unwrap();
        assert_eq!((n["firstPrompt"].as_str(), n["tab"].as_str(), n["id"].as_str()), (Some("question"), Some("t1"), Some("new")));
        assert!(d.root.join("new.json").exists(), "the map goes along");
        assert_eq!(current_id(&d, "old"), "new");
        assert_eq!(session_of_tab(&d, "t1").as_deref(), Some("new"));
    }
    #[test]
    fn a_session_without_a_transcript_resumes_where_its_conversation_is() {
        let d = data("resumable");
        rec(&d, "a", serde_json::json!({"id":"a","movedTo":"b"}));
        rec(&d, "b", serde_json::json!({"id":"b","movedTo":"c"}));
        rec(&d, "c", serde_json::json!({"id":"c"}));
        assert_eq!(resumable_by(&d, "c", |n| n == "a"), "a");
        assert_eq!(resumable_by(&d, "c", |n| n == "a" || n == "b"), "b");
        assert_eq!(resumable_by(&d, "c", |n| n == "c"), "c");
        assert_eq!(resumable_by(&d, "c", |_| false), "c");
    }
    #[test]
    fn a_number_with_nothing_behind_it_is_a_ghost_unless_a_saved_one_went_on_in_it() {
        let d = data("ghost");
        rec(&d, "a", serde_json::json!({"id":"a","movedTo":"b"}));
        rec(&d, "b", serde_json::json!({"id":"b"}));
        rec(&d, "c", serde_json::json!({"id":"c","agent":"codex"}));
        let all = all(&d);
        // No transcripts here (no HOME Briefsafes for these ids): "a" is not saved, so "b" has nothing behind it.
        assert!(ghost(&d, &all, "b"));
        assert!(!ghost(&d, &all, "c"), "Codex keeps its own conversations");
        fs::create_dir_all(alive_dir(&d)).unwrap();
        fs::write(alive_dir(&d).join("b"), "1").unwrap();
        assert!(!ghost(&d, &all, "b"), "a running one is no ghost");
    }
    #[test]
    fn a_move_that_did_not_hold_is_taken_back() {
        let d = data("moved-back");
        rec(&d, "a", serde_json::json!({"id":"a","movedTo":"b","firstPrompt":"text"}));
        assert_eq!(current_id(&d, "a"), "b");
        moved_back(&d, "a");
        assert_eq!(current_id(&d, "a"), "a");
        assert_eq!(record_of(&d, "a").unwrap()["firstPrompt"], "text");
    }
    #[test]
    fn the_chosen_session_comes_first() {
        let d = data("target");
        assert_eq!(target(&d), None);
        fs::write(latest_map(&d), r#"{"sessionId":"m"}"#).unwrap();
        assert_eq!(target(&d).as_deref(), Some("m"));
        rec(&d, "a", serde_json::json!({"id":"a","movedTo":"b"}));
        fs::write(focus_file(&d), r#"{"sessionId":"a"}"#).unwrap();
        assert_eq!(target(&d).as_deref(), Some("b"));
    }
    #[test]
    fn ending_marks_the_record_and_the_state() {
        let d = data("end");
        rec(&d, "a", serde_json::json!({"id":"a"}));
        mark_ended(&d, "a");
        assert_eq!(record_of(&d, "a").unwrap()["ended"], Value::Bool(true));
        let s = read_json(&state_dir(&d).join("a.json")).unwrap();
        assert_eq!((s["state"].as_str(), s["note"].as_str()), (Some("done"), Some("ended")));
    }
    #[test]
    fn heartbeat_zero_means_off() {
        let d = data("beat");
        fs::create_dir_all(alive_dir(&d)).unwrap();
        let p = alive_dir(&d).join("a");
        fs::write(&p, "123").unwrap();
        assert!(heartbeat(&p));
        mark_off(&d, "a");
        assert!(!heartbeat(&p));
        assert!(!heartbeat(&alive_dir(&d).join("none")));
    }
    #[test]
    fn a_transcript_without_the_persons_words_is_not_a_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let (empty, full) = (dir.path().join("e.jsonl"), dir.path().join("f.jsonl"));
        fs::write(&empty, "{\"type\":\"session-owner\"}\n{\"type\":\"cost-state\"}\n").unwrap();
        fs::write(&full, "{\"type\":\"session-owner\"}\n{\"type\":\"user\",\"message\":{}}\n").unwrap();
        assert!(!holds_conversation(&empty));
        assert!(holds_conversation(&full));
        assert!(!holds_conversation(&dir.path().join("none.jsonl")));
    }
}
