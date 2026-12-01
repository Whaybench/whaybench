//! The view panel: what the AI makes and what the person opens, without a browser's own bars. It goes with
//! a session: choosing another session brings that session's views back, so two conversations can share one view.
use std::{cell::RefCell, collections::HashMap, path::Path, rc::Rc, time::UNIX_EPOCH};

use gtk::{gio, glib, prelude::*};
use crate::web::{self, escape, Page};
use serde_json::{json, Value};
use wb_core::{log as record, paths::Data, sessions, status, view::{self, History, Link}};
use webkit6::prelude::*;

/// Sent to the page for `whaybench-view read`. `ALL`: the whole page, otherwise only the text inside the window.
const READ_SCRIPT: &str = r#"(function(all){
  var sel = String(window.getSelection ? window.getSelection() : '').trim();
  var lines = [];
  if (all) { lines = (document.body ? document.body.innerText : '').split('\n'); }
  else if (document.body) {
    var walk = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT), n, range = document.createRange();
    while ((n = walk.nextNode())) {
      if (!n.textContent.trim()) continue;
      var tag = n.parentElement ? n.parentElement.tagName : '';
      if (tag === 'SCRIPT' || tag === 'STYLE') continue;
      range.selectNodeContents(n);
      var r = range.getBoundingClientRect();
      if (r.height > 0 && r.bottom > 0 && r.top < window.innerHeight && r.right > 0 && r.left < window.innerWidth) lines.push(n.textContent.trim());
    }
  }
  var out = {title: document.title, selected: sel ? sel.split('\n') : [], text: lines.map(function(l){return l.trim();}).filter(Boolean)};
  return JSON.stringify(out);
})(ALL)"#;

struct V {
    d: Data,
    name: String,
    link: Link,
    /// The session whose views are here; none for a view held on one thing, or when no session is chosen.
    followed: Option<String>,
    /// The followed session is a Briefsafe's: its pages leave the panel when the Briefsafe closes.
    of_briefsafe: bool,
    /// Files the host itself asked this view to show: shown whatever the view follows.
    own: std::collections::HashSet<String>,
    hist: History,
    /// The page a PDF was asked to open at, for the next display.
    page: Option<u32>,
    /// The theme the pages drawn here were drawn in.
    style: String,
    /// When each picture file was last taken, to see a new one.
    seen: HashMap<String, u128>,
    /// What the watches are for now (`watch_key`): the theme, the followed session and its root, the open roots.
    watched: Option<String>,
    web: webkit6::WebView,
    place: gtk::Label,
    tie: gtk::Button,
    back: gtk::Button,
    forward: gtk::Button,
    drop_it: gtk::Button,
    win: gtk::ApplicationWindow,
}
type Shared = Rc<RefCell<V>>;

fn modified(p: &Path) -> Option<u128> { Some(std::fs::metadata(p).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos()) }

fn page_style(d: &Data) -> String {
    let p = Page::of(d);
    format!("{}main{{padding:14px 18px}} .path{{font-size:12px;opacity:.65;padding:8px 18px 0}}\
             pre{{font-size:13px;line-height:1.5;margin:0}} td,th{{padding:3px 8px}} img{{max-width:100%}}", p.base("15px/1.6"))
}

fn wrapped(d: &Data, path: &str, body: &str) -> String {
    format!("<!doctype html><meta charset='utf-8'><title>{0}</title><style>{1}</style><div class='path'>{0}</div><main>{body}</main>", escape(path), page_style(d))
}

/// A page for what a browser engine would only offer as a download: Markdown drawn, other text as it is.
fn text_page(d: &Data, path: &str) -> Option<String> {
    let low = path.to_lowercase();
    let shown_as_is = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".html", ".htm", ".mp4", ".webm", ".pdf"];
    if view::is_web(path) || shown_as_is.iter().any(|e| low.ends_with(e)) { return None; }
    // Regular files only, without waiting on a pipe, the first 2 MB (a Briefsafe's files are its agents' to make).
    // A file of a Briefsafe's folder is read beneath the folder, no link on the way: it may have become one since it
    // was checked.
    let in_folder = wb_core::roots::briefsafe_root_of(d, Path::new(path)).and_then(|st| {
        let folder = std::fs::canonicalize(&st.folder).ok()?;
        Some((Path::new(path).strip_prefix(&folder).ok()?.to_path_buf(), folder))
    });
    let read = match &in_folder {
        Some((rel, folder)) => wb_core::beneath::read(folder, rel, 2_000_000),
        None => wb_core::paths::read_untrusted(Path::new(path), 2_000_000),
    };
    let bytes = match read { Ok(b) => b, Err(e) => return Some(wrapped(d, path, &wb_core::i18n::f("read-failed-3", &[("a1", (escape(&e.to_string())).to_string())]))) };
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(2_000_000)]).to_string();
    if low.ends_with(".md") || low.ends_with(".markdown") {
        // A Briefsafe's own HTML in its Markdown is shown as text: it could name files outside the Briefsafe.
        let raw = if wb_core::beneath::split(Path::new(path)).is_some() || wb_core::roots::briefsafe_root_of(d, Path::new(path)).is_some() { web::RawHtml::AsText } else { web::RawHtml::Kept };
        return Some(wrapped(d, path, &web::markdown(&text, raw)));
    }
    Some(wrapped(d, path, &format!("<pre>{}</pre>", escape(&text))))
}

fn file_uri(path: &str) -> String { if view::is_web(path) { path.to_string() } else { gio::File::for_path(path).uri().to_string() } }

fn title_for(path: &str) -> String {
    if view::is_web(path) {
        let host = path.split("://").nth(1).unwrap_or(path).split('/').next().unwrap_or(path);
        return wb_core::i18n::f("web", &[("host", (host).to_string())]);
    }
    wb_core::i18n::f("document-2", &[("a1", (Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()).to_string())])
}

fn short(id: Option<&str>) -> String { id.map(|s| s.chars().take(8).collect()).unwrap_or_else(|| wb_core::i18n::t("none").to_string()) }

fn session_label(d: &Data, id: &str, keep: usize) -> String {
    let n = sessions::session_name(d, id);
    let n = if n.is_empty() { id.to_string() } else { n };
    n.chars().take(keep).collect()
}

fn session_now(v: &V) -> Option<String> {
    match &v.link {
        Link::Follow => sessions::target(&v.d),
        Link::Session(s) => Some(sessions::current_id(&v.d, s)),
        Link::Target(..) => None,
    }
}

fn own_picture(d: &Data, session: &str) -> std::path::PathBuf { wb_core::roots::for_session(d, session).root.join("show").join(session).join("latest.html") }

/// What this session's history has already taken of its own picture.
fn read_taken(v: &V) -> HashMap<String, u128> {
    wb_core::paths::read_kept(&v.hist.dir.join("taken.json"))
}

fn write_taken(v: &V) {
    let Some(s) = &v.followed else { return };
    let own = own_picture(&v.d, s).to_string_lossy().to_string();
    let kept: HashMap<&String, &u128> = v.seen.iter().filter(|(k, _)| **k == own).collect();
    let _ = wb_core::paths::create_dir_all(&v.hist.dir);
    let _ = wb_core::paths::write_atomic(&v.hist.dir.join("taken.json"), json!(kept).to_string());
}

/// Keeps a copy of a picture in the history, so the next one does not overwrite it; relative links still lead to where
/// it was written.
fn keep_picture(v: &V, path: &Path) -> Option<String> {
    // In a Briefsafe's open place read without following a link its agents left (`beneath`).
    let page = wb_core::paths::read_text(path).ok()?;
    let base = format!("<base href=\"{}/\">", file_uri(&path.parent()?.to_string_lossy()));
    let page = if page.contains("<head>") { page.replacen("<head>", &format!("<head>{base}"), 1) } else { format!("{base}{page}") };
    let name = std::time::SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_nanos();
    let copy = v.hist.dir.join(format!("{name}.html"));
    wb_core::paths::write_atomic(&copy, page).ok()?;
    Some(copy.to_string_lossy().to_string())
}

/// A file in a temporary folder will be gone one day, and with it what this session showed: the history keeps a copy.
/// Elsewhere the file itself is shown, as it is now.
/// The Briefsafe of the session this view follows, if it is one's.
fn briefsafe_followed(v: &V) -> Option<wb_core::roots::Stub> {
    let id = wb_core::roots::Roots::new(v.d.clone()).briefsafe_of(v.followed.as_deref()?)?;
    wb_core::roots::stubs(&v.d).into_iter().find(|st| st.id == id)
}

/// Whether a Briefsafe's view may show this: a web page (http, https), or a file whose real path is in the Briefsafe.
fn in_briefsafe(s: &wb_core::roots::Stub, path: &str) -> bool {
    if path.starts_with("http://") || path.starts_with("https://") { return true; }
    let Ok(real) = std::fs::canonicalize(path.strip_prefix("file://").unwrap_or(path)) else { return false };
    [s.folder.clone(), s.stored().root].iter().filter_map(|r| std::fs::canonicalize(r).ok()).any(|r| real.starts_with(r))
        // Never where the data rests in its folder (a vault's encrypted files and key file): it is shown at its open place.
        && !std::fs::canonicalize(s.folder.join(wb_core::roots::BRIEFSAFE_DATA)).is_ok_and(|r| real.starts_with(&r) && !s.stored().root.starts_with(&r))
}

/// `own`: a request of the host's (this view's own, which only the host can leave): shown wherever it is, as the host
/// may give a Briefsafe's view anything (spec 3.22: host -> Briefsafe is allowed).
fn lasting(v: &V, path: &str, own: bool) -> Option<String> {
    let p = Path::new(path);
    // A Briefsafe session's request opens only what is in the Briefsafe (its folder or its data), by real path: never a
    // host file named through `..`, a link or a file:// address (spec 3.22).
    if let Some(s) = briefsafe_followed(v).filter(|_| !own) {
        if path.starts_with("http://") || path.starts_with("https://") { return Some(path.to_string()); }
        let path = path.strip_prefix("file://").unwrap_or(path);
        let real = std::fs::canonicalize(path).ok()?;
        if !in_briefsafe(&s, path) { wb_core::log::warn("view", "request refused", "a Briefsafe's view asked for a path outside the Briefsafe", &[("briefsafe", s.id.clone())]); return None; }
        if let Ok(rel) = real.strip_prefix(std::fs::canonicalize(s.stored().root).ok()?) {
            // Only a page is kept as one; a text or a picture is shown from where it is.
            let low = path.to_lowercase();
            let page = low.ends_with(".html") || low.ends_with(".htm");
            return page.then(|| keep_picture(v, &s.open_at.join(rel))).flatten().or(Some(path.to_string()));
        }
        return Some(real.to_string_lossy().to_string());
    }
    if view::is_web(path) || !p.is_file() || !(p.starts_with("/tmp") || p.starts_with(std::env::temp_dir())) { return Some(path.to_string()); }
    // A Briefsafe's file (its folder may be under /tmp) is shown where it is, never copied into a list.
    if wb_core::beneath::split(p).is_some() || wb_core::roots::briefsafe_root_of(&v.d, p).is_some() { return Some(path.to_string()); }
    let low = path.to_lowercase();
    if low.ends_with(".html") || low.ends_with(".htm") { return Some(keep_picture(v, p).unwrap_or_else(|| path.to_string())); }
    let name = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|t| t.as_nanos()).unwrap_or(0);
    let copy = v.hist.dir.join(format!("{name}-{}", p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()));
    // Written as the other copies are (the list's folder may be a Briefsafe's): never through a link.
    let kept = std::fs::read(p).ok().is_some_and(|b| wb_core::paths::create_dir_all(&v.hist.dir).is_ok() && wb_core::paths::write_atomic(&copy, b).is_ok());
    Some(if kept { copy.to_string_lossy().to_string() } else { path.to_string() })
}

/// A page not given to a tool of the host (read, a picture of the view): a Briefsafe's page, a file of a Briefsafe's folder
/// (a pinned view may show one), a recovery key page. The file is the one the address names, %-escapes decoded.
fn protected(v: &V) -> bool {
    let url = v.hist.current().map(|c| c.0.clone()).unwrap_or_default();
    let file = view::local_path(&url);
    v.of_briefsafe || wb_core::beneath::split(&file).is_some() || wb_core::roots::briefsafe_root_of(&v.d, &file).is_some()
        || wb_core::vault::is_recovery_page(&file.to_string_lossy())
}

/// Marks the view as showing a protected page, for `whaybench-view shot`.
fn mark_protected(v: &V) {
    let mark = view::protected_mark(&v.d, &v.name);
    if protected(v) { if !mark.exists() { let _ = std::fs::write(&mark, ""); } } else { let _ = std::fs::remove_file(&mark); }
}

fn display(v: &V) {
    mark_protected(v);
    // The pages drawn here paint their own background, or leave it to a see-through panel.
    v.web.set_background_color(&gtk::gdk::RGBA::TRANSPARENT);
    match v.hist.current() {
        // Checked again when shown: a file of the Briefsafe may have become a link to a host file since.
        Some((path, _)) if !wb_core::vault::is_recovery_page(path) && !v.own.contains(path) && briefsafe_followed(v).is_some_and(|s| !in_briefsafe(&s, path)) => {
            v.web.load_html(&format!("<!doctype html><meta charset='utf-8'><style>{}</style>", page_style(&v.d)), None);
            v.place.set_text("");
        }
        Some((path, title)) => {
            match text_page(&v.d, path) {
                Some(page) => v.web.load_html(&page, Some(&file_uri(&Path::new(path).parent().map(|p| format!("{}/", p.display())).unwrap_or_default()))),
                None => {
                    // A file shown as it is (HTML, PDF) has WebKit's white under it, as in a browser: its text may count on it.
                    v.web.set_background_color(&gtk::gdk::RGBA::WHITE);
                    let at = v.page.filter(|_| path.to_lowercase().ends_with(".pdf")).map(|n| format!("#page={n}")).unwrap_or_default();
                    v.web.load_uri(&format!("{}{at}", file_uri(path)));
                }
            }
            v.place.set_text(&format!("{title} · {}/{}", v.hist.pos + 1, v.hist.items.len()));
        }
        None => {
            let id = v.followed.as_deref().map_or_else(|| short(None), |s| wb_core::agents::session_label(&v.d.root, s));
            let t = wb_core::i18n::f("session-no-view", &[("id", id)]);
            v.web.load_html(&format!("<!doctype html><meta charset='utf-8'><style>{}</style>", page_style(&v.d)), None);
            v.place.set_text(&t);
        }
    }
    v.back.set_sensitive(v.hist.pos > 0 && !v.hist.items.is_empty());
    v.forward.set_sensitive(v.hist.pos + 1 < v.hist.items.len());
    v.drop_it.set_sensitive(!v.hist.items.is_empty() && !matches!(v.link, Link::Target(..)));
}

fn retitle(v: &V) {
    let name = view::panel_title(&v.name);
    let (tie, what) = match &v.link {
        Link::Follow => (match &v.followed {
            Some(s) => format!("{} · {}", wb_core::i18n::t("linked-to-session-tab"), wb_core::agents::session_label(&v.d.root, s)),
            None => wb_core::i18n::t("linked-to-session-tab").to_string(),
        }, String::new()),
        Link::Session(s) => { let n = wb_core::agents::session_label(&v.d.root, &sessions::current_id(&v.d, s)); (n.clone(), n) }
        Link::Target(_, t) => { let n: String = t.chars().take(20).collect(); (wb_core::i18n::f("pinned-view-2", &[("n", (n).to_string())]), n) }
    };
    v.tie.set_label(&wb_core::i18n::f("link", &[("tie", (tie).to_string())]));
    v.win.set_title(Some(&if what.is_empty() { name } else { format!("{name} · {what}") }));
}

/// New pictures and requests for the session on screen. True: something came in.
fn incoming(v: &mut V) -> bool {
    if matches!(v.link, Link::Target(..)) { return false; }
    let Some(session) = v.followed.clone() else { return false };
    let mut came = false;
    let path = own_picture(&v.d, &session);
    if let Some(when) = modified(&path) {
        let key = path.to_string_lossy().to_string();
        if v.seen.get(&key) != Some(&when) {
            v.seen.insert(key, when);
            write_taken(v);
            if let Some(copy) = keep_picture(v, &path) {
                v.hist.push(&copy, wb_core::i18n::t("picture"));
                came = true;
            }
        }
    }
    for r in view::take_requests(&v.d, &view::for_session(&session)) {
        if r["do"] == "terminal" { viewer(v, &r); continue; }
        if let Some(p) = r.get("path").and_then(Value::as_str) {
            let Some(kept) = lasting(v, p, false) else { continue };
            v.hist.push(&kept, &title_for(p));
            v.page = page_of(&r);
            came = true;
        }
    }
    came
}

/// A Briefsafe session's file that a terminal shows (a log, an archive): the terminal is opened here, the program in it
/// runs where the Briefsafe's programs run and see the file.
fn viewer(v: &V, request: &Value) {
    let Some(s) = briefsafe_followed(v) else { return };
    let Some(argv) = viewer_argv(&s, wb_core::container::opened_isolated(&s), request) else { return };
    if let Err(e) = view::terminal(&v.d, &argv) { record::warn("view", "terminal not opened", &e.to_string(), &[("briefsafe", s.id.clone())]); }
}

fn viewer_argv(s: &wb_core::roots::Stub, isolated: bool, request: &Value) -> Option<Vec<String>> {
    let argv: Vec<String> = request["argv"].as_array()?.iter().filter_map(|a| a.as_str().map(String::from)).collect();
    if argv.is_empty() { return None; }
    Some(if isolated { std::iter::once("podman".to_string()).chain(wb_core::container::view_args(s, &argv)).collect() } else { argv })
}

/// Another session, or another link: its own history, and what it made while another was on screen comes in now.
fn switch(v: &mut V) {
    v.followed = session_now(v);
    if let Link::Target(p, t) = &v.link {
        // A pinned page follows no session (a pinned file of a Briefsafe is protected by its path).
        v.of_briefsafe = false;
        v.hist = History::only(p, t);
        display(v);
        return;
    }
    // The conversation may have moved to this number since it was last on screen: what it showed comes with it.
    if let Some(now) = v.followed.clone() {
        for old in sessions::moved_from(&v.d, &now) { view::session_moved(&v.d, &old, &now); }
    }
    v.hist = History::load(view::history_dir(&v.d, &v.name, v.followed.as_deref()));
    // A Briefsafe's list is its agents' to write: only what it may show is kept.
    if let Some(s) = briefsafe_followed(v) { let own = v.own.clone(); v.hist.items.retain(|(p, _)| own.contains(p) || in_briefsafe(&s, p)); v.hist.pos = v.hist.items.len().saturating_sub(1); }
    v.of_briefsafe = v.followed.is_some() && briefsafe_followed(v).is_some();
    v.seen = read_taken(v);
    incoming(v);
    display(v);
}

fn bind(s: &Shared, link: Link) {
    let mut v = s.borrow_mut();
    // The kind of link only: a page's path and title (a Briefsafe's) stay out of the log.
    let kind = match &link { Link::Follow => "follow".to_string(), Link::Session(s) => format!("session {s}"), Link::Target(..) => "page".to_string() };
    record::decide("view", "link changed", "the person chose it in the menu", &[("view", v.name.clone()), ("link", kind)]);
    view::set_view(&v.d, &v.name.clone(), &link);
    v.link = link;
    switch(&mut v);
    retitle(&v);
    drop(v);
    // The session chosen: its picture and requests watched now, what it has shown so far taken.
    tick(s);
}

fn link_menu(s: &Shared) {
    let v = s.borrow();
    let menu = gio::Menu::new();
    let group = gio::SimpleActionGroup::new();
    let n = Rc::new(std::cell::Cell::new(0));
    let add = |m: &gio::Menu, label: &str, link: Link| {
        let name = format!("a{}", n.get());
        n.set(n.get() + 1);
        let act = gio::SimpleAction::new(&name, None);
        let s2 = s.clone();
        act.connect_activate(move |_, _| { let l = link.clone(); let s3 = s2.clone(); glib::idle_add_local_once(move || bind(&s3, l)); });
        group.add_action(&act);
        m.append(Some(label), Some(&format!("v.{name}")));
    };
    add(&menu, &wb_core::i18n::f("linked-to-session-tab-2", &[("a1", (if v.link == Link::Follow { "✓ " } else { "" }).to_string())]), Link::Follow);
    let here = if v.link == Link::Follow { sessions::target(&v.d) } else { v.followed.clone() };
    if let Some(h) = &here { add(&menu, &wb_core::i18n::f("current-session", &[("a1", (session_label(&v.d, h, 24)).to_string())]), Link::Session(h.clone())); }
    let others = gio::Menu::new();
    let text = |i: &Value, k: &str| i.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    for info in sessions::all(&v.d) {
        let id = text(&info, "id");
        if !text(&info, "movedTo").is_empty() || text(&info, "firstPrompt").is_empty() || Some(&id) == here.as_ref() { continue; }
        add(&others, &session_label(&v.d, &id, 30), Link::Session(id));
    }
    menu.append_submenu(Some(wb_core::i18n::t("other-session")), &others);
    // A Briefsafe's page is not pinned: a pin is kept on the host and outlives the Briefsafe's log out.
    if let Some((p, t)) = v.hist.current().filter(|_| !v.of_briefsafe && !protected(&v)) {
        add(&menu, &wb_core::i18n::f("pinned-view-3", &[("a1", (t.chars().take(24).collect::<String>()).to_string())]), Link::Target(p.clone(), t.clone()));
    }
    let pop = gtk::PopoverMenu::from_model_full(&menu, gtk::PopoverMenuFlags::NESTED);
    pop.set_parent(&v.tie);
    pop.insert_action_group("v", Some(&group));
    pop.set_has_arrow(false);
    pop.connect_closed(|p| { let p = p.clone(); glib::idle_add_local_once(move || p.unparent()); });
    pop.popup();
}

/// `whaybench-view read`: the page's own text, without going through a screen picture.
/// The reply where reply_file says, never through a link: the file is made new, old ones are cleared.
fn write_reply(d: &Data, name: &str, out: &Value) {
    let Some(path) = view::reply_file(d, name) else { record::warn("view", "read reply refused", "not a plain file name", &[("reply", name.chars().take(80).collect())]); return };
    let dir = view::reply_dir(d);
    let _ = std::fs::create_dir_all(&dir);
    // Replies nobody took (an agent's sandbox cannot remove them) go after a minute.
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a.as_secs() > 60) { let _ = std::fs::remove_file(e.path()); }
    }
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let made = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).and_then(|mut f| f.write_all(out.to_string().as_bytes()));
    if made.is_ok() { let _ = std::fs::rename(&tmp, &path); }
}

fn answer_read(v: &V, all: bool, reply: String) {
    let script = READ_SCRIPT.replace("ALL", if all { "true" } else { "false" });
    let url = v.hist.current().map(|c| c.0.clone()).unwrap_or_default();
    let link = view::link_note(&v.d, &v.link, v.followed.as_deref());
    let d = v.d.clone();
    // Asked from the host: a Briefsafe's page is not read out to it (spec 3.22: Briefsafe -> host is blocked).
    if protected(v) {
        write_reply(&d, &reply, &json!({"url": "", "title": "", "selected": [], "text": [wb_core::i18n::t("briefsafe-view-not-read")], "link": link}));
        return;
    }
    // The engine's PDF viewer keeps its text to itself, so a PDF is read from the file.
    if !view::is_web(&url) && url.to_lowercase().ends_with(".pdf") {
        let text = std::process::Command::new("pdftotext").args(["-layout", &url, "-"]).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let out = json!({"url": url, "title": title_for(&url), "selected": [], "text": lines, "link": link});
        write_reply(&d, &reply, &out);
        return;
    }
    v.web.evaluate_javascript(&script, None, None, None::<&gio::Cancellable>, move |result| {
        let mut out = match result {
            Ok(value) => serde_json::from_str::<Value>(&value.to_str()).unwrap_or_else(|_| json!({"error": wb_core::i18n::t("could-not-read-the-page-text")})),
            Err(e) => json!({"error": e.to_string()}),
        };
        out["url"] = json!(url);
        out["link"] = json!(link);
        write_reply(&d, &reply, &out);
    });
}

fn page_of(r: &Value) -> Option<u32> { r.get("page").and_then(Value::as_u64).map(|n| n as u32) }

fn tick(s: &Shared) {
    // Own requests first: they do not depend on the link.
    let (d, name) = { let v = s.borrow(); (v.d.clone(), v.name.clone()) };
    let mut front = false;
    for r in view::take_requests(&d, &view::for_view(&name)) {
        match r.get("do").and_then(Value::as_str) {
            Some("show") => {
                let Some(p) = r.get("path").and_then(Value::as_str) else { continue };
                let mut v = s.borrow_mut();
                if matches!(v.link, Link::Target(..)) {
                    let link = Link::Target(p.to_string(), title_for(p));
                    view::set_view(&d, &name, &link);
                    v.link = link;
                    v.hist = History::only(p, &title_for(p));
                    retitle(&v);
                } else {
                    let Some(kept) = lasting(&v, p, true) else { continue };
                    // The host's own choice: shown whatever the view follows (host -> Briefsafe is allowed).
                    v.own.insert(kept.clone());
                    v.hist.push(&kept, &title_for(p));
                }
                v.page = page_of(&r);
                display(&v);
                v.page = None;
                front = true;
            }
            Some("read") => {
                let reply = r.get("reply").and_then(Value::as_str).unwrap_or("").to_string();
                if !reply.is_empty() { answer_read(&s.borrow(), r.get("all").and_then(Value::as_bool).unwrap_or(false), reply); }
            }
            Some("close") => { let win = s.borrow().win.clone(); win.close(); return; }
            _ => {}
        }
    }
    let mut v = s.borrow_mut();
    // Pages this panel draws itself follow the theme; pages from elsewhere have their own colours.
    let style = page_style(&d);
    if v.style != style {
        let first = v.style.is_empty();
        v.style = style;
        let own = v.hist.current().is_none_or(|(p, _)| text_page(&d, p).is_some());
        if !first && own { display(&v); }
    }
    let now = session_now(&v);
    let briefsafe_of = |s: Option<&str>| s.is_some_and(|s| wb_core::roots::Roots::new(d.clone()).briefsafe_of(s).is_some());
    // A page in a Briefsafe's open place, the Briefsafe closed since (its file differences, a page held on its own).
    // And a file of a Briefsafe's folder whose Briefsafe is closed now.
    let closed = |p: &str| { let f = view::local_path(p); wb_core::beneath::split(&f).is_some_and(|(r, _)| std::fs::symlink_metadata(&r).is_err())
        || wb_core::roots::briefsafe_root_of(&d, &f).is_some_and(|st| !st.open()) };
    if v.hist.items.iter().any(|(p, _)| closed(p)) || matches!(&v.link, Link::Target(p, _) if closed(p)) {
        if matches!(v.link, Link::Target(..)) { v.link = Link::Follow; view::set_view(&d, &name, &v.link); }
        // The followed session's own list again (what of it is gone falls out), not an empty one with no folder.
        switch(&mut v);
        v.hist.items.retain(|(p, _)| !closed(p));
        v.hist.pos = v.hist.items.len().saturating_sub(1);
        display(&v);
        retitle(&v);
    }
    // The followed session's Briefsafe closed, or opened again under the same session: its own list, in its own root
    // (what it shows never goes into the host's).
    if v.of_briefsafe != briefsafe_of(v.followed.as_deref()) {
        // Closed: nothing of it stays on screen (spec 3.22).
        switch(&mut v);
        v.of_briefsafe = briefsafe_of(v.followed.as_deref());
        retitle(&v);
    }
    if !matches!(v.link, Link::Target(..)) && now != v.followed {
        record::detail("view", "session changed", &[("view", name.clone()), ("session", short(now.as_deref()))]);
        switch(&mut v);
        v.of_briefsafe = briefsafe_of(v.followed.as_deref());
        // The link line names the session followed now.
        retitle(&v);
    } else if incoming(&mut v) {
        display(&v);
        v.page = None;
        front = true;
    }
    if front { status::front_app(&d, &view::app_of(&name)); }
    // Another theme, session, session root or set of open Briefsafes: the watches follow them.
    let followed = v.followed.clone();
    let key = watch_key(&d, followed.as_deref());
    let anew = v.watched.as_ref() != Some(&key);
    if anew { v.watched = Some(key); }
    drop(v);
    if anew { watch_view(s); watch_session(s, followed.as_deref()); }
}

/// What the view's watches depend on: the theme in force, the followed session and the root it is in, the open roots.
fn watch_key(d: &Data, followed: Option<&str>) -> String {
    let root = followed.map(|id| wb_core::roots::for_session(d, id).root);
    let roots: Vec<_> = wb_core::roots::all_of(d).into_iter().map(|r| r.root).collect();
    format!("{} {followed:?} {root:?} {roots:?}", wb_core::theme::load_active(d).name)
}

/// The page held with the middle (wheel) button and dragged moves under the pointer, as a hand moves paper: WebKit on
/// Linux has no such grab. Across and down are each taken by the nearest box under the pointer that scrolls that way
/// (a code block that scrolls only across leaves a drag down to the page), inside a frame of the same page too (the
/// PDF viewer is one), else the page; the boxes found at the press move until the release. The press is taken at once
/// (WebKit's own click would take it first and end the drag), so a middle click in the view is the grab only.
fn grab_with_middle(web: &webkit6::WebView) {
    const MOVE: &str = "(function(x,y,dx,dy,first){var g=window.__wbGrab;\
        if(first||!g){var doc=document,win=window,e=null;\
        for(var i=0;i<8;i++){e=doc.elementFromPoint(x,y);if(!e||e.tagName!=='IFRAME')break;\
        try{var d=e.contentDocument;if(!d)break;var r=e.getBoundingClientRect();x-=r.left;y-=r.top;doc=d;win=e.contentWindow;}catch(_){break;}}\
        var can=function(el,down){var s=win.getComputedStyle(el),o=down?s.overflowY:s.overflowX;\
        return /(auto|scroll|overlay)/.test(o)&&(down?el.scrollHeight>el.clientHeight:el.scrollWidth>el.clientWidth);};\
        var find=function(down){for(var el=e;el&&el!==doc.documentElement;el=el.parentElement){if(can(el,down))return el;}return doc.scrollingElement||doc.documentElement;};\
        g=window.__wbGrab={across:find(false),down:find(true)};}\
        if(dx)g.across.scrollBy(dx,0);if(dy)g.down.scrollBy(0,dy);})";
    let drag = gtk::GestureDrag::new();
    drag.set_button(gtk::gdk::BUTTON_MIDDLE);
    drag.set_propagation_phase(gtk::PropagationPhase::Capture);
    // Where it was held, how far the last move had gone, and whether the boxes to move are found yet.
    let at = Rc::new(std::cell::Cell::new((0.0, 0.0, 0.0, 0.0, false)));
    let a = at.clone();
    drag.connect_drag_begin(move |g, x, y| { g.set_state(gtk::EventSequenceState::Claimed); a.set((x, y, 0.0, 0.0, false)); });
    let w = web.clone();
    drag.connect_drag_update(move |_, dx, dy| {
        let (x, y, lx, ly, found) = at.get();
        at.set((x, y, dx, dy, true));
        let z = w.zoom_level().max(0.1);
        let script = format!("{MOVE}({},{},{},{},{})", x / z, y / z, -(dx - lx) / z, -(dy - ly) / z, !found);
        w.evaluate_javascript(&script, None, None, None::<&gio::Cancellable>, |_| {});
    });
    web.add_controller(drag);
}

pub fn build(win: &gtk::ApplicationWindow, d: Data, name: String) {
    // A mark left by a view that ended: what it showed is not on screen now.
    let _ = std::fs::remove_file(view::protected_mark(&d, &name));
    let store = view::webkit_store(&d);
    let session = webkit6::NetworkSession::new(Some(&store.join("data").to_string_lossy()), Some(&store.join("cache").to_string_lossy()));
    // Sign-ins stay over restarts: without a file the cookies live only as long as the panel.
    if let Some(cookies) = session.cookie_manager() {
        cookies.set_persistent_storage(&store.join("cookies.sqlite").to_string_lossy(), webkit6::CookiePersistentStorage::Sqlite);
    }
    let web = webkit6::WebView::builder().network_session(&session).build();
    crate::common::set_up_web(&web, &d);
    web.set_vexpand(true);
    web.set_hexpand(true);
    grab_with_middle(&web);
    if let Some(settings) = webkit6::prelude::WebViewExt::settings(&web) { settings.set_allow_file_access_from_file_urls(false); settings.set_allow_universal_access_from_file_urls(false); settings.set_default_charset("utf-8"); }
    // A link that wants a new window stays in this view.
    web.connect_create(|w, action| {
        let action = action.clone();
        if let Some(uri) = action.request().and_then(|r| r.uri()) { w.set_background_color(&gtk::gdk::RGBA::WHITE); w.load_uri(&uri); }
        None
    });


    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    bar.set_margin_start(4); bar.set_margin_end(4); bar.set_margin_top(2); bar.set_margin_bottom(2);
    let tie = gtk::Button::new();
    tie.add_css_class("flat");
    let place = gtk::Label::new(None);
    place.set_hexpand(true);
    place.set_xalign(1.0);
    place.set_ellipsize(gtk::pango::EllipsizeMode::Start);
    place.add_css_class("small");
    let (back, forward, drop_it) = (gtk::Button::with_label("◀"), gtk::Button::with_label("▶"), gtk::Button::with_label("✕"));
    drop_it.set_tooltip_text(Some(wb_core::i18n::t("remove-from-history-the-file-stays")));
    bar.append(&tie); bar.append(&place); bar.append(&back); bar.append(&forward); bar.append(&drop_it);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.append(&bar);
    body.append(&web);
    win.set_child(Some(&body));

    let link = view::views(&d).into_iter().find(|(n, _)| *n == name).map(|(_, l)| l).unwrap_or_default();
    let s: Shared = Rc::new(RefCell::new(V { d: d.clone(), name: name.clone(), link, followed: None, of_briefsafe: false, own: Default::default(), hist: History::default(), page: None, style: String::new(), seen: HashMap::new(), watched: None, web, place, tie: tie.clone(), back: back.clone(), forward: forward.clone(), drop_it: drop_it.clone(), win: win.clone() }));
    {
        // A Briefsafe's page goes to no file outside the Briefsafe: a link, a refresh, a frame (spec 3.22). The panel's
        // own loads are checked before they are made (it holds its state then).
        let weak = Rc::downgrade(&s);
        let web = s.borrow().web.clone();
        web.connect_decide_policy(move |_, decision, kind| {
            if !matches!(kind, webkit6::PolicyDecisionType::NavigationAction | webkit6::PolicyDecisionType::NewWindowAction) { return false; }
            let Some(nav) = decision.downcast_ref::<webkit6::NavigationPolicyDecision>() else { return false };
            let Some(uri) = nav.navigation_action().and_then(|a| a.request()).and_then(|r| r.uri()) else { return false };
            if !uri.starts_with("file:") { return false; }
            let Some(s) = weak.upgrade() else { return false };
            let Ok(v) = s.try_borrow() else { return false };
            let path = gio::File::for_uri(&uri).path().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
            // The host's own file (and its folder, the base of a text page drawn from it) is let through as well.
            let own = v.own.iter().any(|o| { let o = view::local_path(o); o == Path::new(&path) || o.parent() == Some(Path::new(&path)) });
            if !wb_core::vault::is_recovery_page(&path) && !own && briefsafe_followed(&v).is_some_and(|p| !in_briefsafe(&p, &path)) {
                record::warn("view", "page refused", "a Briefsafe's page went to a file outside the Briefsafe", &[]);
                decision.ignore();
                return true;
            }
            false
        });
    }
    { let mut v = s.borrow_mut(); switch(&mut v); retitle(&v); }

    { let s = s.clone(); tie.connect_clicked(move |_| link_menu(&s)); }
    for (button, step) in [(&back, -1), (&forward, 1)] {
        let s = s.clone();
        button.connect_clicked(move |_| { let mut v = s.borrow_mut(); if v.hist.go(step) { display(&v); } });
    }
    { let s = s.clone(); drop_it.connect_clicked(move |_| { let mut v = s.borrow_mut(); v.hist.remove_current(); display(&v); }); }
    // The first view cannot be closed; another, once closed, does not come back at the next start.
    {
        let (d, name) = (d.clone(), name.clone());
        win.connect_close_request(move |_| {
            if name == view::FIRST_VIEW { return glib::Propagation::Stop; }
            // What it showed is gone from the screen.
            let _ = std::fs::remove_file(view::protected_mark(&d, &name));
            view::drop_view(&d, &name);
            glib::Propagation::Proceed
        });
    }
    // Looked at when something it shows or follows changes, as the system tells, not on a clock.
    watch_view(&s);
    tick(&s);
}

/// The files the view follows: its own requests, the conversation in front and the latest one, the session records
/// (a move), Briefsafes opening and closing, the theme its own pages are drawn in; and the followed session's picture
/// and requests (watched anew when it follows another, `watch_session`).
fn watch_view(s: &Shared) {
    let (d, name) = { let v = s.borrow(); (v.d.clone(), v.name.clone()) };
    let theme = wb_core::theme::load_active(&d).name;
    let mut folders = vec![(d.root.join("view/requests").join(view::for_view(&name)), &[][..]),
        (d.root.clone(), &["focus.json", "latest.json", "theme.json", "panel-zoom.json"][..]),
        (wb_core::sessions::sessions_dir(&d), &[][..]), (d.cache().join("open"), &[][..])];
    folders.extend(crate::common::theme_files(&d, &theme).into_iter().skip(1));
    // Each open Briefsafe's own latest conversation and session records (a move to another id).
    for r in wb_core::roots::all_of(&d).into_iter().filter(|r| r.root != d.root) {
        folders.push((r.root.clone(), &["latest.json"][..]));
        folders.push((wb_core::sessions::sessions_dir(&r), &[][..]));
    }
    let s2 = s.clone();
    crate::common::on_change(&format!("view {name}"), &folders, Rc::new(move || tick(&s2)));
}

fn watch_session(s: &Shared, session: Option<&str>) {
    let (d, name) = { let v = s.borrow(); (v.d.clone(), v.name.clone()) };
    let folders: Vec<(std::path::PathBuf, &[&str])> = session.map(|id| {
        let root = wb_core::roots::for_session(&d, id).root;
        vec![(root.join("show").join(id), &[][..]), (root.join("view/requests").join(view::for_session(id)), &[][..])]
    }).unwrap_or_default();
    let s2 = s.clone();
    crate::common::on_change(&format!("view session {name}"), &folders, Rc::new(move || tick(&s2)));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_briefsafes_viewer_runs_in_its_container_where_it_has_one() {
        let s = wb_core::roots::Stub::new(&Data::new("/d".into()), "up", "Up", Path::new("/w/up"));
        let r = json!({"do": "terminal", "argv": ["less", "+G", "/tmp/a b.log"]});
        assert_eq!(viewer_argv(&s, false, &r).unwrap(), ["less", "+G", "/tmp/a b.log"]);
        assert_eq!(viewer_argv(&s, true, &r).unwrap(), ["podman", "exec", "-it", "--detach-keys=", "-e", "TERM", &wb_core::container::name(&s), "less", "+G", "/tmp/a b.log"]);
        assert!(viewer_argv(&s, true, &json!({"argv": []})).is_none() && viewer_argv(&s, true, &json!({})).is_none());
    }
}
