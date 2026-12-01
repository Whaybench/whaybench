//! Data roots (spec 3.22). The host's data folder, and one more per Briefsafe, laid out like a data folder.
//! A Briefsafe's data rests in `<Briefsafe folder>/.whaybench` (later sealed in a vault there). Open, it is seen at one
//! place, `<host data>/cache/open/<id>`: the same path for the host's programs and inside the Briefsafe's container, so
//! paths in requests mean the same on both sides. Closed, that place is gone and nothing of the Briefsafe is seen.
//! The host's folder keeps only a stub per Briefsafe, `briefsafes/<id>.json`. Host programs (compositor, panels,
//! terminal) look in the host root and in every open Briefsafe's.
use std::{fs, path::{Path, PathBuf}};

use serde_json::{Value, json};

use crate::paths::{Data, write_atomic};

/// The folder in a Briefsafe folder that holds the Briefsafe's data.
pub const BRIEFSAFE_DATA: &str = ".whaybench";

/// Claude Code's folder of a Briefsafe's agents, in its data root: their settings and transcripts.
pub const CLAUDE_DIR: &str = "claude";

/// The file that names, where a Briefsafe's data rests, the Briefsafe it belongs to. Checked before opening, so a moved
/// or replaced folder is not opened as the Briefsafe. Whether a data folder is a Briefsafe's is told by its path.
pub const MARKER: &str = "briefsafe.json";

/// A host stub: what the host knows of a Briefsafe, open or not.
#[derive(Clone, Debug, PartialEq)]
pub struct Stub { pub id: String, pub name: String, pub folder: PathBuf, pub open_at: PathBuf,
    /// Its data is encrypted (a gocryptfs vault in `<folder>/.whaybench`), open only while the Briefsafe is.
    pub vault: bool,
    /// When this Briefsafe was made (its marker's `made`): told apart from another made with the same id at the same
    /// place, and its vault's key and run folder named by it. Empty for a stub from before it was kept.
    pub made: String }

impl Stub {
    pub fn new(host: &Data, id: &str, name: &str, folder: &Path) -> Self {
        Stub { id: id.into(), name: name.into(), folder: folder.to_path_buf(), open_at: open_dir(host, id), vault: false, made: String::new() }
    }
    /// Where the Briefsafe's data rests.
    /// Where the Briefsafe's data is as files: in its folder, or for a vault where the vault opens.
    pub fn stored(&self) -> Data { if self.vault { Data::new(crate::vault::mountpoint(self)) } else { Data::new(self.folder.join(BRIEFSAFE_DATA)) } }
    /// The Briefsafe's data root as programs see it while it is open.
    pub fn root(&self) -> Data { Data::new(self.open_at.clone()) }
    /// Open: the host's own link at its open place points to where its data rests. Nothing the Briefsafe's agents can
    /// write decides it.
    pub fn open(&self) -> bool {
        fs::symlink_metadata(&self.open_at).is_ok_and(|m| m.file_type().is_symlink())
            && fs::read_link(&self.open_at).is_ok_and(|t| t == self.stored().root)
            // A vault's link alone is not enough: where it points is an empty folder unless the vault is there.
            && (!self.vault || crate::vault::ready(self))
    }
    /// The open vault's own marker (inside the encrypted data) names this Briefsafe: it opened with the right key.
    pub fn intact_open(&self) -> bool {
        crate::beneath::read(&self.stored().root, Path::new(MARKER), 4096).ok().and_then(|t| serde_json::from_slice::<Value>(&t).ok())
            .is_some_and(|v| v["id"] == self.id.as_str())
    }
    /// Where its data rests is this Briefsafe's (its marker names it).
    pub fn intact(&self) -> bool {
        // Beneath where the data rests, as any file its agents can change: no link, no pipe, a few bytes.
        // A vault's is beside its encrypted data (readable closed, and out of its agents' reach).
        let at = if self.vault { crate::vault::cipher_dir(self) } else { self.stored().root };
        crate::beneath::read(&at, Path::new(MARKER), 4096).ok().and_then(|t| serde_json::from_slice::<Value>(&t).ok())
            .is_some_and(|v| v["id"] == self.id.as_str() && (self.made.is_empty() || v["made"] == self.made.as_str()))
    }
}

/// Where an open Briefsafe's data is seen: the same path on the host and in its container.
/// Where a new Briefsafe's folder goes when none is named: `~/work/<id>` (the work disk on Windows), else the home
/// folder's `<id>`; a name in use gets a number.
pub fn default_folder(id: &str) -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    // Windows with its work disk not attached: `~/work` is then a folder that is moved aside when it is back.
    let work = home.join("work").is_dir() && std::env::var("WHAYBENCH_WORK_DISK").as_deref() != Ok("missing");
    let base = if work { home.join("work") } else { home };
    std::iter::once(base.join(id)).chain((2..).map(|n| base.join(format!("{id}-{n}")))).find(|p| std::fs::symlink_metadata(p).is_err())
}

pub fn open_dir(host: &Data, id: &str) -> PathBuf { host.cache().join("open").join(id) }

/// Opens a Briefsafe whose data is not sealed: its data is seen at its open place (a link to where it rests).
pub fn open_plain(s: &Stub) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    if s.open() { return Ok(()); }
    if !s.intact() { return Err(Error::new(ErrorKind::NotFound, format!("{} does not hold Briefsafe {}'s data (moved or deleted?)", s.stored().root.display(), s.id))); }
    if let Some(parent) = s.open_at.parent() { fs::create_dir_all(parent)?; }
    match fs::symlink_metadata(&s.open_at) {
        Ok(m) if m.file_type().is_symlink() => fs::remove_file(&s.open_at)?,
        // A folder left at the open place (written to after a close) goes only if empty; anything in it is shown.
        Ok(m) if m.is_dir() => fs::remove_dir(&s.open_at).map_err(|e| Error::new(e.kind(), format!("{} is in the way: {e}", s.open_at.display())))?,
        Ok(_) => return Err(Error::new(ErrorKind::AlreadyExists, format!("{} is in the way", s.open_at.display()))),
        Err(_) => {}
    }
    std::os::unix::fs::symlink(&s.stored().root, &s.open_at)
}

/// Closes a Briefsafe opened by `open_plain`: its open place goes; where the data rests is untouched.
pub fn close_plain(s: &Stub) -> std::io::Result<()> {
    if fs::symlink_metadata(&s.open_at).is_ok_and(|m| m.file_type().is_symlink()) { fs::remove_file(&s.open_at)?; }
    Ok(())
}

/// Data from before the name Briefsafe (0.10.4 and earlier), moved once to its names now: `projects/` (the host's
/// stubs, or a Briefsafe's own store with a `project.json` each) and the document templates' `addons/project-docs/`.
pub fn rename_old(d: &Data) {
    use crate::paths::{exists, list_dir, read_text, rename};
    let (old, new) = (d.root.join("projects"), d.root.join("briefsafes"));
    if exists(&old) && !exists(&new) && rename(&old, &new).is_ok() {
        for dir in list_dir(&new) {
            let (from, to) = (dir.join("project.json"), dir.join("briefsafe.json"));
            // Its documents' template originals were in the old add-on folder.
            if let Ok(t) = read_text(&from) && write_atomic(&to, t.replace("/addons/project-docs/", "/addons/briefsafe-docs/")).is_ok() { let _ = crate::paths::remove_file(&from); }
        }
    }
    let (old, new) = (d.root.join("addons/project-docs"), d.root.join("addons/briefsafe-docs"));
    if exists(&old) && !exists(&new) && rename(&old, &new).is_ok() {
        let marker = d.root.join("addons/installed.json");
        if let Ok(t) = read_text(&marker) { let _ = write_atomic(&marker, t.replace("\"project-docs/", "\"briefsafe-docs/")); }
    }
}

fn stub_path(host: &Data, id: &str) -> PathBuf { host.root.join("briefsafes").join(format!("{id}.json")) }

pub fn write_stub(host: &Data, s: &Stub) -> std::io::Result<()> {
    write_atomic(&stub_path(host, &s.id), serde_json::to_string_pretty(&json!({"id": s.id, "name": s.name, "kind": "briefsafe", "folder": s.folder, "vault": s.vault, "made": s.made})).unwrap_or_default())
}

/// Marks a data folder as a Briefsafe's own (written where the Briefsafe's data rests).
pub fn write_marker(stored: &Data, id: &str) -> std::io::Result<()> { write_marker_as(stored, id, &new_made()) }

/// A new `made`: this making of a Briefsafe, told from an earlier one with the same id (its snapshots are not this one's).
pub fn new_made() -> String { format!("{}-{}", crate::clock::now_ms(), std::process::id()) }

pub fn write_marker_as(stored: &Data, id: &str, made: &str) -> std::io::Result<()> {
    write_atomic(&stored.root.join(MARKER), json!({"id": id, "made": made}).to_string())
}

pub fn remove_stub(host: &Data, id: &str) { let _ = fs::remove_file(stub_path(host, id)); }

/// The host's stubs, by id. A folder beside them (a project of a build before 0.10.5) is not one.
pub fn stubs(host: &Data) -> Vec<Stub> {
    // Read many times a second (the window's request loop, the panels): the files are read again only when the
    // folder's names or time changed (a stub is written by rename; two changes can fall in one tick of the clock).
    use std::sync::Mutex;
    type Kept = (PathBuf, std::time::SystemTime, Vec<std::ffi::OsString>, Vec<Stub>);
    static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
    let dir = host.root.join("briefsafes");
    let Ok(changed) = fs::metadata(&dir).and_then(|m| m.modified()) else { return Vec::new() };
    // Each file's name and change time: a stub edited in place counts too.
    let mut names: Vec<std::ffi::OsString> = fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| {
        let mut n = e.file_name();
        if let Ok(t) = e.metadata().and_then(|m| m.modified()) { n.push(format!("@{:?}", t)); }
        n
    }).collect();
    names.sort();
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((.., all)) = kept.iter().find(|(d, t, n, _)| *d == dir && *t == changed && *n == names) { return all.clone(); }
    let all = read_stubs(host);
    kept.retain(|(d, ..)| *d != dir);
    kept.push((dir, changed, names, all.clone()));
    all
}

fn read_stubs(host: &Data) -> Vec<Stub> {
    let mut all: Vec<Stub> = fs::read_dir(host.root.join("briefsafes")).into_iter().flatten().flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json") && e.path().is_file())
        .filter_map(|e| serde_json::from_str::<Value>(&fs::read_to_string(e.path()).ok()?).ok())
        .filter(|v| v["kind"] == "briefsafe")
        .filter_map(|v| Some(Stub { vault: v["vault"] == true, made: v["made"].as_str().unwrap_or_default().to_string(), ..Stub::new(host, v["id"].as_str()?, v["name"].as_str().unwrap_or_default(), Path::new(v["folder"].as_str()?)) }))
        .collect();
    all.sort_by(|a, b| a.id.cmp(&b.id));
    all
}

/// The roots host programs look in.
#[derive(Clone, Debug)]
pub struct Roots { pub host: Data }

impl Roots {
    pub fn new(host: Data) -> Self { Roots { host } }

    /// The open Briefsafes' roots, with their ids.
    pub fn briefsafes(&self) -> Vec<(String, Data)> {
        stubs(&self.host).into_iter().filter(Stub::open).map(|s| { let r = s.root(); (s.id, r) }).collect()
    }

    /// The host root first, then each open Briefsafe's.
    pub fn all(&self) -> Vec<Data> { std::iter::once(self.host.clone()).chain(self.briefsafes().into_iter().map(|p| p.1)).collect() }

    /// The Briefsafe a session belongs to; none: a host session.
    pub fn briefsafe_of(&self, session: &str) -> Option<String> {
        // A host conversation stays the host's, whatever a Briefsafe writes under its number.
        if has_session(&self.host, session) { return None; }
        self.briefsafes().into_iter().find(|(_, d)| has_session(d, session)).map(|p| p.0)
    }

    /// The root of a session: the Briefsafe's that has its record, else the host's (a session not written yet is
    /// the host's until its record appears).
    pub fn of_session(&self, session: &str) -> Data { self.known(session).unwrap_or_else(|| self.host.clone()) }

    /// The root that holds a session's record, if any does. Writers go by this: a closed Briefsafe's session is in no
    /// root, and its writes are not sent to the host's.
    pub fn known(&self, session: &str) -> Option<Data> {
        if has_session(&self.host, session) { return Some(self.host.clone()); }
        self.briefsafes().into_iter().find(|(_, d)| has_session(d, session)).map(|p| p.1)
    }
}

/// Whether this data folder is a Briefsafe's own (its agents' and the Briefsafe's, not the host's).
/// Told by its path (`.../cache/open/<id>`), the same on the host and in the container: nothing inside it decides.
pub fn is_briefsafe_root(d: &Data) -> bool {
    d.root.parent().is_some_and(|p| p.file_name().is_some_and(|n| n == "open") && p.parent().is_some_and(|c| c.file_name().is_some_and(|n| n == "cache")))
}

/// The root a session's files are in, for a caller holding `d`: a Briefsafe's programs hold their own root, the
/// host's hold the host's and find a Briefsafe session in its Briefsafe.
pub fn for_session(d: &Data, session: &str) -> Data { if is_briefsafe_root(d) { d.clone() } else { Roots::new(d.clone()).of_session(session) } }

/// The roots to list sessions from, for a caller holding `d`.
pub fn all_of(d: &Data) -> Vec<Data> { if is_briefsafe_root(d) { vec![d.clone()] } else { Roots::new(d.clone()).all() } }

/// The root holding a session's record for a caller holding `d`, if any: for writes about an existing session.
pub fn known_session(d: &Data, session: &str) -> Option<Data> {
    if is_briefsafe_root(d) { has_session(d, session).then(|| d.clone()) } else { Roots::new(d.clone()).known(session) }
}

// In a Briefsafe's root by `beneath`: no link at the record, nor on the way to it (a `sessions` that is a link).
fn has_session(d: &Data, session: &str) -> bool {
    if crate::map::safe_id(session).is_err() { return false; }
    let record = d.root.join("sessions").join(format!("{session}.json"));
    crate::paths::meta(&record).is_ok_and(|m| m.is_file()) && (is_briefsafe_root(d) || fs::symlink_metadata(&record).is_ok_and(|m| m.is_file()))
}

/// The Briefsafe data root a folder is in, if it is inside a Briefsafe folder.
pub fn briefsafe_root_of(host: &Data, dir: &Path) -> Option<Stub> {
    // Compared as real paths, so a folder reached through a link is still found; the deepest Briefsafe wins.
    let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let dir = real(dir);
    stubs(host).into_iter().filter(|s| dir.starts_with(real(&s.folder))).max_by_key(|s| s.folder.components().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wb-roots-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn the_host_opens_an_open_briefsafes_memory_but_not_through_its_links() {
        let dir = tempfile::tempdir().unwrap();
        let host = Data::new(dir.path().join("host"));
        let stub = Stub::new(&host, "up", "Up", &dir.path().join("up"));
        write_stub(&host, &stub).unwrap();
        write_marker(&stub.stored(), "up").unwrap();
        open_plain(&stub).unwrap();
        assert!(crate::db::open(&stub.root().root).is_ok(), "through the host's own link");
        // As in the container: the open place is the folder itself, not a link; and a host path with a link on the way.
        let inside = dir.path().join("c/cache/open/up");
        fs::create_dir_all(&inside).unwrap();
        assert!(crate::db::open(&inside).is_ok(), "an open place that is a folder, as in the container");
        let linked = dir.path().join("linked");
        std::os::unix::fs::symlink(dir.path(), &linked).unwrap();
        assert!(crate::db::open(&linked.join("host/cache/open/up")).is_ok(), "a link above the host's data folder");
        assert!(stub.stored().root.join("memory/memory.db").is_file(), "made where it rests");
        let other = dir.path().join("elsewhere");
        fs::create_dir_all(&other).unwrap();
        fs::remove_dir_all(stub.stored().root.join("memory")).unwrap();
        std::os::unix::fs::symlink(&other, stub.stored().root.join("memory")).unwrap();
        assert!(crate::db::open(&stub.root().root).is_err());
        assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
    }

    #[test]
    fn clearing_a_briefsafes_question_never_removes_a_host_file() {
        let dir = tempfile::tempdir().unwrap();
        let host = Data::new(dir.path().join("host"));
        let stub = Stub::new(&host, "up", "Up", &dir.path().join("up"));
        write_stub(&host, &stub).unwrap();
        write_marker(&stub.stored(), "up").unwrap();
        open_plain(&stub).unwrap();
        fs::write(host.root.join("settings.json"), "{}").unwrap();
        // The Briefsafe's question folder made a link to the host's data folder.
        let asks = crate::ask::request_file(&stub.root().root, "settings").parent().unwrap().to_path_buf();
        fs::create_dir_all(asks.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&host.root, &asks).unwrap();
        crate::ask::clear(&stub.root().root, "settings");
        assert!(host.root.join("settings.json").exists(), "the host's file stays");
        assert!(crate::ask::answer(&stub.root().root, "settings", "allow", &serde_json::Value::Null).is_err());
    }

    #[test]
    fn a_view_held_on_a_briefsafes_page_is_not_noted_on_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let host = Data::new(dir.path().join("host"));
        let stub = Stub::new(&host, "up", "Up", &dir.path().join("up"));
        write_stub(&host, &stub).unwrap();
        write_marker(&stub.stored(), "up").unwrap();
        open_plain(&stub).unwrap();
        fs::create_dir_all(&stub.folder).unwrap();
        fs::write(stub.folder.join("plan.md"), "x").unwrap();
        use crate::view::{Link, set_view, views};
        set_view(&host, "view", &Link::Target(stub.folder.join("plan.md").to_string_lossy().to_string(), "plan".into()));
        set_view(&host, "view2", &Link::Target(stub.open_at.join("view/a.html").to_string_lossy().to_string(), "a".into()));
        assert!(views(&host).iter().all(|(_, l)| *l == Link::Follow), "nothing of the Briefsafe noted");
        set_view(&host, "view", &Link::Target("/tmp/x.html".into(), "x".into()));
        assert!(views(&host).iter().any(|(_, l)| matches!(l, Link::Target(..))), "the host's own still kept");
    }

    #[test]
    fn a_briefsafes_records_cannot_give_its_tab_a_path_or_a_host_number() {
        let dir = tempfile::tempdir().unwrap();
        let host = Data::new(dir.path().join("host"));
        let stub = Stub::new(&host, "up", "Up", &dir.path().join("up"));
        write_stub(&host, &stub).unwrap();
        write_marker(&stub.stored(), "up").unwrap();
        open_plain(&stub).unwrap();
        let rec = |d: &Data, file: &str, v: &str| { fs::create_dir_all(d.root.join("sessions")).unwrap(); fs::write(d.root.join("sessions").join(file), v).unwrap(); };
        rec(&host, "h1.json", r#"{"id":"h1"}"#);
        crate::sessions::set_tab_briefsafe(&host, "t1", Some("up"));
        rec(&stub.root(), "z.json", r#"{"id":"../../../.bashrc","tab":"t1","lastActive":9}"#);
        rec(&stub.root(), "y.json", r#"{"id":"p9","tab":"t1","lastActive":9}"#);
        rec(&stub.root(), "h1.json", r#"{"id":"h1","tab":"t1","lastActive":9}"#);
        assert_eq!(crate::sessions::session_of_tab(&host, "t1"), None, "a path, a number not its file's, a host number");
        rec(&stub.root(), "p1.json", r#"{"id":"p1","tab":"t1","lastActive":1,"movedTo":""}"#);
        assert_eq!(crate::sessions::session_of_tab(&host, "t1").as_deref(), Some("p1"));
        rec(&stub.root(), "p2.json", r#"{"id":"p2","movedTo":"../settings"}"#);
        assert_eq!(crate::sessions::current_id(&host, "p2"), "p2", "a move to a path is not followed");
    }

    #[test]
    fn a_host_view_list_keeps_nothing_of_a_briefsafe() {
        let dir = tempfile::tempdir().unwrap();
        let host = Data::new(dir.path().join("host"));
        let stub = Stub::new(&host, "up", "Up", &dir.path().join("up"));
        write_stub(&host, &stub).unwrap();
        write_marker(&stub.stored(), "up").unwrap();
        fs::write(stub.folder.join("plan.md"), "x").unwrap();
        let mut h = crate::view::History::load(host.root.join("view/history/s-h1"));
        h.push(&stub.folder.join("plan.md").to_string_lossy(), "Plan of Up");
        h.push("https://example.org/", "Example");
        let saved = fs::read_to_string(host.root.join("view/history/s-h1/index.json")).unwrap();
        assert!(!saved.contains("Plan of Up") && saved.contains("Example"), "{saved}");
    }

    #[test]
    fn a_briefsafe_cannot_take_a_host_conversations_number() {
        let dir = tempfile::tempdir().unwrap();
        let host = Data::new(dir.path().join("host"));
        let stub = Stub::new(&host, "up", "Up", &dir.path().join("up"));
        write_stub(&host, &stub).unwrap();
        write_marker(&stub.stored(), "up").unwrap();
        open_plain(&stub).unwrap();
        for d in [&host, &stub.root()] { fs::create_dir_all(d.root.join("sessions")).unwrap(); fs::write(d.root.join("sessions/s1.json"), r#"{"id":"s1"}"#).unwrap(); }
        fs::write(stub.root().root.join("sessions/p1.json"), r#"{"id":"p1"}"#).unwrap();
        let roots = Roots::new(host.clone());
        assert_eq!(roots.briefsafe_of("s1"), None, "the host's own");
        assert_eq!(roots.briefsafe_of("p1").as_deref(), Some("up"));
        // A link named like a record is no record.
        std::os::unix::fs::symlink(host.root.join("sessions/s1.json"), stub.root().root.join("sessions/p2.json")).unwrap();
        assert_eq!(roots.briefsafe_of("p2"), None);
    }

    #[test]
    fn data_from_before_the_name_briefsafe_is_moved_once() {
        let d = Data::new(base("old"));
        let put = |p: &str, t: &str| { let p = d.root.join(p); fs::create_dir_all(p.parent().unwrap()).unwrap(); fs::write(p, t).unwrap(); };
        put("projects/up.json", r#"{"id":"up"}"#);
        put("projects/up/project.json", r#"{"docs":[{"original":"/d/addons/project-docs/wbs/WBS.md"}]}"#);
        put("addons/project-docs/wbs/WBS.md", "# WBS\n");
        put("addons/installed.json", r#"["project-docs/wbs","themes/a"]"#);
        rename_old(&d);
        let read = |p: &str| fs::read_to_string(d.root.join(p)).unwrap_or_default();
        assert_eq!(read("briefsafes/up.json"), r#"{"id":"up"}"#);
        assert_eq!(read("briefsafes/up/briefsafe.json"), r#"{"docs":[{"original":"/d/addons/briefsafe-docs/wbs/WBS.md"}]}"#);
        assert!(!d.root.join("projects").exists() && !d.root.join("briefsafes/up/project.json").exists());
        assert_eq!((read("addons/briefsafe-docs/wbs/WBS.md").as_str(), read("addons/installed.json").as_str()), ("# WBS\n", r#"["briefsafe-docs/wbs","themes/a"]"#));
        // Once: a later `projects/` (made by an old build) is left alone.
        put("projects/late.json", "{}");
        rename_old(&d);
        assert!(d.root.join("projects/late.json").exists() && !d.root.join("briefsafes/late.json").exists());
        let _ = fs::remove_dir_all(&d.root);
    }

    #[test]
    fn the_kept_list_of_briefsafes_follows_new_and_removed_stubs() {
        let dir = tempfile::tempdir().unwrap();
        let host = Data::new(dir.path().join("host"));
        fs::create_dir_all(host.root.join("briefsafes")).unwrap();
        assert!(stubs(&host).is_empty());
        write_stub(&host, &Stub::new(&host, "a", "A", &dir.path().join("a"))).unwrap();
        assert_eq!(stubs(&host).len(), 1);
        write_stub(&host, &Stub::new(&host, "b", "B", &dir.path().join("b"))).unwrap();
        assert_eq!(stubs(&host).iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        remove_stub(&host, "a");
        assert_eq!(stubs(&host).iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["b"]);
    }

    #[test]
    fn a_briefsafe_session_is_found_in_its_briefsafes_root_and_others_in_the_hosts() {
        let b = base("find");
        let host = Data::new(b.join("host"));
        let stub = Stub::new(&host, "up", "Up", &b.join("work/up"));
        write_stub(&host, &stub).unwrap();
        // A folder beside the stubs is not a stub.
        fs::create_dir_all(host.root.join("briefsafes/old")).unwrap();
        fs::write(host.root.join("briefsafes/old/briefsafe.json"), "{}").unwrap();
        assert_eq!(stubs(&host), vec![stub.clone()]);
        let roots = Roots::new(host.clone());
        assert!(roots.briefsafes().is_empty(), "not open: its data root has no Briefsafe yet");

        let st = stub.stored();
        fs::create_dir_all(st.root.join("briefsafes/up")).unwrap();
        fs::write(st.root.join("briefsafes/up/briefsafe.json"), "{}").unwrap();
        write_marker(&st, "up").unwrap();
        assert!(roots.briefsafes().is_empty(), "closed: not seen");
        open_plain(&stub).unwrap();
        let pr = stub.root();
        for (d, id) in [(&host, "h1"), (&pr, "p1")] {
            fs::create_dir_all(d.root.join("sessions")).unwrap();
            fs::write(d.root.join(format!("sessions/{id}.json")), "{}").unwrap();
        }
        assert_eq!(roots.all().iter().map(|d| d.root.clone()).collect::<Vec<_>>(), vec![host.root.clone(), pr.root.clone()]);
        assert_eq!(roots.of_session("p1").root, pr.root);
        assert_eq!(roots.of_session("h1").root, host.root);
        assert_eq!(roots.of_session("new").root, host.root);
        assert_eq!((roots.briefsafe_of("p1"), roots.briefsafe_of("h1")), (Some("up".to_string()), None));
        assert_eq!(briefsafe_root_of(&host, &b.join("work/up/src")).map(|s| s.id), Some("up".into()));
        assert!(briefsafe_root_of(&host, &b.join("work/upper")).is_none(), "a folder that only starts with the name");

        // Its sessions' transcripts are in its own Claude folder, not the person's.
        assert_eq!(pr.claude_dir(), Some(pr.root.join(CLAUDE_DIR)));
        let t = pr.root.join("claude/projects/-w-up");
        fs::create_dir_all(&t).unwrap();
        fs::write(t.join("p1.jsonl"), "{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n{\"type\":\"assistant\",\"message\":{\"content\":\"ok\"}}\n").unwrap();
        assert!(crate::sessions::has_conversation(&pr, "p1"));
        assert_ne!(host.claude_dir(), pr.claude_dir());

        // What a Briefsafe's programs say and ask for reaches the host's readers.
        crate::status::say(&pr, "from the Briefsafe", 30);
        assert_eq!(crate::status::current(&host).as_deref(), Some("from the Briefsafe"));
        crate::view::ask(&pr, &crate::view::for_session("p1"), &json!({"open": "x"})).unwrap();
        assert_eq!(crate::view::take_requests(&host, &crate::view::for_session("p1")), vec![json!({"open": "x"})]);

        // Open is the host's link, not a file the Briefsafe's agents can delete.
        fs::remove_file(pr.root.join("briefsafes/up/briefsafe.json")).unwrap();
        assert!(stub.open());
        close_plain(&stub).unwrap();
        assert_eq!(roots.of_session("p1").root, host.root, "a closed Briefsafe's sessions are not found");
        assert!(known_session(&host, "p1").is_none(), "and nothing is written for them anywhere");
        assert!(write_atomic(&stub.open_at.join("view/x.json"), "late").is_err(), "a late write does not make the place again");
        assert!(fs::symlink_metadata(&stub.open_at).is_err());
        // Something left at the open place: an empty folder goes, anything else is in the way and said so.
        fs::create_dir_all(&stub.open_at).unwrap();
        open_plain(&stub).unwrap();
        close_plain(&stub).unwrap();
        fs::create_dir_all(stub.open_at.join("x")).unwrap();
        assert!(open_plain(&stub).is_err());
        fs::remove_dir_all(&stub.open_at).unwrap();
        // A folder that is not this Briefsafe's (moved, replaced) is not opened.
        fs::remove_file(st.root.join(MARKER)).unwrap();
        assert!(open_plain(&stub).is_err() && !stub.open());
        write_marker(&st, "up").unwrap();
        assert!(st.root.join("sessions/p1.json").exists(), "closing leaves the data where it rests");
        remove_stub(&host, "up");
        fs::remove_dir_all(&b).unwrap();
    }
}
