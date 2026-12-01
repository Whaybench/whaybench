//! Briefsafes: create, and find by folder.
use std::{fs, path::{Path, PathBuf}};

use serde_json::{Value, json};

use crate::{Res, Store, arr, now_ms, s, write_json};

impl Store {
    pub fn create_briefsafe(&self, bid: &str, name: &str, desc: &str, paths: Vec<String>) -> Res<Value> {
        if self.get_briefsafe(bid).is_some() { return Err(format!("Briefsafe exists: {bid}")); }
        let p = json!({"id": bid, "name": name, "desc": desc, "docs": [], "paths": paths, "created": now_ms()});
        write_json(&self.bdir(bid).join("briefsafe.json"), &p)?;
        Ok(p)
    }

    /// Notes the Briefsafe folder and whether it is a subvolume (spec 3.22).
    pub fn set_folder(&self, bid: &str, folder: &str, subvolume: bool) -> Res<Value> {
        let mut p = self.get_briefsafe(bid).ok_or_else(|| format!("no Briefsafe: {bid}"))?;
        p["folder"] = json!(folder);
        p["subvolume"] = json!(subvolume);
        p["kind"] = json!("briefsafe");
        write_json(&self.bdir(bid).join("briefsafe.json"), &p)?;
        Ok(p)
    }

    /// Makes a Briefsafe (spec 3.22): its folder (a subvolume on btrfs, `from` copied in), its data root
    /// `<folder>/.whaybench` laid out like a data folder with the Briefsafe in it and a copy of every document
    /// template, the host's stub, and the first snapshot; its Briefsafe map from a kept map file (`whaybench-map`: nodes
    /// and a title) when one is given. Everything that can refuse is asked before the folder is made; a failure after it
    /// removes what was made. Answers the Briefsafe, the first snapshot and, with `vault` (its data encrypted), the
    /// recovery key, shown once.
    #[allow(clippy::too_many_arguments)]
    pub fn create_in_folder(&self, bid: &str, name: &str, desc: &str, mut paths: Vec<String>, folder: &str, from: Option<&Path>, vault: bool, map: Option<&Path>) -> Res<(Value, Option<crate::folder::Taken>, Option<String>)> {
        // A kept map to start from: read before anything is made (a bad file makes nothing).
        let map = match map {
            Some(f) => {
                // With its nodes' content (a saved map may only name them, by their numbers in the host's memory).
                let m = wb_core::map::view_file(&self.data.root, f).map_err(|e| format!("{}: not a map file ({e})", f.display()))?;
                let title = Some(s(&m, "title")).filter(|t| !t.is_empty()).unwrap_or(name).to_string();
                Some((m["nodes"].as_array().cloned().unwrap_or_default(), title))
            }
            None => None,
        };
        use wb_core::roots::{self, Stub};
        // A plain name: its open place's marks are that name with an extension (`.lock`, `.closing`), which no other id may be.
        if wb_core::map::safe_id(bid).is_err() { return Err(format!("not a Briefsafe id (letters, digits, - and _ only): {bid}")); }
        if roots::stubs(&self.data).iter().any(|s| s.id == bid) { return Err(format!("Briefsafe exists: {bid}")); }
        let inside = |a: &str, b: &str| a == b || Path::new(a).starts_with(b) || Path::new(b).starts_with(a);
        let taken: Vec<(String, String)> = roots::stubs(&self.data).into_iter().map(|s| (s.id, s.folder.to_string_lossy().to_string())).collect();
        if let Some((other, _)) = taken.iter().find(|(_, f)| inside(folder, f)) {
            return Err(format!("the folder is inside or around the folder of Briefsafe {other} (a snapshot would not hold the inner one)"));
        }
        // podman takes a mount as `from:to[:options]`: a folder with a colon in its path could not be mounted.
        if folder.contains(':') { return Err(format!("a Briefsafe folder's path cannot hold ':' ({folder})")); }
        let dir = Path::new(folder);
        let subvolume = crate::folder::make(dir, from)?;
        let stub = Stub { vault, made: roots::new_made(), ..Stub::new(&self.data, bid, name, dir) };
        let mut recovery = None;
        let made = (|| -> Res<Value> {
            // A copied folder's own Whaybench data (another Briefsafe's, or a link to one) is not this Briefsafe's.
            let data = dir.join(roots::BRIEFSAFE_DATA);
            match fs::symlink_metadata(&data) {
                Ok(m) if m.is_dir() => fs::remove_dir_all(&data).map_err(|e| e.to_string())?,
                Ok(_) => fs::remove_file(&data).map_err(|e| e.to_string())?,
                Err(_) => {}
            }
            if vault {
                recovery = Some(wb_core::vault::create(&stub)?);
                // Whose the vault is, readable without its key (the snapshots are told apart by it); the agents never
                // see where it rests.
                roots::write_marker_as(&wb_core::paths::Data::new(wb_core::vault::cipher_dir(&stub)), bid, &stub.made).map_err(|e| e.to_string())?;
                wb_core::vault::mount(&stub)?;
            }
            let inner = Store::new(stub.stored());
            roots::write_marker_as(&inner.data, bid, &stub.made).map_err(|e| e.to_string())?;
            if !paths.iter().any(|p| p == folder) { paths.insert(0, folder.to_string()); }
            inner.create_briefsafe(bid, name, desc, paths)?;
            if let Some((nodes, title)) = &map {
                // A whole copy in the Briefsafe: what its items point back at, readable there.
                let kept = Path::new("imported").join("start.json");
                let file = inner.data.root.join(&kept);
                fs::create_dir_all(file.parent().unwrap_or(&inner.data.root)).map_err(|e| e.to_string())?;
                write_json(&file, &json!({"format": "whaybench-map", "title": title, "nodes": nodes}))?;
                inner.map_from_nodes(bid, nodes, title, &stub.open_at.join(&kept).to_string_lossy())?;
            }
            let p = inner.set_folder(bid, folder, subvolume)?;
            // The templates as they are now: later changes to the add-ons do not reach this Briefsafe.
            let templates = self.data.root.join("addons/briefsafe-docs");
            if templates.is_dir() {
                let to = inner.data.root.join("addons/briefsafe-docs");
                fs::create_dir_all(&to).map_err(|e| e.to_string())?;
                crate::folder::copy_into(&templates, &to)?;
            }
            exclude_from_git(dir)?;
            roots::write_stub(&self.data, &stub).map_err(|e| e.to_string())?;
            // Made closed: the vault is opened by `open`.
            if vault { wb_core::vault::unmount(&stub)?; }
            Ok(p)
        })();
        let p = match made {
            Ok(p) => p,
            Err(e) => {
                roots::remove_stub(&self.data, bid);
                // Only the key this making stored (its name is this making's own: no other vault's key goes).
                if vault { let _ = wb_core::vault::unmount(&stub); if recovery.is_some() { let _ = wb_core::secret::delete(&wb_core::vault::key_name(&stub)); } }
                return Err(match crate::folder::discard(dir, subvolume) { Ok(()) => e, Err(e2) => format!("{e}; the folder made is left at {folder}: {e2}") });
            }
        };
        // The first state, before anything is changed in it.
        // The Briefsafe is made either way: a first snapshot that failed is said, not taken for a failed Briefsafe.
        let first = subvolume.then(|| crate::folder::snapshot(dir).unwrap_or_else(|e| crate::folder::Taken { name: String::new(), warning: Some(format!("no first snapshot: {e}")) }));
        Ok((p, first, recovery))
    }

    pub fn briefsafe_for_cwd(&self, cwd: &str) -> Option<Value> {
        let mut best: Option<(Value, usize)> = None;
        for p in self.list_briefsafes() {
            for path in arr(&p, "paths").iter().filter_map(Value::as_str) {
                let path = path.trim_end_matches('/');
                if (cwd == path || cwd.starts_with(&format!("{path}/"))) && best.as_ref().is_none_or(|b| path.len() > b.1) { best = Some((p.clone(), path.len())); }
            }
        }
        best.map(|b| b.0)
    }
}

/// Where a repository's `info/exclude` is. In a worktree or a submodule `.git` is a file naming a folder, and a
/// worktree's folder names the one it shares with the others (`commondir`). None: not a repository git would open.
fn git_dir(top: &Path) -> Option<PathBuf> {
    let git = top.join(".git");
    if git.is_dir() { return Some(git); }
    let dir = top.join(fs::read_to_string(git).ok()?.strip_prefix("gitdir:")?.trim());
    if !dir.join("HEAD").is_file() { return None; }
    Some(match fs::read_to_string(dir.join("commondir")) { Ok(shared) => dir.join(shared.trim()), Err(_) => dir })
}

/// The Briefsafe's data stays out of a git repository in its folder: `.whaybench/` in `.git/info/exclude`, so a
/// commit of everything does not take it along. The repository's own files are not changed.
pub fn exclude_from_git(dir: &Path) -> Res<()> {
    // The repository the folder is in, its own or one around it. Those further out too, where it can be done: they take
    // in what the nearest does not cover (a Briefsafe's snapshots are beside its folder).
    let mut nearest = true;
    for (top, git) in dir.ancestors().filter(|a| a.join(".git").exists()).filter_map(|a| Some((a, git_dir(a)?))) {
        let done = exclude_in(top, &git, dir);
        if nearest { done?; }
        nearest = false;
    }
    Ok(())
}

fn exclude_in(top: &Path, git: &Path, dir: &Path) -> Res<()> {
    let file = git.join("info/exclude");
    // Missing is empty; one that cannot be read is not overwritten as if it were.
    let now = match fs::read_to_string(&file) { Ok(t) => t, Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(), Err(e) => return Err(format!("{}: {e}", file.display())) };
    // Names as they are, not as patterns.
    let plain = |p: &Path| { let mut out = String::new(); for c in p.to_string_lossy().chars() { if "\\*?[".contains(c) { out.push('\\'); } out.push(c); } out };
    let rel = dir.strip_prefix(top).map(plain).unwrap_or_default();
    let mut lines = vec![if rel.is_empty() { format!("/{}/", wb_core::roots::BRIEFSAFE_DATA) } else { format!("/{rel}/{}/", wb_core::roots::BRIEFSAFE_DATA) }];
    // In a repository around the folder its snapshots are inside too, each with a copy of the data.
    if !rel.is_empty() {
        let name = dir.file_name().map(|n| plain(Path::new(n))).unwrap_or_default();
        let parent = Path::new(&rel).parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        lines.push(if parent.is_empty() { format!("/.{name}.snapshots/") } else { format!("/{parent}/.{name}.snapshots/") });
    }
    lines.retain(|l| !now.lines().any(|x| x.trim() == l));
    if lines.is_empty() { return Ok(()); }
    fs::create_dir_all(git.join("info")).map_err(|e| e.to_string())?;
    let sep = if now.is_empty() || now.ends_with('\n') { "" } else { "\n" };
    fs::write(&file, format!("{now}{sep}{}\n", lines.join("\n"))).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use super::*;
    use crate::{docaddons::DocAddon, read, scratch, text};

    /// A Briefsafe with one document, added from a template as the person would.
    fn setup() -> Store {
        let st = scratch("t");
        st.create_briefsafe("t", "Test", "", vec![]).unwrap();
        let md = st.data.root.join("spec.md");
        fs::write(&md, "# Spec\n\n## 1 Overview\n").unwrap();
        st.add_doc("t", &DocAddon { id: "spec".into(), name: "Spec".into(), md, original: None }).unwrap();
        st
    }
    #[test]
    fn a_briefsafe_with_its_own_folder_is_of_the_briefsafe_kind() {
        let st = setup();
        let p = st.set_folder("t", "/w/t", true).unwrap();
        assert_eq!((s(&p, "kind"), s(&p, "folder"), p["subvolume"].as_bool()), ("briefsafe", "/w/t", Some(true)));
        assert_eq!(st.get_briefsafe("t").unwrap(), p);
    }

    #[test]
    fn a_briefsafes_data_is_excluded_from_git_in_a_worktree_and_a_submodule_too() {
        let t = std::env::temp_dir().join(format!("wb-exclude-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        let put = |p: &str, text: &str| { let p = t.join(p); fs::create_dir_all(p.parent().unwrap()).unwrap(); fs::write(p, text).unwrap(); };
        let exclude = |p: &str| fs::read_to_string(t.join(p)).unwrap_or_default();
        // A repository around them all: what is in a worktree is that one's, not this one's.
        fs::create_dir_all(t.join(".git")).unwrap();
        put("main/.git/worktrees/w/HEAD", "ref: refs/heads/w\n");
        put("main/.git/worktrees/w/commondir", "../..\n");
        put("w/.git", &format!("gitdir: {}\n", t.join("main/.git/worktrees/w").display()));
        fs::create_dir_all(t.join("w/up")).unwrap();
        exclude_from_git(&t.join("w")).unwrap();
        exclude_from_git(&t.join("w/up")).unwrap();
        exclude_from_git(&t.join("w")).unwrap();
        assert_eq!(exclude("main/.git/info/exclude"), "/.whaybench/\n/up/.whaybench/\n/.up.snapshots/\n");
        put("main/.git/modules/s/HEAD", "ref: refs/heads/main\n");
        put("main/s/.git", "gitdir: ../.git/modules/s\n");
        exclude_from_git(&t.join("main/s")).unwrap();
        assert_eq!(exclude("main/.git/modules/s/info/exclude"), "/.whaybench/\n");
        // The repository around them has them out as well (a submodule's snapshots are its).
        assert_eq!(exclude(".git/info/exclude"), "/w/.whaybench/\n/.w.snapshots/\n/w/up/.whaybench/\n/w/.up.snapshots/\n/main/s/.whaybench/\n/main/.s.snapshots/\n");
        // A `.git` file that names no repository (a submodule copied elsewhere): git takes it for the one around it.
        put("gone/.git", "gitdir: ../nonexistent\n");
        exclude_from_git(&t.join("gone")).unwrap();
        assert!(exclude(".git/info/exclude").ends_with("/gone/.whaybench/\n/.gone.snapshots/\n"));
        // A name with letters git reads as a pattern: as git itself sees it.
        let git = |args: &[&str]| std::process::Command::new("git").arg("-C").arg(t.join("real")).args(args).output().unwrap();
        fs::create_dir_all(t.join("real")).unwrap();
        assert!(git(&["init", "-q"]).status.success());
        put("real/a[1]*/.whaybench/f", "x");
        exclude_from_git(&t.join("real/a[1]*")).unwrap();
        assert!(git(&["check-ignore", "-q", "a[1]*/.whaybench/f"]).status.success());
        let _ = fs::remove_dir_all(&t);
    }

    #[test]
    fn a_briefsafe_keeps_its_data_in_its_folder_and_only_a_stub_on_the_host() {
        let host = scratch("bs");
        let md = host.data.root.join("addons/briefsafe-docs/wbs/WBS.md");
        fs::create_dir_all(md.parent().unwrap()).unwrap();
        fs::write(&md, "# WBS\n").unwrap();
        let work = host.data.root.join("work");
        let src = work.join("old");
        fs::create_dir_all(src.join(".git/info")).unwrap();
        fs::write(src.join("a.txt"), "hi").unwrap();
        // The source's own Whaybench data, here a link to somewhere else: not copied in as this Briefsafe's.
        let elsewhere = work.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, src.join(".whaybench")).unwrap();
        let folder = work.join("up").to_string_lossy().to_string();
        assert!(host.create_in_folder("../up", "Up", "", vec![], &folder, Some(&src), false, None).is_err());
        assert!(!Path::new(&folder).exists(), "a refusal makes nothing");
        let (p, _, _) = host.create_in_folder("up", "Up", "", vec![], &folder, Some(&src), false, None).unwrap();
        assert_eq!(s(&p, "kind"), "briefsafe");
        assert!(host.get_briefsafe("up").is_none(), "the Briefsafe is not in the host's store");
        let stubs = wb_core::roots::stubs(&host.data);
        assert_eq!((stubs.len(), stubs[0].open()), (1, false), "made closed");
        wb_core::roots::open_plain(&stubs[0]).unwrap();
        assert!(stubs[0].open());
        let inner = Store::new(stubs[0].root());
        assert_eq!(s(&inner.get_briefsafe("up").unwrap(), "folder"), folder);
        assert_eq!(fs::read_to_string(inner.data.root.join("addons/briefsafe-docs/wbs/WBS.md")).unwrap(), "# WBS\n");
        assert_eq!(fs::read_to_string(Path::new(&folder).join(".git/info/exclude")).unwrap(), "/.whaybench/\n");
        assert!(fs::symlink_metadata(Path::new(&folder).join(".whaybench")).unwrap().is_dir() && fs::read_dir(&elsewhere).unwrap().count() == 0, "its own data, nothing written through the link");
        // Started from a map: its items point at a whole copy in the Briefsafe.
        let file = host.data.root.join("m.json");
        std::fs::write(&file, r#"{"format":"whaybench-map","title":"","nodes":[{"id":"a","label":"Top"},{"id":"b","parent":"a","label":"Below"}]}"#).unwrap();
        host.create_in_folder("mapped", "Mapped", "", vec![], &format!("{folder}-map"), None, false, Some(&file)).unwrap();
        let st = wb_core::roots::stubs(&host.data).into_iter().find(|s| s.id == "mapped").unwrap();
        let m = Store::new(st.stored()).briefsafe_map("mapped");
        assert_eq!(arr(&m, "items").len(), 2);
        assert_eq!(s(&arr(&m, "areas")[0], "title"), "Mapped", "a map without a title takes the Briefsafe's name");
        assert_eq!(arr(&arr(&m, "items")[0], "origin")[0]["imported"], json!(st.open_at.join("imported/start.json")));
        assert!(st.stored().root.join("imported/start.json").is_file());
        crate::folder::discard(&st.folder, crate::folder::is_subvolume(&st.folder)).unwrap();
        wb_core::roots::remove_stub(&host.data, "mapped");
        assert!(host.create_in_folder("up", "Up", "", vec![], &format!("{folder}2"), None, false, None).is_err(), "the id is taken");
        assert!(host.create_in_folder("in", "In", "", vec![], &format!("{folder}/in"), None, false, None).is_err(), "not inside another");
        // Snapshots of a test folder on btrfs are read-only: made writable and deleted where the mount option allows;
        // elsewhere what is left goes with the test data root below.
        let dir = Path::new(&folder);
        // Once each: a snapshot that cannot be deleted must not keep the test going round.
        for n in crate::folder::snapshots(dir) {
            let at = dir.with_file_name(".up.snapshots").join(&n);
            let _ = std::process::Command::new("btrfs").args(["property", "set", "-ts"]).arg(&at).args(["ro", "false"]).status();
            let _ = std::process::Command::new("btrfs").args(["subvolume", "delete"]).arg(&at).output();
        }
        let _ = crate::folder::discard(dir, true);
        let _ = fs::remove_dir_all(&host.data.root);
    }

    fn change(p: &Path, f: impl Fn(&str) -> String) { let t = text(p); fs::write(p, f(&t)).unwrap(); }
    fn edit(st: &Store, f: impl Fn(&str) -> String, what: &str) -> Value {
        let p = st.checkout("t", "spec", "s1").unwrap();
        change(&p, f);
        st.put("t", "spec", "s1", what, None, "").unwrap()
    }
    fn append(p: &Path, t: &str) { change(p, |x| format!("{x}{t}")); }

    #[test]
    fn bad_new_briefsafes_are_refused() {
        let st = setup();
        assert!(st.create_briefsafe("t", "x", "", vec![]).is_err(), "same id");
    }

    #[test]
    fn put_records_changed_section() {
        let st = setup();
        let r = edit(&st, |t| format!("{t}\n## 9 new section\ncontent\n"), "new section");
        assert_eq!(r["paths"], json!(["9 new section"]));
        assert!(st.document("t", "spec").contains("## 9 new section"));
    }

    #[test]
    fn put_needs_a_summary_and_an_unchanged_copy_records_nothing() {
        let st = setup();
        let p = st.checkout("t", "spec", "s1").unwrap();
        append(&p, "\nadded\n");
        assert!(st.put("t", "spec", "s1", "", None, "").is_err());
        let q = st.checkout("t", "spec", "s2").unwrap();
        assert!(q.exists());
        assert_eq!(st.put("t", "spec", "s2", "as it is", None, "").unwrap()["unchanged"], json!(true));
    }

    #[test]
    fn put_fails_when_document_changed_since_checkout() {
        let st = setup();
        let late = st.checkout("t", "spec", "s1").unwrap();
        let first = st.checkout("t", "spec", "s2").unwrap();
        append(&first, "\nother session\n");
        st.put("t", "spec", "s2", "other session", None, "").unwrap();
        append(&late, "\nlate fix\n");
        assert!(st.put("t", "spec", "s1", "late fix", None, "").is_err());
    }

    #[test]
    fn removing_and_renaming_go_through_at_once() {
        let st = setup();
        edit(&st, |t| format!("{t}\n## 9 new chapter\n### 9.1 first section\nbody one\n### 9.2 second section\nbody two\n"), "new chapter");
        assert!(edit(&st, |t| t.replace("### 9.2 second section", "### 9.3 fixed name"), "name only changed").get("committed").is_some());
        assert!(edit(&st, |t| t.replace("### 9.1 first section\nbody one\n", ""), "section removed").get("committed").is_some());
        assert!(!st.document("t", "spec").contains("9.1 first section"));
    }

    #[test]
    fn the_briefsafe_map_is_recorded() {
        let st = setup();
        st.map_put("t", &json!({"areas":[{"id":"ar","title":"Area"}],"items":[{"id":"i1","area":"ar","text":"item","stage":"idea","origin":"node"}]}), "s1").unwrap();
        assert_eq!(st.briefsafe_map("t")["items"][0]["origin"], json!([{"label":"node"}]));
        assert!(st.recent("t", None).iter().any(|c| c.get("itemEvent").is_some() && s(c, "doc") == "map"));
    }

    #[test]
    fn map_rules() {
        let st = setup();
        assert!(st.map_put("t", &json!({"areas":[{"id":"x"}]}), "s1").is_err(), "a new area needs a title");
        st.map_put("t", &json!({"areas":[{"id":"ar","title":"Area"}],"items":[{"id":"a","area":"ar","text":"upper","stage":"idea"},{"id":"b","area":"ar","parent":"a","text":"lower","stage":"doing"}]}), "s1").unwrap();
        assert!(st.map_put("t", &json!({"items":[{"id":"c","area":"ar","text":"text","stage":"nope"}]}), "s1").is_err());
        assert!(st.map_put("t", &json!({"items":[{"id":"a","include":"nope"}]}), "s1").is_err());
        let r = st.map_put("t", &json!({"remove":["a"]}), "s1").unwrap();
        assert_eq!(r["removed"], json!(2), "children go along");
    }

    #[test]
    fn change_detail_shows_before_and_after() {
        let st = setup();
        edit(&st, |t| format!("{t}\n## 9 new section\nfirst\n"), "new section");
        edit(&st, |t| t.replace("first", "later"), "fixed");
        let last = st.recent("t", None)[0].clone();
        let d = st.change_detail("t", s(&last, "id"), "spec").unwrap();
        assert!(s(&d[0], "before").contains("first"));
        assert!(s(&d[0], "after").contains("later"));
    }

    #[test]
    fn a_briefsafe_is_found_by_the_longest_folder() {
        let st = scratch("cwd");
        st.create_briefsafe("a", "A", "", vec!["/w".into()]).unwrap();
        st.create_briefsafe("b", "B", "", vec!["/w/x/".into()]).unwrap();
        assert_eq!(s(&st.briefsafe_for_cwd("/w/x/y").unwrap(), "id"), "b");
        assert_eq!(s(&st.briefsafe_for_cwd("/w/z").unwrap(), "id"), "a");
        assert!(st.briefsafe_for_cwd("/wz").is_none());
    }

    #[test]
    fn work_item_is_taken_once() {
        let st = setup();
        let q = st.queue_add("t", "reflect", "node", "s1").unwrap();
        assert_eq!(st.queue_take("t", &q, "s1").unwrap(), "taken");
        assert_eq!(st.queue_take("t", &q, "s1").unwrap(), "taken", "the same session asking again");
        assert_eq!(st.queue_take("t", &q, "s2").unwrap(), "already");
        assert!(st.queue_done("t", &q, "s2", "").is_err(), "not its item");
        st.queue_done("t", &q, "s1", "reflected").unwrap();
        assert_eq!(st.queue_take("t", &q, "s3").unwrap(), "already", "a replayed request after it was done");
        assert_eq!(s(&st.queue("t", None)[0], "status"), "done");
        assert_eq!(st.queue_take("t", "none", "s3").unwrap(), "missing");
    }

    #[test]
    fn stale_take_can_be_taken_again() {
        let st = setup();
        let q = st.queue_add("t", "reflect", "node", "s1").unwrap();
        st.queue_take("t", &q, "s1").unwrap();
        let path = st.bdir("t").join("queue").join(format!("{q}.json"));
        let mut item = read(&path).unwrap();
        item["takenAt"] = json!(item["takenAt"].as_i64().unwrap() - (crate::queue::TAKE_STALE_MIN + 1) * 60_000);
        write_json(&path, &item).unwrap();
        assert_eq!(st.queue_take("t", &q, "s2").unwrap(), "taken");
    }
}
