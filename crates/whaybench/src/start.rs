//! What happens before the window: the header of the record, the check of what the program needs,
//! and the way to the person's desktop. A missing part is told, never fatal, except
//! having no desktop to open a window on.
use std::{ffi::OsStr, path::{Path, PathBuf}, process::Command, sync::atomic::{AtomicBool, Ordering}, time::Duration};

use serde::{Deserialize, Serialize};
use wb_core::{log as record, paths, versions};

/// Components without which part of the product does not work, and what to do.
const NEEDED: [(&str, &str); 3] = [("Alacritty", "install the alacritty package"), ("wl-clipboard", "install wl-clipboard for the clipboard with the desktop"), ("GTK", "install the gtk4 development package")];

/// The commands a session uses, where every session finds them: one in the background keeps the environment of the
/// day it started, whose PATH may not have this build's folder. A file of another origin stays as it is.
fn link_commands() {
    let (Some(home), Some(bins)) = (std::env::var_os("HOME"), paths::own_exe().ok()) else { return };
    let Some(bins) = bins.parent().map(PathBuf::from) else { return };
    let dir = PathBuf::from(home).join(".local/bin");
    let _ = std::fs::create_dir_all(&dir);
    for name in ["whaybench", "whaybench-view", "whaybench-briefsafe", "whaybench-files"] {
        let (link, target) = (dir.join(name), bins.join(name));
        if !target.exists() { continue; }
        let ours = std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink());
        if ours { let _ = std::fs::remove_file(&link); }
        if (ours || !link.exists())
            && let Err(e) = std::os::unix::fs::symlink(&target, &link) { record::warn("run", "command not linked", &e.to_string(), &[("command", name.to_string())]); }
    }
}

pub fn prepare() -> Result<(), String> {
    link_commands();
    let runtime = std::env::var("XDG_RUNTIME_DIR").map(PathBuf::from).map_err(|_| "XDG_RUNTIME_DIR is not set: start from a desktop session".to_string())?;
    let env = std::env::var("WAYLAND_DISPLAY").ok();
    let host = versions::host_socket(env.as_deref(), &runtime, versions::desktop_shell_socket);
    record::header(&format!("environment · user={} desktop={} session_type={} input_method={}", var("USER"), var("XDG_CURRENT_DESKTOP"), var("XDG_SESSION_TYPE"), input_method()));

    let host = host.ok_or("no desktop Wayland socket found: start from a Wayland desktop session")?;
    // winit reads this when it opens the window. Set before any thread starts reading the environment.
    unsafe { std::env::set_var("WAYLAND_DISPLAY", &host) };
    record::decide("run", "display connected", "the user's desktop socket", &[("socket", host)]);
    // WSL's GPU has no render node, only /dev/dxg, and Mesa picks llvmpipe unless told to use d3d12. The window and
    // every app inside inherit it; a choice the person made in GALLIUM_DRIVER is kept.
    if Path::new("/dev/dxg").exists() && std::env::var_os("GALLIUM_DRIVER").is_none() {
        unsafe { std::env::set_var("GALLIUM_DRIVER", "d3d12") };
        record::decide("screen", "drawing on d3d12", "WSL's GPU is /dev/dxg", &[]);
    }

    let (early, rest) = versions::read_components(Duration::from_millis(500), Duration::from_secs(20));
    let mut version = vec![("Whaybench".to_string(), format!("{} ({})", env!("CARGO_PKG_VERSION"), env!("WB_COMMIT"))), ("Rust".to_string(), env!("WB_RUSTC").to_string()), ("Smithay".to_string(), env!("WB_SMITHAY").to_string())];
    version.extend(early);
    record::header(&format!("versions · {}", fields(&version)));
    record::header(&format!("settings · detail={}", record::value(&std::env::var(record::ENV_TRACE).unwrap_or_default())));
    record::header("open before · none");

    // The comparison and the check need every version; slow programs must not hold up the window.
    std::thread::spawn(move || {
        let late = rest();
        if !late.is_empty() { record::header(&format!("versions+ · {}", fields(&late))); }
        version.extend(late);
        let release = versions::parse_release(include_str!(concat!(env!("OUT_DIR"), "/release.toml")));
        for (name, tested, now) in versions::differences(&release, &version) {
            record::warn("run", "component version differs", "differs from the release record; running on", &[("name", name), ("tested", tested), ("now", now)]);
        }
        check_needed(&version);
    });
    Ok(())
}

fn fields(v: &[(String, String)]) -> String {
    v.iter().map(|(k, x)| format!("{k}={}", record::value(x))).collect::<Vec<_>>().join(" ")
}
fn var(k: &str) -> String { std::env::var(k).unwrap_or_default() }

/// Whether fcitx5 inside Whaybench is the input method: when it is installed and settings.json does not say
/// `"input_method": "host"`.
pub fn builtin_input_method(data: &paths::Data) -> bool {
    let host = std::fs::read_to_string(data.root.join("settings.json")).ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .is_some_and(|v| v["input_method"] == "host");
    let fcitx = Command::new("fcitx5").arg("--version").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success());
    record::decide("input", "input method", if host { "settings.json says host" } else if fcitx { "fcitx5 is installed" } else { "no fcitx5" }, &[("built_in", (fcitx && !host).to_string())]);
    fcitx && !host
}

/// Asks the running fcitx5 to attach to this display too; with none running (a WSL session has none), starts one on
/// it that keeps running after it. Off the main thread: fcitx5 connects back, which needs the event loop running.
pub fn attach_input_method(socket: &OsStr) {
    let path = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_default().join(socket);
    std::thread::spawn(move || {
        let quiet = || std::process::Stdio::null();
        // Asked only when one runs: fcitx5 ships a D-Bus service, so a call to its name would start a bare fcitx5
        // without this display's environment, report it attached, and leave composed input dead (seen under WSL).
        let running = Command::new("dbus-send").args(["--session", "--print-reply", "--dest=org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus.NameHasOwner", "string:org.fcitx.Fcitx5"])
            .stderr(quiet()).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("boolean true"));
        let asked = running && Command::new("dbus-send").args(["--session", "--print-reply", "--dest=org.fcitx.Fcitx5", "/controller", "org.fcitx.Fcitx.Controller1.OpenWaylandConnection", &format!("string:{}", path.display())])
            .stdout(quiet()).stderr(quiet()).status().is_ok_and(|s| s.success());
        if asked { return record::decide("input", "fcitx5 attached", "the running fcitx5 opened this display", &[]); }
        // --keep: it outlives this display, so the next Whaybench (a restart starts it before this one ends) finds it.
        // Without it fcitx5 exits with its first display and the new one is left attached to nothing. The long form:
        // fcitx5 before 5.1.15 (Ubuntu 24.04 has 5.1.7) lists -k but its parser refuses it, and then does not start.
        // Its texts (input method names, engine settings) in Whaybench's language when a locale of it exists: the
        // system's own locale (English under WSL, C in some images) would give fcitx5 those texts instead.
        let messages = messages_locale(wb_core::i18n::lang());
        let start = |args: &[&str]| {
            let mut c = Command::new("fcitx5");
            c.args(args).env("WAYLAND_DISPLAY", &path).stdout(quiet()).stderr(quiet());
            if let Some(l) = &messages { c.env("LC_MESSAGES", l).env("LANGUAGE", wb_core::i18n::lang()); }
            c.status().is_ok_and(|s| s.success())
        };
        // One that knows no --keep at all still starts without it, so composed input works.
        if start(&["-d", "--keep"]) { record::decide("input", "fcitx5 started", "none was running", &[("keep", "yes".into())]); }
        else if start(&["-d"]) { record::decide("input", "fcitx5 started", "none was running; this fcitx5 has no --keep", &[("keep", "no".into())]); }
        else { record::warn("input", "no input method", "fcitx5 did not start; Korean and other composed input will not work", &[]); }
    });
}

fn input_method() -> String {
    ["XMODIFIERS", "GTK_IM_MODULE", "QT_IM_MODULE"].iter().map(|k| var(k)).find(|v| !v.is_empty()).unwrap_or_default()
}

fn check_needed(parts: &[(String, String)]) {
    for (name, advice) in NEEDED {
        let now = parts.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str());
        if now == Some(versions::MISSING) {
            record::warn("run", "component missing", advice, &[("name", name.to_string())]);
        }
    }
}

/// What a new conversation tab starts with.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct TermOpen { pub attach: Option<String>, pub resume: Option<String>, pub map_from: Option<String>, #[serde(default)] pub agent: Option<String>,
    /// The Briefsafe the conversation is of, known when it was asked for: closed by then, the tab does not open.
    #[serde(default)] pub briefsafe: Option<String>,
    /// Asked for by an agent, not the person.
    #[serde(default)] pub by_agent: bool }

fn new_tab_id() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{:012x}", (nanos ^ ((std::process::id() as u128) << 40)) & 0xffff_ffff_ffff)
}

/// The panel app id of a conversation tab carries its tab id, so the panel knows which tab it is.
pub const TERM_APP: &str = "whaybench-term";

/// The command for a conversation tab (Alacritty showing the relay, the relay holding Claude Code), and the tab's id.
pub fn terminal_command(open: &TermOpen, data: &paths::Data) -> Result<(String, String), String> {
    let config = wb_core::theme::write_terminal_config(data).map_err(|e| e.to_string())?;
    let relay = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("whaybench-term");
    let tab = new_tab_id();
    // The terminal knows its tab too: a link opened from it goes to the views of this tab's session.
    let q = |s: &str| wb_core::agents::shell_quote(Path::new(s)).map_err(|e| e.to_string());
    let mut command = format!("exec env WHAYBENCH_TAB={tab} {} alacritty --class {TERM_APP}-{tab} --config-file {} -e {} --tab {tab}", agent_env(open, data)?, q(&config.to_string_lossy())?, q(&relay.to_string_lossy())?);
    // Every value from a request is quoted: a map path or a session number must never become shell syntax.
    if let Some(a) = &open.attach { command += &format!(" --attach {}", q(a)?); }
    if let Some(r) = &open.resume { command += &format!(" --resume {}", q(r)?); }
    if let Some(m) = &open.map_from { command += &format!(" --map-from {}", q(m)?); }
    if let Some(p) = &open.briefsafe { command += &format!(" --briefsafe {}", q(p)?); }
    Ok((command, tab))
}

/// The tab's agent, as variables for the relay and all it starts: the one asked for, else the agent of the session it
/// opens or takes its map from, else Claude Code. An add-on's settings folder is made by the relay, once the person has
/// confirmed the add-on.
fn agent_env(open: &TermOpen, data: &paths::Data) -> Result<String, String> {
    let of_session = || [&open.attach, &open.resume, &open.map_from].into_iter().flatten()
        .find_map(|s| wb_core::sessions::record_of(data, s)?.get("agent")?.as_str().map(String::from));
    let id = open.agent.clone().or_else(of_session).unwrap_or_else(|| wb_core::agents::CLAUDE.into());
    if id == wb_core::agents::CLAUDE { return Ok(format!("{}={id}", wb_core::agents::ENV_AGENT)); }
    wb_core::agents::load(&data.root, &id).map_err(|e| e.to_string())?;
    Ok(format!("{}={id}", wb_core::agents::ENV_AGENT))
}

/// A command for the log: a viewer's terminal without what it shows (a Briefsafe's file names are its content).
fn without_shown(command: &str) -> &str {
    if command.contains(&format!("--class {} ", wb_core::view::TERM_APP)) { command.split(" -e ").next().unwrap_or("") } else { command }
}

/// An app that belongs in a panel: it gets our socket, the data directory and the run.
/// The apps this run started, waited for when they end so none is left as a zombie.
static APPS: std::sync::Mutex<Vec<std::process::Child>> = std::sync::Mutex::new(Vec::new());

/// Whaybench's own panels, started again when they crash: (process, how to start it again, when it was started).
struct Panel { child: std::process::Child, command: String, socket: std::ffi::OsString, data: paths::Data, run: String, starts: Vec<std::time::Instant> }
static PANELS: std::sync::Mutex<Vec<Panel>> = std::sync::Mutex::new(Vec::new());
/// A panel that crashes this often in a minute is left closed: starting it again would only crash again.
const PANEL_STARTS_PER_MINUTE: usize = 3;

/// One of Whaybench's own panels: like an app, but started again if it ends by a crash. Closed on purpose, it exits
/// with success and stays closed.
pub fn spawn_panel(command: &str, socket: &OsStr, data: &paths::Data, run: &str) -> Option<u32> {
    let child = start_app(command, socket, data, run)?;
    let pid = child.id();
    PANELS.lock().unwrap().push(Panel { child, command: command.into(), socket: socket.into(), data: data.clone(), run: run.into(), starts: vec![std::time::Instant::now()] });
    Some(pid)
}

/// Called often: the apps that have ended are waited for; a crashed panel is started again.
pub fn reap_apps() {
    // One out on the desktop that ended (the person closed it) leaves the list: its number may go to another program.
    let mut ended = Vec::new();
    APPS.lock().unwrap().retain_mut(|c| { let done = matches!(c.try_wait(), Ok(Some(_))); if done { ended.push(c.id()); } !done });
    if !ended.is_empty() { OUTSIDE.lock().unwrap().retain(|p| !ended.contains(p)); }
    let mut panels = PANELS.lock().unwrap();
    let mut again = Vec::new();
    panels.retain_mut(|p| match p.child.try_wait() {
        Ok(Some(status)) if !status.success() => {
            p.starts.retain(|s| s.elapsed() < std::time::Duration::from_secs(60));
            let fields = [("command", p.command.clone()), ("status", status.to_string())];
            if p.starts.len() < PANEL_STARTS_PER_MINUTE {
                record::warn("screen", "panel started again", "it ended by a crash", &fields);
                if let Some(child) = start_app(&p.command, &p.socket, &p.data, &p.run) {
                    p.starts.push(std::time::Instant::now());
                    again.push(Panel { child, command: p.command.clone(), socket: p.socket.clone(), data: p.data.clone(), run: p.run.clone(), starts: std::mem::take(&mut p.starts) });
                }
            } else {
                record::error("screen", "panel left closed", &fields);
                wb_core::status::say(&p.data, wb_core::i18n::t("panel-left-closed"), 10);
            }
            false
        }
        Ok(Some(_)) => false,
        _ => true,
    });
    panels.extend(again);
    drop(panels);
    // SAFETY: waitpid on one known child with WNOHANG only reaps it if it has ended.
    LEFT.lock().unwrap().retain(|pid| unsafe { libc::waitpid(*pid, std::ptr::null_mut(), libc::WNOHANG) } == 0);
}

/// At the very start: a restart keeps the process, so the apps the run before started are its children still. Those
/// that ended are reaped now; the others are remembered and reaped when they end (reap_apps).
pub fn reap_left_over() {
    let me = std::process::id().to_string();
    let left: Vec<i32> = std::fs::read_dir("/proc").into_iter().flatten().flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()
            .and_then(|t| t.rsplit_once(") ").map(|(_, rest)| rest.split(' ').nth(1) == Some(me.as_str()))).unwrap_or(false))
        .collect();
    *LEFT.lock().unwrap() = left;
    reap_apps();
}

/// Children of the run before a restart, not yet ended.
static LEFT: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());

/// The apps inside open links and files with xdg-open (a terminal's link, Claude Code's login page). Theirs goes to
/// the view panel: a browser started from inside would otherwise hand the address to one already
/// running on the desktop and show it there. Returns the folder to put first in PATH, with its colon.
fn open_shim(data: &paths::Data, bins: &str) -> String {
    let dir = data.cache().join("bin");
    let script = format!("#!/bin/sh\n# Whaybench: what the apps inside open goes to the view panel.\nexec '{bins}/whaybench-view' open \"$@\"\n");
    let file = dir.join("xdg-open");
    if std::fs::read_to_string(&file).ok().as_deref() != Some(script.as_str()) {
        use std::os::unix::fs::PermissionsExt;
        let written = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, &script))
            .and_then(|_| std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)));
        if let Err(e) = written { record::warn("screen", "open shim not made", &e.to_string(), &[]); return String::new(); }
    }
    format!("{}:", dir.display())
}

/// Set once the window's GPU is offered to the apps through linux-dmabuf.
pub static GPU_APPS: AtomicBool = AtomicBool::new(false);

/// Ends one of Whaybench's panels, not as a crash: it is not started again. The program ending is not a close for it
/// (a view or a map branch closed for good is forgotten), so it comes back as it was.
pub fn end_panel(pid: u32) {
    let mut panels = PANELS.lock().unwrap();
    // Waited for as any app once it ends, not left as a zombie.
    if let Some(i) = panels.iter().position(|p| p.child.id() == pid) { APPS.lock().unwrap().push(panels.remove(i).child); }
    drop(panels);
    unsafe { libc::kill(pid as i32, libc::SIGTERM); }
}

/// One of Whaybench's own panels ended at once (SIGKILL: it does not run, so it could not end itself) and taken off the
/// panels started again on a crash, so its new one is started by the caller, where it was: its command, if it was one.
pub fn kill_panel(pid: u32) -> Option<String> {
    let mut panels = PANELS.lock().unwrap();
    let i = panels.iter().position(|p| p.child.id() == pid)?;
    let p = panels.remove(i);
    let command = p.command.clone();
    APPS.lock().unwrap().push(p.child);
    drop(panels);
    // Safety: a signal to our own child, still listed as ours a moment ago.
    unsafe { libc::kill(pid as i32, libc::SIGKILL); }
    Some(command)
}

/// A command line as `sh -c` runs it again, each argument quoted.
pub fn exec_line(args: &[String]) -> String {
    format!("exec {}", args.iter().map(|a| format!("'{}'", a.replace('\'', "'\\''"))).collect::<Vec<_>>().join(" "))
}

/// A UTF-8 locale of the language (`ko` → `ko_KR.utf8`) among those the system has, for a program's texts.
fn messages_locale(lang: &str) -> Option<String> {
    if lang.is_empty() || lang == "en" { return None; }
    let all = Command::new("locale").arg("-a").output().ok()?;
    pick_locale(&String::from_utf8_lossy(&all.stdout), lang)
}

fn pick_locale(list: &str, lang: &str) -> Option<String> {
    let base = lang.split(['-', '_']).next()?;
    list.lines().map(str::trim).find(|l| l.split('_').next() == Some(base) && l.to_lowercase().replace('-', "").ends_with(".utf8")).map(String::from)
}

/// Panels moved out to the desktop, by process: they end with Whaybench, or its next start would show them twice.
static OUTSIDE: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// An app on another display (the desktop's): its process, to bring it back or end it with Whaybench.
pub fn spawn_outside(command: &str, display: &OsStr, data: &paths::Data, run: &str) -> Option<u32> {
    let c = start_app(command, display, data, run)?;
    let pid = c.id();
    // Listed out here before it can be waited for: ended before it was listed, it would stay listed.
    OUTSIDE.lock().unwrap().push(pid);
    APPS.lock().unwrap().push(c);
    Some(pid)
}

/// Ends the panels out on the desktop: Whaybench is ending.
pub fn end_outside() {
    for pid in OUTSIDE.lock().unwrap().drain(..) { unsafe { libc::kill(pid as i32, libc::SIGTERM); } }
}

/// The panel came back: its process out there is no longer Whaybench's to end.
pub fn forget_outside(pid: u32) { OUTSIDE.lock().unwrap().retain(|p| *p != pid); }

/// Whether this process is one Whaybench started out on the desktop and is still running.
pub fn is_outside(pid: u32) -> bool { OUTSIDE.lock().unwrap().contains(&pid) }

pub fn spawn_app(command: &str, socket: &OsStr, data: &paths::Data, run: &str) {
    if let Some(c) = start_app(command, socket, data, run) { APPS.lock().unwrap().push(c); }
}

fn start_app(command: &str, socket: &OsStr, data: &paths::Data, run: &str) -> Option<std::process::Child> {
    // The program's own commands (whaybench-briefsafe and the like) are found by the apps and by Claude Code.
    let bins = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())).map(|d| d.to_string_lossy().to_string()).unwrap_or_default();
    let shims = open_shim(data, &bins);
    let path = format!("{shims}{bins}:{}", std::env::var("PATH").unwrap_or_default());
    // Programs that pick a browser by BROWSER first (Codex's sign-in, through the webbrowser crate, which under WSL
    // would otherwise go to the Windows browser) get the same way to the panel's browser as xdg-open: one browser,
    // the one the agent sees too.
    let browser = data.cache().join("bin").join("xdg-open");
    let umask = wb_core::paths::user_umask();
    let mut sh = Command::new("sh");
    // The apps write in the person's folders: their umask, not Whaybench's private one.
    // SAFETY: umask is async-signal-safe.
    unsafe { std::os::unix::process::CommandExt::pre_exec(&mut sh, move || { libc::umask(umask); Ok(()) }); }
    let started = sh.arg("-c").arg(command)
        .env("PATH", path)
        .env("WAYLAND_DISPLAY", socket)
        .envs((!shims.is_empty()).then(|| ("BROWSER", browser.as_os_str())))
        // Inside, Korean and other input methods come through this compositor's text input; a GTK or Qt module of
        // the desktop's input method would talk past it and the apps would get no composed text.
        .env_remove("GTK_IM_MODULE").env_remove("QT_IM_MODULE")
        // Without linux-dmabuf (no render node, as under WSLg) Mesa would look for a GPU device, warn and fall back
        // to drawing on the CPU anyway, so it is told to from the start. Under WSL GALLIUM_DRIVER=d3d12 (set at
        // start) still draws on the GPU and hands over the result in shared memory.
        .envs((!GPU_APPS.load(Ordering::Relaxed)).then_some(("LIBGL_ALWAYS_SOFTWARE", "1")))
        .env(paths::ENV_DATA_DIR, Path::new(&data.root))
        .env(record::ENV_RUN, run)
        .spawn();
    match started {
        Ok(c) => {
            // A command naming a Briefsafe's open place carries its file names: only the program is logged.
            let open = data.cache().join("open");
            let logged = if command.contains(&*open.to_string_lossy()) { command.split_whitespace().next().unwrap_or("") } else { without_shown(command) }.to_string();
            record::decide("screen", "app started", "a requested app", &[("command", logged), ("process", c.id().to_string())]);
            Some(c)
        }
        Err(e) => { record::error("screen", "app not started", &[("command", command.split_whitespace().next().unwrap_or("").to_string()), ("error", e.to_string())]); None }
    }
}

#[cfg(test)]
mod panel_tests {
    use super::*;
    #[test]
    fn one_out_on_the_desktop_that_ended_leaves_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let data = paths::Data::new(dir.path().to_path_buf());
        let pid = spawn_outside("exit 0", OsStr::new("none"), &data, "test").unwrap();
        assert!(is_outside(pid));
        for _ in 0..100 {
            reap_apps();
            if !is_outside(pid) { break; }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!is_outside(pid), "its number is not kept to be ended later: another program may have it by then");
    }

    #[test]
    fn a_locale_of_the_language_is_picked_among_the_systems() {
        let list = "C\nC.utf8\nen_US.utf8\nko_KR.utf8\nPOSIX\n";
        assert_eq!(pick_locale(list, "ko").as_deref(), Some("ko_KR.utf8"));
        assert_eq!(pick_locale(list, "ja"), None, "none made for it");
        assert_eq!(pick_locale("ko_KR.UTF-8\n", "ko").as_deref(), Some("ko_KR.UTF-8"));
    }

    #[test]
    fn a_command_line_runs_again_as_it_was() {
        let line = exec_line(&["/a b/whaybench-panel".into(), "map".into(), "it's".into()]);
        assert_eq!(line, "exec '/a b/whaybench-panel' 'map' 'it'\\''s'");
        let out = Command::new("sh").arg("-c").arg(line.replacen("exec ", "printf '%s|' ", 1)).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "/a b/whaybench-panel|map|it's|");
    }

    #[test]
    fn a_crashed_panel_starts_again_a_few_times_a_closed_one_stays_closed() {
        let dir = tempfile::tempdir().unwrap();
        let data = paths::Data::new(dir.path().to_path_buf());
        let count = dir.path().join("starts");
        spawn_panel(&format!("echo x >> '{}'; exit 3", count.display()), OsStr::new("none"), &data, "test");
        spawn_panel("exit 0", OsStr::new("none"), &data, "test");
        for _ in 0..100 {
            reap_apps();
            if PANELS.lock().unwrap().is_empty() { break; }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(PANELS.lock().unwrap().is_empty(), "both end: one closed, one left closed after its starts");
        assert_eq!(std::fs::read_to_string(&count).unwrap().lines().count(), PANEL_STARTS_PER_MINUTE);
    }
}

#[cfg(test)]
mod agent_tests {
    use super::*;

    #[test]
    fn a_viewers_terminal_is_logged_without_what_it_shows() {
        let viewer = format!("exec alacritty --class {} --config-file '/c' -e 'podman' 'exec' '-it' 'up' 'less' '+G' '/tmp/client.log'", wb_core::view::TERM_APP);
        assert_eq!(without_shown(&viewer), format!("exec alacritty --class {} --config-file '/c'", wb_core::view::TERM_APP));
        for other in ["firefox --new-tab 'https://a.example'", "exec alacritty --class whaybench-term-1 --config-file '/c' -e '/w' --tab 1"] { assert_eq!(without_shown(other), other); }
    }

    #[test]
    fn a_tab_runs_the_agent_asked_for_else_its_sessions_else_claude_code() {
        let dir = tempfile::tempdir().unwrap();
        let data = paths::Data::new(dir.path().to_path_buf());
        wb_core::addons::install_bundled(&data);
        std::fs::create_dir_all(dir.path().join("sessions")).unwrap();
        std::fs::write(dir.path().join("sessions/cx.json"), r#"{"id":"cx","agent":"codex"}"#).unwrap();
        std::fs::write(dir.path().join("sessions/cl.json"), r#"{"id":"cl"}"#).unwrap();
        let env = |open: TermOpen| agent_env(&open, &data).unwrap();
        assert_eq!(env(TermOpen::default()), "WHAYBENCH_AGENT=claude");
        assert_eq!(env(TermOpen { resume: Some("cl".into()), ..Default::default() }), "WHAYBENCH_AGENT=claude");
        assert_eq!(env(TermOpen { resume: Some("cx".into()), ..Default::default() }), "WHAYBENCH_AGENT=codex");
        assert_eq!(env(TermOpen { agent: Some("codex".into()), ..Default::default() }), "WHAYBENCH_AGENT=codex");
        assert!(!dir.path().join("codex").exists(), "nothing is written before the person confirms the add-on");
        // Claude Code asked for, on a Codex session's map: Claude Code.
        assert_eq!(env(TermOpen { map_from: Some("cx".into()), agent: Some("claude".into()), ..Default::default() }), "WHAYBENCH_AGENT=claude");
        std::fs::remove_dir_all(dir.path().join("addons/agents/codex")).unwrap();
        assert!(agent_env(&TermOpen { resume: Some("cx".into()), ..Default::default() }, &data).is_err(), "a deleted add-on is said, not run as Claude Code");
        // A map path with shell syntax stays one argument.
        let (cmd, _) = terminal_command(&TermOpen { map_from: Some("/x'; touch /tmp/pwned; '".into()), ..Default::default() }, &data).unwrap();
        assert!(cmd.contains(r"--map-from '/x'\''; touch /tmp/pwned; '\''"), "{cmd}");
    }
}
