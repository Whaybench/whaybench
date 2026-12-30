//! The free surface, without anything Wayland: panels as rectangles with tabs, how they
//! move, stick, share borders, take each other in and are saved. Panels are in stacking order: last on top.

use serde::{Deserialize, Serialize};

/// The title bar's height, from its text size (`set_title`): 28 px for 13 px text. Read everywhere a panel is laid
/// out, set by the compositor when the theme or the person's title zoom changes.
static TITLE_BITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0x403C_0000_0000_0000);
pub fn title() -> f64 { f64::from_bits(TITLE_BITS.load(std::sync::atomic::Ordering::Relaxed)) }
// Held in the tests: a test that builds the whole program (a protocol test) would change it under the layout tests
// running beside it, which measure with the height the program starts with.
pub fn set_title(text: f64) { if !cfg!(test) { TITLE_BITS.store((text * 28.0 / 13.0).round().to_bits(), std::sync::atomic::Ordering::Relaxed); } }
/// Where a tab dragged along its bar may be drawn: not past the first place or the last.
pub fn tab_left(rects: &[Rect], i: usize, left: f64) -> f64 {
    let (Some(r), Some(first), Some(last)) = (rects.get(i), rects.first(), rects.last()) else { return left };
    left.min(last.right() - r.w).max(first.x)
}

/// The place a tab dragged to `left` takes: past the middle of another, that one's.
pub fn tab_slot(rects: &[Rect], i: usize, left: f64) -> usize {
    let Some(r) = rects.get(i) else { return i };
    let left = tab_left(rects, i, left);
    let mid = |r: &Rect| r.x + r.w / 2.0;
    let mut to = i;
    while to + 1 < rects.len() && left + r.w > mid(&rects[to + 1]) { to += 1; }
    while to > 0 && to <= i && left < mid(&rects[to - 1]) { to -= 1; }
    to
}

/// The place a tab dragged to `left` takes where it would also stay: at the end of a narrow bar a tab is cut short, and
/// one that just took that place would go back at the next movement. `rects_at`: the tabs with the dragged one there.
pub fn tab_place(i: usize, left: f64, mut rects_at: impl FnMut(usize) -> Vec<Rect>) -> usize {
    let to = tab_slot(&rects_at(i), i, left);
    if to == i || tab_slot(&rects_at(to), to, left) == to { to } else { i }
}

pub const SNAP: f64 = 12.0;
pub const GRIP: f64 = 7.0;
pub const TOUCH: f64 = 2.0;
pub const MIN_W: f64 = 120.0;
pub const MIN_H: f64 = 80.0;
/// How stiffly a moving panel follows: this share of the gap per 1/60 s.
pub const STIFFNESS: f64 = 0.09;
pub const LAYOUT_FORMAT: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Rect { pub x: f64, pub y: f64, pub w: f64, pub h: f64 }

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self { Rect { x, y, w, h } }
    pub fn right(&self) -> f64 { self.x + self.w }
    pub fn bottom(&self) -> f64 { self.y + self.h }
    pub fn contains(&self, x: f64, y: f64) -> bool { x >= self.x && x < self.right() && y >= self.y && y < self.bottom() }
    pub fn bar(&self) -> Rect { Rect::new(self.x, self.y, self.w, title()) }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tab { pub id: u64, pub key: String, pub name: String }

#[derive(Clone, Debug)]
pub struct Panel {
    pub pid: u64,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub rect: Rect,
    pub tx: f64,
    pub ty: f64,
    /// A dialog: floats over the panels and is not saved.
    pub transient: bool,
    /// Takes the size its app wants (a dialog until the person resizes it); else it is given its rect.
    pub fitted: bool,
    /// A settings window: in front of everything, the joint lines included, and the only one that takes input
    /// while it is open (implies transient).
    pub modal: bool,
    /// Where it came from in the saved layout, to keep the saved stacking.
    pub saved_at: Option<usize>,
}

/// The part of `r` that a panel dropped on its `side` target takes: two target circles deep (so the circle sits in
/// its middle), at least a panel's minimum, at most half of `r`.
pub fn side_rect(r: Rect, side: Side, ring: f64, gap: f64) -> Rect {
    let w = (ring * 2.0).max(MIN_W).min((r.w - gap) / 2.0);
    let h = (ring * 2.0).max(MIN_H).min((r.h - gap) / 2.0);
    match side {
        Side::Left => Rect::new(r.x, r.y, w, r.h),
        Side::Right => Rect::new(r.right() - w, r.y, w, r.h),
        Side::Top => Rect::new(r.x, r.y, r.w, h),
        Side::Bottom => Rect::new(r.x, r.bottom() - h, r.w, h),
    }
}

/// The five places a panel held by its dot can go on another, as circle centres: the middle (into its tabs), and for
/// each side the middle of what a drop there takes (`side_rect`), kept below the title bar and short of the middle.
pub fn targets(r: Rect, ring: f64, gap: f64) -> [(How, f64, f64); 5] {
    let top = r.y + title();
    let (cx, cy) = (r.x + r.w / 2.0, top + (r.h - title()).max(0.0) / 2.0);
    let mid = |side| { let a = side_rect(r, side, ring, gap); (a.x + a.w / 2.0, a.y + a.h / 2.0) };
    let ((lx, _), (rx, _)) = (mid(Side::Left), mid(Side::Right));
    let ((_, ty), (_, by)) = (mid(Side::Top), mid(Side::Bottom));
    [(How::Tab, cx, cy), (How::Side(Side::Left), lx.min(cx), cy), (How::Side(Side::Right), rx.max(cx), cy),
     (How::Side(Side::Top), cx, ty.max(top + ring / 2.0).min(cy)), (How::Side(Side::Bottom), cx, by.max(cy))]
}

/// Where a panel that went out comes back: into the panel it was a tab of, or alone in the place it had.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Home { Join(u64), Place(Rect) }

/// Where the tab `tab` lived in `before`: with others in their panel, or alone in its place.
pub fn home_of(before: &[Panel], tab: u64) -> Option<Home> {
    let p = before.iter().find(|p| p.tabs.iter().any(|t| t.id == tab))?;
    Some(if p.tabs.len() > 1 { Home::Join(p.pid) } else { Home::Place(p.rect) })
}

/// The panels a move changed: those of `before` (as they were) whose place or tabs are not found as such in `now`.
pub fn touched(before: &[Panel], now: &[Panel]) -> Vec<Panel> {
    let same = |a: &Panel, b: &Panel| a.rect == b.rect && a.tabs.iter().map(|t| t.id).eq(b.tabs.iter().map(|t| t.id));
    before.iter().filter(|b| !b.transient && !now.iter().any(|n| same(b, n))).cloned().collect()
}

/// Undoes one move: the panels it changed (`was`, as they were) come back, the tabs they hold leave wherever they
/// are now, and everything else stays as it is. Tabs whose window is gone (`live`) are left out.
pub fn undo_one(now: &[Panel], was: &[Panel], live: impl Fn(u64) -> bool) -> Vec<Panel> {
    let theirs: Vec<u64> = was.iter().flat_map(|p| p.tabs.iter().map(|t| t.id)).collect();
    let mut out: Vec<Panel> = now.iter().cloned().map(|mut p| { p.tabs.retain(|t| !theirs.contains(&t.id)); p.active = p.active.min(p.tabs.len().saturating_sub(1)); p }).filter(|p| !p.tabs.is_empty()).collect();
    for p in was {
        let mut p = p.clone();
        p.tabs.retain(|t| live(t.id));
        p.active = p.active.min(p.tabs.len().saturating_sub(1));
        p.set_rect(p.rect);
        if !p.tabs.is_empty() { out.push(p); }
    }
    out
}

impl Panel {
    pub fn new(pid: u64, tab: Tab, rect: Rect) -> Self {
        Panel { pid, tabs: vec![tab], active: 0, rect, tx: rect.x, ty: rect.y, transient: false, fitted: false, modal: false, saved_at: None }
    }
    pub fn tab(&self) -> &Tab { &self.tabs[self.active.min(self.tabs.len() - 1)] }
    pub fn set_rect(&mut self, r: Rect) { self.rect = r; self.tx = r.x; self.ty = r.y; }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side { Left, Right, Top, Bottom }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Edges { pub left: bool, pub right: bool, pub top: bool, pub bottom: bool }

impl Edges {
    pub fn any(&self) -> bool { self.left || self.right || self.top || self.bottom }
    pub fn sides(&self) -> Vec<Side> {
        let mut v = Vec::new();
        if self.left { v.push(Side::Left); }
        if self.right { v.push(Side::Right); }
        if self.top { v.push(Side::Top); }
        if self.bottom { v.push(Side::Bottom); }
        v
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum How { Tab, Side(Side) }

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zone { pub target: u64, pub how: How, pub preview: Rect }

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Guide { X(f64), Y(f64) }

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line { pub x0: f64, pub y0: f64, pub x1: f64, pub y1: f64 }

/// The space a theme gives the frame: around the surface, between panels, around an app.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Metrics { pub outer: f64, pub gap: f64, pub pad: f64 }

#[derive(Default)]
pub struct Surface {
    pub panels: Vec<Panel>,
    pub w: f64,
    pub h: f64,
    pub m: Metrics,
    next_pid: u64,
    /// Panels in the order they were last chosen, the latest last. The stacking order is not this: free panels
    /// stay on top whichever panel was chosen.
    chosen: Vec<u64>,
}

/// Whether the panel shows the input (its tab in front): a panel with the input behind another tab does not cover others.
fn holds_input(p: &Panel) -> bool { p.tab().key.split('#').next() == Some("dev.whaybench.input") }

/// Which edges hold together: panel indexes for shared borders, and which panels are on which wall.
struct Holds { vertical: Vec<(usize, usize)>, horizontal: Vec<(usize, usize)>, walls: Vec<(usize, Side)> }

impl Surface {
    pub fn new(w: f64, h: f64) -> Self { Surface { panels: Vec::new(), w, h, m: Metrics::default(), next_pid: 1, chosen: Vec::new() } }
    /// Where the app is in a panel: below the title bar, inside the frame.
    pub fn app_of(&self, r: Rect) -> Rect {
        let pad = self.m.pad;
        Rect::new(r.x + pad, r.y + title(), (r.w - 2.0 * pad).max(1.0), (r.h - title() - pad).max(1.0))
    }
    pub fn new_pid(&mut self) -> u64 { let p = self.next_pid; self.next_pid += 1; p }
    pub fn index(&self, pid: u64) -> Option<usize> { self.panels.iter().position(|p| p.pid == pid) }
    pub fn get(&self, pid: u64) -> Option<&Panel> { self.panels.iter().find(|p| p.pid == pid) }
    pub fn get_mut(&mut self, pid: u64) -> Option<&mut Panel> { self.panels.iter_mut().find(|p| p.pid == pid) }
    pub fn holding_tab(&self, id: u64) -> Option<&Panel> { self.panels.iter().find(|p| p.tabs.iter().any(|t| t.id == id)) }

    pub fn raise(&mut self, pid: u64) {
        self.lift(pid);
        if self.index(pid).is_some() {
            let panels = &self.panels;
            self.chosen.retain(|c| *c != pid && panels.iter().any(|p| p.pid == *c));
            self.chosen.push(pid);
        }
    }

    /// Above the panels that cover it, without being the one chosen: what is chosen, and the keys, stay where they are.
    pub fn lift(&mut self, pid: u64) {
        if let Some(i) = self.index(pid) { let p = self.panels.remove(i); self.panels.push(p); }
        self.keep_order();
    }

    /// Panels that hold on to nothing (no shared border, no wall) stay above the ones that do, so a panel taken out of the
    /// layout can always be picked up again, also after a restart. The panel showing the input is above those, so what
    /// is typed always shows; settings windows and dialogs stay above all. Within each group the order stays as it is.
    pub fn keep_order(&mut self) {
        let held = self.lies_flat();
        let mut tagged: Vec<(u8, Panel)> = std::mem::take(&mut self.panels).into_iter().enumerate()
            .map(|(i, p)| (if p.modal || p.transient { 3 } else if holds_input(&p) { 2 } else if held(i) { 0 } else { 1 }, p)).collect();
        tagged.sort_by_key(|t| t.0);
        self.panels = tagged.into_iter().map(|t| t.1).collect();
    }

    /// For each panel in order: whether it holds on to a wall or shares a border with another.
    fn held(&self) -> impl Fn(usize) -> bool + use<> {
        let h = self.holds();
        move |i| h.walls.iter().any(|w| w.0 == i) || h.vertical.iter().chain(&h.horizontal).any(|(a, b)| *a == i || *b == i)
    }

    /// For each panel in order: whether it lies in the layout. A panel over one below it floats even when one of its
    /// edges happens to touch a wall or a neighbour, so the joint lines under it do not show through.
    fn lies_flat(&self) -> impl Fn(usize) -> bool + use<> {
        let held = self.held();
        let over = |a: &Rect, b: &Rect| a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom();
        // Only a panel below that lies flat counts: a panel of the layout raised over a floating one stays in the layout.
        let mut flat: Vec<bool> = Vec::with_capacity(self.panels.len());
        for (i, p) in self.panels.iter().enumerate() {
            let on_flat = self.panels[..i].iter().zip(&flat).any(|(q, f)| *f && !q.modal && over(&p.rect, &q.rect));
            // The input's panel is drawn over the joint lines and the panels that float, as it lies above them.
            flat.push(held(i) && !on_flat && !holds_input(p));
        }
        move |i| flat.get(i).copied().unwrap_or(false)
    }

    /// Panels that float, apart from settings windows: they lie above the joint lines too.
    pub fn free(&self) -> Vec<u64> {
        let held = self.lies_flat();
        self.panels.iter().enumerate().filter(|(i, p)| !p.modal && !held(*i)).map(|(_, p)| p.pid).collect()
    }

    /// Panels, the last chosen first, then the rest from the top down.
    pub fn by_choice(&self) -> impl Iterator<Item = &Panel> {
        let chosen = self.chosen.iter().rev().filter_map(|pid| self.get(*pid));
        let rest = self.panels.iter().rev().filter(|p| !self.chosen.contains(&p.pid));
        chosen.chain(rest)
    }

    /// The panel chosen last that is still there and not a settings window: the one shown as in front.
    pub fn front(&self) -> Option<u64> { self.by_choice().find(|p| !p.modal).map(|p| p.pid) }

    /// The settings window in front, or its dialog (a font or colour chooser) when one is open.
    pub fn modal(&self) -> Option<&Panel> { self.panels.iter().rev().find(|p| p.modal) }

    /// The panel on top at this point.
    pub fn top_at(&self, x: f64, y: f64) -> Option<&Panel> { self.panels.iter().rev().find(|p| p.rect.contains(x, y)) }

    /// One step of movement: each panel closes its share of the gap to its target, by elapsed time, so
    /// a slow frame does not make it lag. True when anything moved.
    pub fn step(&mut self, ms: f64) -> bool {
        let share = 1.0 - (1.0 - STIFFNESS).powf(ms / 16.667);
        let mut moved = false;
        for p in &mut self.panels {
            let (dx, dy) = (p.tx - p.rect.x, p.ty - p.rect.y);
            if dx.abs() <= 0.3 && dy.abs() <= 0.3 {
                if dx != 0.0 || dy != 0.0 { p.rect.x = p.tx; p.rect.y = p.ty; moved = true; }
            } else {
                p.rect.x += dx * share;
                p.rect.y += dy * share;
                moved = true;
            }
        }
        moved
    }

    /// What the top panel at this point would resize: the 7px band inside its edges.
    pub fn edges_at(&self, x: f64, y: f64) -> Option<(u64, Edges)> {
        let p = self.top_at(x, y)?;
        let r = p.rect;
        let e = Edges {
            left: x - r.x <= GRIP, right: r.right() - x <= GRIP,
            top: y - r.y <= GRIP, bottom: r.bottom() - y <= GRIP,
        };
        e.any().then_some((p.pid, e))
    }

    /// Panels whose border touches these edges: they move along.
    pub fn partners(&self, pid: u64, edges: Edges) -> Vec<(u64, Side)> {
        // A dialog resizes alone, and nothing moves it along.
        let Some(r) = self.get(pid).filter(|p| !p.transient).map(|p| p.rect) else { return Vec::new() };
        let gap = self.m.gap;
        let mut found = Vec::new();
        for o in self.panels.iter().filter(|o| o.pid != pid && !o.transient) {
            let q = o.rect;
            let along_y = r.bottom().min(q.bottom()) - r.y.max(q.y) > 0.0;
            let along_x = r.right().min(q.right()) - r.x.max(q.x) > 0.0;
            if edges.right && along_y && (q.x - r.right() - gap).abs() <= TOUCH { found.push((o.pid, Side::Left)); }
            if edges.left && along_y && (r.x - q.right() - gap).abs() <= TOUCH { found.push((o.pid, Side::Right)); }
            if edges.bottom && along_x && (q.y - r.bottom() - gap).abs() <= TOUCH { found.push((o.pid, Side::Top)); }
            if edges.top && along_x && (r.y - q.bottom() - gap).abs() <= TOUCH { found.push((o.pid, Side::Bottom)); }
        }
        found
    }

    /// Drags a border: the panel and everything sharing the border change together.
    pub fn resize(&mut self, pid: u64, edges: Edges, partners: &[(u64, Side)], x: f64, y: f64) {
        let gap = self.m.gap;
        let Some(p) = self.get_mut(pid) else { return };
        // Resized by the person: from now on it keeps this size, not its app's.
        p.fitted = false;
        let mut r = p.rect;
        if edges.right { r.w = (x - r.x).max(MIN_W); }
        if edges.left { let right = r.right(); r.x = x.min(right - MIN_W); r.w = right - r.x; }
        if edges.bottom { r.h = (y - r.y).max(MIN_H); }
        if edges.top { let bottom = r.bottom(); r.y = y.min(bottom - MIN_H); r.h = bottom - r.y; }
        p.set_rect(r);
        for (o, side) in partners {
            let Some(q) = self.get_mut(*o) else { continue };
            let mut n = q.rect;
            match side {
                Side::Left => { let right = n.right(); n.x = (r.right() + gap).min(right - MIN_W); n.w = right - n.x; }
                Side::Right => { n.w = (r.x - gap - n.x).max(MIN_W); }
                Side::Top => { let bottom = n.bottom(); n.y = (r.bottom() + gap).min(bottom - MIN_H); n.h = bottom - n.y; }
                Side::Bottom => { n.h = (r.y - gap - n.y).max(MIN_H); }
            }
            q.set_rect(n);
        }
    }

    /// Where a moving panel rests: edges within 12px stick to the walls' margin, to the gap beside another
    /// panel, or in line with its edges.
    pub fn snapped(&self, pid: u64, x: f64, y: f64) -> (f64, f64, Vec<Guide>) {
        let Some(p) = self.get(pid) else { return (x, y, Vec::new()) };
        let Metrics { outer, gap, .. } = self.m;
        // Lines the panel's start edge may rest on, and lines its end edge may.
        let (mut xa, mut xb) = (vec![outer], vec![self.w - outer]);
        let (mut ya, mut yb) = (vec![outer], vec![self.h - outer]);
        for o in self.panels.iter().filter(|o| o.pid != pid) {
            let q = o.rect;
            xa.extend([q.x, q.right() + gap]);
            xb.extend([q.right(), q.x - gap]);
            ya.extend([q.y, q.bottom() + gap]);
            yb.extend([q.bottom(), q.y - gap]);
        }
        let stick = |start: f64, size: f64, a: &[f64], b: &[f64]| {
            let (mut best, mut near, mut hit) = (start, SNAP + 1.0, None);
            for &line in a {
                if (start - line).abs() < near { best = line; near = (start - line).abs(); hit = Some(line); }
            }
            for &line in b {
                if (start + size - line).abs() < near { best = line - size; near = (start + size - line).abs(); hit = Some(line); }
            }
            (best, hit)
        };
        let (nx, gx) = stick(x, p.rect.w, &xa, &xb);
        let (ny, gy) = stick(y, p.rect.h, &ya, &yb);
        let mut guides = Vec::new();
        if let Some(g) = gx { guides.push(Guide::X(g)); }
        if let Some(g) = gy { guides.push(Guide::Y(g)); }
        (nx, ny, guides)
    }

    /// What dropping `held` here would do: the target circle under the pointer, of the top panel that has one there.
    pub fn drop_zone(&self, held: u64, x: f64, y: f64, ring: f64) -> Option<Zone> {
        let gap = self.m.gap;
        let (t, how) = self.panels.iter().rev().filter(|p| p.pid != held && !p.transient).find_map(|p| {
            targets(p.rect, ring, gap).into_iter().find(|(_, tx, ty)| (x - tx).hypot(y - ty) <= ring / 2.0).map(|(how, _, _)| (p, how))
        })?;
        let preview = match how { How::Tab => t.rect, How::Side(side) => side_rect(t.rect, side, ring, gap) };
        Some(Zone { target: t.pid, how, preview })
    }

    /// Carries out a drop: into tabs (the dropped one's front tab in front), or the other panel gives way.
    pub fn apply_drop(&mut self, held: u64, zone: Zone) {
        match zone.how {
            How::Tab => {
                let Some(i) = self.index(held) else { return };
                let h = self.panels.remove(i);
                let Some(t) = self.get_mut(zone.target) else { self.panels.push(h); return };
                let mut tabs = h.tabs;
                tabs.append(&mut t.tabs);
                t.tabs = tabs;
                t.active = h.active;
                self.raise(zone.target);
            }
            How::Side(side) => {
                let gap = self.m.gap;
                let Some(t) = self.get_mut(zone.target) else { return };
                let (r, half) = (t.rect, zone.preview);
                let rest = match side {
                    Side::Left => Rect::new(half.right() + gap, r.y, r.w - half.w - gap, r.h),
                    Side::Right => Rect::new(r.x, r.y, r.w - half.w - gap, r.h),
                    Side::Top => Rect::new(r.x, half.bottom() + gap, r.w, r.h - half.h - gap),
                    Side::Bottom => Rect::new(r.x, r.y, r.w, r.h - half.h - gap),
                };
                t.set_rect(rest);
                if let Some(h) = self.get_mut(held) {
                    h.rect.w = half.w;
                    h.rect.h = half.h;
                    h.tx = half.x;
                    h.ty = half.y;
                }
            }
        }
    }

    /// A tab takes another place in its bar; the one in front stays in front.
    pub fn move_tab(&mut self, pid: u64, from: usize, to: usize) {
        let Some(p) = self.get_mut(pid) else { return };
        if from == to || from >= p.tabs.len() || to >= p.tabs.len() { return; }
        let front = p.tab().id;
        let t = p.tabs.remove(from);
        p.tabs.insert(to, t);
        p.active = p.tabs.iter().position(|t| t.id == front).unwrap_or(0);
    }

    /// A tab pulled out becomes a panel of its own under the pointer. Its new panel's id.
    pub fn tear_out(&mut self, pid: u64, tab: usize, x: f64, y: f64) -> Option<u64> {
        let new = self.new_pid();
        let p = self.get_mut(pid)?;
        if p.tabs.len() < 2 || tab >= p.tabs.len() { return None; }
        let t = p.tabs.remove(tab);
        if tab < p.active { p.active -= 1; }
        p.active = p.active.min(p.tabs.len() - 1);
        // Held by its dot, the middle of its title bar: the dot goes onto the targets, so every one is in the pointer's reach.
        let r = Rect::new(x - p.rect.w / 2.0, y - title() / 2.0, p.rect.w, p.rect.h);
        self.panels.push(Panel::new(new, t, r));
        Some(new)
    }

    /// Takes a closed app out. Its panel goes with its last tab.
    pub fn remove_tab(&mut self, id: u64) -> bool {
        let Some(i) = self.panels.iter().position(|p| p.tabs.iter().any(|t| t.id == id)) else { return false };
        let p = &mut self.panels[i];
        // The tab in front stays in front when one before it goes: another would take its place, and the keys with it.
        if p.tabs.iter().position(|t| t.id == id).is_some_and(|j| j < p.active) { p.active -= 1; }
        p.tabs.retain(|t| t.id != id);
        if p.tabs.is_empty() { self.panels.remove(i); } else { p.active = p.active.min(p.tabs.len() - 1); }
        true
    }

    /// All panels back to the first layout: tabs of one place in one panel, the rest each on its own. A dialog stays.
    pub fn reset_places(&mut self, slot: impl Fn(&Tab) -> Option<String>, in_front: impl Fn(&str) -> bool) {
        let old = std::mem::take(&mut self.panels);
        let (dialogs, normal): (Vec<Panel>, Vec<Panel>) = old.into_iter().partition(|p| p.transient);
        for tab in normal.into_iter().flat_map(|p| p.tabs) {
            let place = slot(&tab);
            let same = place.as_ref().and_then(|s| self.panels.iter().position(|p| p.tabs.iter().any(|t| slot(t).as_ref() == Some(s))));
            match same {
                Some(i) => {
                    let p = &mut self.panels[i];
                    p.tabs.push(tab);
                    if in_front(&p.tabs.last().unwrap().key) { p.active = p.tabs.len() - 1; }
                }
                None => {
                    let rect = place.as_deref().and_then(|s| self.first_place(s)).unwrap_or_else(|| self.free_place());
                    let pid = self.new_pid();
                    self.panels.push(Panel::new(pid, tab, rect));
                }
            }
        }
        self.panels.extend(dialogs);
    }

    /// Moves a tab into another panel, as its last tab. Its old panel goes with its last tab.
    pub fn move_tab_to(&mut self, id: u64, pid: u64) -> bool {
        let Some(t) = self.panels.iter().filter(|p| p.pid != pid).find_map(|p| p.tabs.iter().find(|t| t.id == id).cloned()) else { return false };
        if self.get(pid).is_none() { return false; }
        self.remove_tab(id);
        self.get_mut(pid).unwrap().tabs.push(t);
        true
    }

    /// Lines that must always show: shared borders, in the middle of the gap, then edges on the
    /// walls, in the middle of the margin.
    pub fn joints(&self) -> (Vec<Line>, Vec<Line>) {
        let (mut shared, mut walls) = (Vec::new(), Vec::new());
        let Metrics { outer, gap, .. } = self.m;
        for (i, a) in self.panels.iter().enumerate() {
            let r = a.rect;
            for b in &self.panels[i + 1..] {
                let q = b.rect;
                let (y0, y1) = (r.y.max(q.y), r.bottom().min(q.bottom()));
                let (x0, x1) = (r.x.max(q.x), r.right().min(q.right()));
                if y1 - y0 > 0.0 {
                    for (left, right) in [(r.right(), q.x), (q.right(), r.x)] {
                        if (right - left - gap).abs() <= TOUCH { let m = (left + right) / 2.0; shared.push(Line { x0: m, y0, x1: m, y1 }); }
                    }
                }
                if x1 - x0 > 0.0 {
                    for (top, bottom) in [(r.bottom(), q.y), (q.bottom(), r.y)] {
                        if (bottom - top - gap).abs() <= TOUCH { let m = (top + bottom) / 2.0; shared.push(Line { x0, y0: m, x1, y1: m }); }
                    }
                }
            }
            let mid = outer / 2.0;
            if (r.x - outer).abs() <= TOUCH { walls.push(Line { x0: mid, y0: r.y, x1: mid, y1: r.bottom() }); }
            if (r.y - outer).abs() <= TOUCH { walls.push(Line { x0: r.x, y0: mid, x1: r.right(), y1: mid }); }
            if (r.right() - (self.w - outer)).abs() <= TOUCH { walls.push(Line { x0: self.w - mid, y0: r.y, x1: self.w - mid, y1: r.bottom() }); }
            if (r.bottom() - (self.h - outer)).abs() <= TOUCH { walls.push(Line { x0: r.x, y0: self.h - mid, x1: r.right(), y1: self.h - mid }); }
        }
        (shared, walls)
    }

    fn holds(&self) -> Holds {
        let Metrics { outer, gap, .. } = self.m;
        let mut h = Holds { vertical: Vec::new(), horizontal: Vec::new(), walls: Vec::new() };
        for (i, a) in self.panels.iter().enumerate() {
            let r = a.rect;
            for (j, b) in self.panels.iter().enumerate() {
                let q = b.rect;
                if i == j { continue; }
                if r.bottom().min(q.bottom()) - r.y.max(q.y) > 0.0 && (q.x - r.right() - gap).abs() <= TOUCH { h.vertical.push((i, j)); }
                if r.right().min(q.right()) - r.x.max(q.x) > 0.0 && (q.y - r.bottom() - gap).abs() <= TOUCH { h.horizontal.push((i, j)); }
            }
            if (r.x - outer).abs() <= TOUCH { h.walls.push((i, Side::Left)); }
            if (r.y - outer).abs() <= TOUCH { h.walls.push((i, Side::Top)); }
            if (r.right() - (self.w - outer)).abs() <= TOUCH { h.walls.push((i, Side::Right)); }
            if (r.bottom() - (self.h - outer)).abs() <= TOUCH { h.walls.push((i, Side::Bottom)); }
        }
        h
    }

    /// Puts panels back on what they held on to, with the present margin and gap.
    fn apply_holds(&mut self, h: &Holds) {
        let Metrics { outer, gap, .. } = self.m;
        let (w, ht) = (self.w, self.h);
        let mut rects: Vec<(f64, f64, f64, f64)> = self.panels.iter().map(|p| (p.rect.x, p.rect.y, p.rect.right(), p.rect.bottom())).collect();
        for (i, side) in &h.walls {
            match side {
                Side::Left => rects[*i].0 = outer,
                Side::Top => rects[*i].1 = outer,
                Side::Right => rects[*i].2 = w - outer,
                Side::Bottom => rects[*i].3 = ht - outer,
            }
        }
        for (a, b) in &h.vertical {
            let m = (rects[*a].2 + rects[*b].0) / 2.0;
            rects[*a].2 = m - gap / 2.0;
            rects[*b].0 = m + gap / 2.0;
        }
        for (a, b) in &h.horizontal {
            let m = (rects[*a].3 + rects[*b].1) / 2.0;
            rects[*a].3 = m - gap / 2.0;
            rects[*b].1 = m + gap / 2.0;
        }
        for (p, r) in self.panels.iter_mut().zip(rects) {
            if p.transient { continue; }
            p.set_rect(Rect::new(r.0, r.1, (r.2 - r.0).max(MIN_W), (r.3 - r.1).max(MIN_H)));
        }
    }

    /// A theme with other margins: panels keep what they held on to.
    pub fn set_metrics(&mut self, m: Metrics) {
        let holds = self.holds();
        self.m = m;
        self.apply_holds(&holds);
    }

    /// The window changed size: everything keeps its share, and walls and shared borders stay.
    pub fn rescale(&mut self, w: f64, h: f64) {
        if self.w <= 0.0 || self.h <= 0.0 || w <= 0.0 || h <= 0.0 { self.w = w; self.h = h; return; }
        let holds = self.holds();
        let (sx, sy) = (w / self.w, h / self.h);
        for p in self.panels.iter_mut().filter(|p| !p.transient) {
            let r = p.rect;
            p.set_rect(Rect::new(r.x * sx, r.y * sy, (r.w * sx).max(MIN_W), (r.h * sy).max(MIN_H)));
        }
        self.w = w;
        self.h = h;
        self.apply_holds(&holds);
    }

    /// A panel's title bar must stay where it can be picked up.
    pub fn keep_reachable(&mut self, pid: u64) {
        let (w, h) = (self.w, self.h);
        if let Some(p) = self.get_mut(pid) {
            p.tx = p.tx.clamp(40.0 - p.rect.w, (w - 40.0).max(40.0 - p.rect.w));
            p.ty = p.ty.clamp(0.0, (h - title()).max(0.0));
        }
    }

    /// Where a product panel goes the first time: left 28% map above sessions above input, middle 36% the view group
    /// (the browser too, so a sign-in page opens where the eye already is), right the conversation above the answer.
    pub fn first_place(&self, slot: &str) -> Option<Rect> {
        let Metrics { outer, gap, .. } = self.m;
        let (w, h) = (self.w - 2.0 * outer, self.h - 2.0 * outer);
        let left = (w * 0.28).round();
        let middle = (w * 0.36).round();
        let right = w - left - middle - 2.0 * gap;
        let (x0, x1, x2) = (outer, outer + left + gap, outer + left + gap + middle + gap);
        let input_h = (h * 0.17).round();
        let map_h = ((h - input_h - 2.0 * gap) * 0.64).round();
        let conversation = ((h - gap) * 0.40).round();
        Some(match slot {
            "map" => Rect::new(x0, outer, left, map_h),
            "sessions" => Rect::new(x0, outer + map_h + gap, left, h - input_h - map_h - 2.0 * gap),
            "input" => Rect::new(x0, outer + h - input_h, left, input_h),
            "view" => Rect::new(x1, outer, middle, h),
            "term" => Rect::new(x2, outer, right, conversation),
            "answer" => Rect::new(x2, outer + conversation + gap, right, h - conversation - gap),
            _ => return None,
        })
    }

    /// Where a panel opens when the layout does not know it.
    pub fn free_place(&self) -> Rect {
        let n = self.panels.iter().filter(|p| !p.transient).count() as f64 % 8.0;
        let (w, h) = ((self.w * 0.55).max(MIN_W), (self.h * 0.65).max(MIN_H));
        let at = self.m.outer.max(20.0) + 30.0 * n;
        Rect::new(at, at, w, h)
    }

    pub fn to_saved(&self, window: (i32, i32)) -> SavedLayout {
        let panels = self.panels.iter().filter(|p| !p.transient).map(|p| {
            // A panel still gliding is saved where it is going.
            SavedPanel {
                x: p.tx / self.w, y: p.ty / self.h, w: p.rect.w / self.w, h: p.rect.h / self.h,
                active: p.tab().key.clone(), tabs: p.tabs.iter().map(|t| t.key.clone()).collect(),
            }
        }).collect();
        SavedLayout { format: LAYOUT_FORMAT, window: Some(window), panels }
    }

    /// Puts a new app where the saved layout had it. False: the layout does not know this key.
    pub fn place_saved(&mut self, saved: &SavedLayout, tab: Tab) -> Result<u64, Tab> {
        let Some(at) = saved.panels.iter().position(|s| s.tabs.contains(&tab.key)) else { return Err(tab) };
        let s = &saved.panels[at];
        if let Some(existing) = self.panels.iter_mut().find(|p| p.saved_at == Some(at)) {
            let order = |k: &String| s.tabs.iter().position(|t| t == k).unwrap_or(usize::MAX);
            // Before the first tab saved after it; the others stay in the order the person gave them.
            let at = existing.tabs.iter().position(|t| order(&t.key) > order(&tab.key)).unwrap_or(existing.tabs.len());
            existing.tabs.insert(at, tab);
            existing.active = existing.tabs.iter().position(|t| t.key == s.active).unwrap_or(0);
            return Ok(existing.pid);
        }
        let pid = self.new_pid();
        let rect = Rect::new(s.x * self.w, s.y * self.h, (s.w * self.w).max(MIN_W), (s.h * self.h).max(MIN_H));
        let mut p = Panel::new(pid, tab, rect);
        p.saved_at = Some(at);
        let before = self.panels.iter().position(|o| o.saved_at.is_some_and(|i| i > at)).unwrap_or(self.panels.len());
        self.panels.insert(before, p);
        Ok(pid)
    }
}

/// `layout.json` in the data directory. Sizes are shares of the surface.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct SavedLayout {
    pub format: u32,
    /// The window's own size last time.
    #[serde(default)]
    pub window: Option<(i32, i32)>,
    #[serde(default)]
    pub panels: Vec<SavedPanel>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SavedPanel { pub x: f64, pub y: f64, pub w: f64, pub h: f64, pub active: String, pub tabs: Vec<String> }

impl SavedLayout {
    /// With no panel of the app `base` open now, its place from `before` stays: a conversation's panel closed when the
    /// conversation ended, the next conversation (after a restart too) opens where it was, not in its first place. The
    /// place goes under `base#1`, the name the next one opens with (the lowest number free).
    pub fn keep_place_of(&mut self, before: &SavedLayout, base: &str) {
        let prefix = format!("{base}#");
        let of = |p: &SavedPanel| p.tabs.iter().any(|t| t.starts_with(&prefix));
        if !self.panels.iter().any(of) {
            let Some(mut p) = before.panels.iter().find(|p| of(p)).cloned() else { return };
            p.tabs.retain(|t| t.starts_with(&prefix));
            p.active = p.tabs[0].clone();
            self.panels.push(p);
        }
        let first = format!("{base}#1");
        if self.panels.iter().any(|p| p.tabs.contains(&first)) { return; }
        if let Some(p) = self.panels.iter_mut().find(|p| of(p)) && let Some(i) = p.tabs.iter().position(|t| t.starts_with(&prefix)) {
            if p.active == p.tabs[i] { p.active = first.clone(); }
            p.tabs[i] = first;
        }
    }

    /// The place of the app `base` in `now` replaces the one kept here, so one opened later in this run goes there too.
    /// Panels are not removed (open panels point into this list by position): the old entry only loses the app's tabs.
    pub fn take_place_of(&mut self, now: &SavedLayout, base: &str) {
        let (prefix, first) = (format!("{base}#"), format!("{base}#1"));
        let Some(p) = now.panels.iter().find(|p| p.tabs.iter().any(|t| t.starts_with(&prefix))) else { return };
        // Kept already by an earlier save: only its place changes, so the list does not grow with each save.
        if let Some(o) = self.panels.iter_mut().find(|o| o.tabs == [first.clone()]) { (o.x, o.y, o.w, o.h) = (p.x, p.y, p.w, p.h); return; }
        for o in &mut self.panels { o.tabs.retain(|t| !t.starts_with(&prefix)); }
        self.panels.push(SavedPanel { x: p.x, y: p.y, w: p.w, h: p.h, active: first.clone(), tabs: vec![first] });
    }

    /// A file that cannot be read is an empty layout, never a failure. Unknown fields are ignored.
    pub fn parse(text: &str) -> Option<Self> {
        let mut l: Self = serde_json::from_str(text).ok()?;
        // Up to 0.3.1 the notifications panel was called alerts.
        for p in &mut l.panels {
            for k in p.tabs.iter_mut().chain(std::iter::once(&mut p.active)) {
                if let Some(rest) = k.strip_prefix("dev.whaybench.alerts#") { *k = format!("dev.whaybench.notify#{rest}"); }
            }
        }
        l.merge_stacked();
        Some(l)
    }

    /// Panels saved on top of each other, nearly the same rectangle, cannot be told apart on the screen: the lower
    /// one is lost behind the upper. They come back as tabs of one panel, the upper one in front.
    fn merge_stacked(&mut self) {
        let mut i = 0;
        while i < self.panels.len() {
            let same = |a: &SavedPanel, b: &SavedPanel| {
                let w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
                let h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
                let both = w.max(0.0) * h.max(0.0);
                let either = a.w * a.h + b.w * b.h - both;
                either > 0.0 && both / either >= 0.9
            };
            if let Some(j) = (i + 1..self.panels.len()).find(|j| same(&self.panels[i], &self.panels[*j])) {
                let lower = self.panels.remove(i);
                let upper = &mut self.panels[j - 1];
                upper.tabs.extend(lower.tabs);
            } else {
                i += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_tab_dragged_along_its_bar_changes_places() {
        let rects = [(0.0, 60.0), (64.0, 100.0), (168.0, 40.0)].map(|(x, w)| Rect::new(x, 3.0, w, 24.0));
        // (the tab, where it is dragged to) -> its new place
        let cases = [((0, 10.0), 0), ((0, 53.0), 0), ((0, 55.0), 1), ((0, 150.0), 2), ((0, 900.0), 2), ((2, 130.0), 2), ((2, 100.0), 1), ((2, -50.0), 0), ((1, 30.0), 1), ((1, 29.0), 0), ((9, 5.0), 9)];
        for ((i, left), to) in cases { assert_eq!(tab_slot(&rects, i, left), to, "tab {i} at {left}"); }
        assert_eq!((tab_left(&rects, 0, 900.0), tab_left(&rects, 2, -50.0)), (148.0, 0.0), "not past the ends");
        // A narrow bar, its last tab cut short: dragged one way, a tab never goes back, and reaches the end.
        let narrow = |_| [(0.0, 60.0), (64.0, 60.0), (128.0, 42.0)].map(|(x, w)| Rect::new(x, 3.0, w, 24.0)).to_vec();
        for (start, step) in [(0, 1.0), (1, 1.0), (2, -1.0), (1, -1.0)] {
            let mut at = start;
            for n in 0..300 {
                let to = tab_place(at, narrow(at)[start].x + step * n as f64, narrow);
                assert!(if step > 0.0 { to >= at } else { to <= at }, "tab {start} at {n} px: {at} -> {to}");
                at = to;
            }
            assert_eq!(at, if step > 0.0 { 2 } else { 0 });
        }
        let mut s = Surface::new(1000.0, 600.0);
        let tab = |id| Tab { id, key: format!("a#{id}"), name: String::new() };
        s.panels.push(Panel::new(7, tab(1), Rect::new(0.0, 0.0, 400.0, 300.0)));
        s.panels[0].tabs.extend([tab(2), tab(3)]);
        s.panels[0].active = 1;
        s.move_tab(7, 0, 2);
        assert_eq!(s.panels[0].tabs.iter().map(|t| t.id).collect::<Vec<_>>(), [2, 3, 1]);
        assert_eq!(s.panels[0].tab().id, 2, "the one in front stays in front");
    }
    fn tab(id: u64) -> Tab { Tab { id, key: format!("app#{id}"), name: format!("app{id}") } }
    fn surface(rects: &[Rect]) -> Surface {
        let mut s = Surface::new(1500.0, 900.0);
        for (i, r) in rects.iter().enumerate() {
            let pid = s.new_pid();
            s.panels.push(Panel::new(pid, tab(i as u64 + 1), *r));
        }
        s
    }

    #[test]
    fn the_chosen_panel_is_in_front_even_under_a_free_one() {
        // The left panel is held by the wall; the other one is free and stays on top.
        let mut s = surface(&[Rect::new(0.0, 0.0, 400.0, 400.0), Rect::new(600.0, 300.0, 300.0, 200.0)]);
        let (held, free) = (s.panels[0].pid, s.panels[1].pid);
        s.raise(free);
        s.raise(held);
        assert_eq!(s.panels.last().map(|p| p.pid), Some(free), "the free panel stays on top");
        assert_eq!(s.front(), Some(held), "but the one chosen last is in front");
        assert_eq!(s.by_choice().map(|p| p.pid).collect::<Vec<_>>(), [held, free]);
        s.panels.retain(|p| p.pid != held);
        assert_eq!(s.front(), Some(free), "a closed panel is passed over");
    }

    #[test]
    fn a_lifted_panel_covers_the_others_and_is_not_the_chosen_one() {
        let mut s = surface(&[Rect::new(300.0, 300.0, 300.0, 200.0), Rect::new(350.0, 320.0, 300.0, 200.0)]);
        let (under, over) = (s.panels[0].pid, s.panels[1].pid);
        s.raise(over);
        s.lift(under);
        assert_eq!(s.panels.last().map(|p| p.pid), Some(under));
        assert_eq!(s.front(), Some(over));
    }

    #[test]
    fn a_layout_from_before_finds_the_notifications_panel_by_its_old_name() {
        let l = SavedLayout::parse(r#"{"format":1,"panels":[{"x":0,"y":0,"w":0.5,"h":0.5,"active":"dev.whaybench.alerts#1","tabs":["dev.whaybench.alerts#1","dev.whaybench.view#1"]}]}"#).unwrap();
        assert_eq!(l.panels[0].tabs, ["dev.whaybench.notify#1", "dev.whaybench.view#1"]);
        assert_eq!(l.panels[0].active, "dev.whaybench.notify#1");
    }
    #[test]
    fn a_floating_panel_stays_on_top_when_a_panel_under_it_is_raised() {
        // Two panels side by side on the walls, and one floating over both, as the input panel lies.
        let mut s = surface(&[Rect::new(0.0, 0.0, 700.0, 900.0), Rect::new(708.0, 0.0, 792.0, 900.0), Rect::new(500.0, 300.0, 400.0, 100.0)]);
        let (right, floating) = (s.panels[1].pid, s.panels[2].pid);
        s.raise(right);
        assert_eq!(s.panels.last().map(|p| p.pid), Some(floating), "a panel opening at start is raised; the floating one stays above");
        assert_eq!(s.free(), vec![floating]);
    }
    #[test]
    fn a_closed_conversation_panel_keeps_its_place() {
        let panel = |tabs: &[&str], x: f64| SavedPanel { x, y: 0.0, w: 0.3, h: 0.5, active: tabs[0].into(), tabs: tabs.iter().map(|t| t.to_string()).collect() };
        let before = SavedLayout { panels: vec![panel(&["a#1"], 0.0), panel(&["whaybench-term#2", "b#1"], 0.4)], ..SavedLayout::default() };
        let mut now = SavedLayout { panels: vec![panel(&["a#1"], 0.0), panel(&["b#1"], 0.7)], ..SavedLayout::default() };
        now.keep_place_of(&before, "whaybench-term");
        assert_eq!(now.panels.len(), 3);
        assert_eq!((now.panels[2].x, now.panels[2].tabs.clone()), (0.4, vec!["whaybench-term#1".to_string()]), "its place, without the others, under #1");
        // Open now: the place it has now is kept, under #1 too.
        let mut open = SavedLayout { panels: vec![panel(&["whaybench-term#2"], 0.9)], ..SavedLayout::default() };
        open.keep_place_of(&before, "whaybench-term");
        assert_eq!((open.panels.len(), open.panels[0].x, open.panels[0].active.as_str()), (1, 0.9, "whaybench-term#1"));
        // Kept for later in the run: the old entry loses the tab, the new place comes last.
        let mut start = SavedLayout { panels: vec![panel(&["whaybench-term#1", "c#1"], 0.1), panel(&["a#1"], 0.0)], ..SavedLayout::default() };
        start.take_place_of(&open, "whaybench-term");
        assert_eq!(start.panels.len(), 3, "no entry removed");
        assert_eq!(start.panels[0].tabs, vec!["c#1".to_string()]);
        assert_eq!((start.panels[2].x, start.panels[2].tabs.clone()), (0.9, vec!["whaybench-term#1".to_string()]));
        // Saved again from somewhere else: the same entry moves, none is added.
        let moved = SavedLayout { panels: vec![panel(&["whaybench-term#1"], 0.5)], ..SavedLayout::default() };
        start.take_place_of(&moved, "whaybench-term");
        assert_eq!((start.panels.len(), start.panels[2].x), (3, 0.5));
    }
    #[test]
    fn a_dialog_stays_above_the_input_and_an_input_behind_another_tab_does_not() {
        let mut s = surface(&[Rect::new(0.0, 600.0, 700.0, 300.0), Rect::new(300.0, 500.0, 400.0, 300.0)]);
        s.panels[0].tabs[0].key = "dev.whaybench.input#1".into();
        s.panels[1].transient = true;
        let (input, dialog) = (s.panels[0].pid, s.panels[1].pid);
        s.raise(input);
        assert_eq!(s.panels.last().map(|p| p.pid), Some(dialog), "a dialog is above the input");
        // The input behind another tab of its panel: it no longer stays on top.
        let mut s = surface(&[Rect::new(0.0, 600.0, 700.0, 300.0), Rect::new(300.0, 500.0, 400.0, 300.0)]);
        s.panels[0].tabs[0].key = "dev.whaybench.input#1".into();
        s.panels[0].tabs.push(Tab { id: 99, key: "dev.whaybench.answer#1".into(), name: "a".into() });
        s.panels[0].active = 1;
        let free = s.panels[1].pid;
        s.raise(free);
        assert_eq!(s.panels.last().map(|p| p.pid), Some(free));
    }
    #[test]
    fn the_input_panel_stays_above_a_free_panel_over_it() {
        // The input panel lies in the layout on the left wall; a free panel is dropped over it and raised.
        let mut s = surface(&[Rect::new(0.0, 600.0, 700.0, 300.0), Rect::new(708.0, 0.0, 792.0, 900.0), Rect::new(300.0, 500.0, 400.0, 300.0)]);
        s.panels[0].tabs[0].key = "dev.whaybench.input#1".into();
        let (input, free) = (s.panels[0].pid, s.panels[2].pid);
        s.raise(free);
        assert_eq!(s.panels.last().map(|p| p.pid), Some(input), "the input stays on top");
        assert!(s.free().contains(&input), "and is drawn over the joint lines with the free panels");
    }
    #[test]
    fn a_panel_over_others_floats_even_when_an_edge_touches() {
        // Two panels side by side, and one over both whose left edge sits on the wall.
        let s = surface(&[Rect::new(0.0, 0.0, 700.0, 900.0), Rect::new(708.0, 0.0, 792.0, 900.0), Rect::new(0.0, 600.0, 1000.0, 100.0)]);
        assert!(s.held()(2), "its left edge holds on to the wall");
        assert_eq!(s.free(), vec![s.panels[2].pid], "the one on top floats; the two below stay in the layout");
    }

    #[test]
    fn a_panel_holding_on_to_nothing_stays_above_and_settings_above_all() {
        // A free panel first, then one on the left wall; a settings window under both.
        let mut s = surface(&[Rect::new(600.0, 300.0, 300.0, 200.0), Rect::new(0.0, 0.0, 400.0, 400.0), Rect::new(700.0, 100.0, 200.0, 150.0)]);
        s.panels[2].modal = true;
        s.panels[2].transient = true;
        s.panels.swap(0, 2);
        s.keep_order();
        let order: Vec<u64> = s.panels.iter().map(|p| p.tabs[0].id).collect();
        assert_eq!(order, [2, 1, 3], "held, then free, then the settings window");
        s.raise(s.panels[0].pid);
        assert_eq!(s.panels.iter().map(|p| p.tabs[0].id).collect::<Vec<_>>(), [2, 1, 3], "raising a held panel keeps it under the free one");
    }
    #[test]
    fn a_dialog_resized_by_the_person_keeps_its_size_and_moves_no_neighbour() {
        // A panel, and a dialog over it whose left edge touches the panel's right edge.
        let mut s = surface(&[Rect::new(0.0, 0.0, 700.0, 900.0), Rect::new(708.0, 100.0, 300.0, 200.0)]);
        (s.panels[1].transient, s.panels[1].fitted) = (true, true);
        let pid = s.panels[1].pid;
        let edges = s.edges_at(1007.0, 150.0).map(|(p, e)| (p, e.right)).unwrap();
        assert_eq!(edges, (pid, true), "a dialog's edge can be taken");
        assert!(s.partners(pid, Edges { left: true, ..Default::default() }).is_empty(), "nothing moves with a dialog");
        s.resize(pid, Edges { right: true, ..Default::default() }, &[], 1200.0, 150.0);
        assert!(!s.panels[1].fitted && s.panels[1].rect.w > 300.0, "its size is the person's now");
        assert_eq!(s.panels[0].rect.w, 700.0);
    }
    /// The targets' diameter in the tests, the theme's default.
    const RING: f64 = 48.0;

    /// Panel 1 held by its dot, its pointer on `target`'s circle for `how`.
    fn aim(s: &Surface, target: u64, how: How) -> Option<Zone> {
        let (_, x, y) = targets(s.get(target)?.rect, RING, s.m.gap).into_iter().find(|(h, _, _)| *h == how)?;
        s.drop_zone(1, x, y, RING)
    }

    #[test]
    fn motion_is_by_time_and_stops_on_target() {
        let mut one = surface(&[Rect::new(0.0, 0.0, 200.0, 200.0)]);
        let mut two = surface(&[Rect::new(0.0, 0.0, 200.0, 200.0)]);
        one.panels[0].tx = 100.0;
        two.panels[0].tx = 100.0;
        one.step(33.334);
        two.step(16.667);
        two.step(16.667);
        assert!((one.panels[0].rect.x - two.panels[0].rect.x).abs() < 1e-9, "one long frame equals two short ones");
        assert!((two.panels[0].rect.x - (100.0 * (1.0 - 0.91f64.powi(2)))).abs() < 1e-9);
        for _ in 0..500 { one.step(16.667); }
        assert_eq!(one.panels[0].rect.x, 100.0);
        assert!(!one.step(16.667));
    }

    #[test]
    fn magnet_takes_12px_and_lets_go_beyond() {
        let s = surface(&[Rect::new(100.0, 100.0, 200.0, 200.0), Rect::new(400.0, 100.0, 200.0, 200.0)]);
        let (x, _, g) = s.snapped(1, 195.0, 500.0);
        assert_eq!(x, 200.0, "right edge sticks to the other panel's left");
        assert!(g.contains(&Guide::X(400.0)));
        assert_eq!(s.snapped(1, 187.0, 500.0).0, 187.0, "13px away stays free");
        assert_eq!(s.snapped(1, 8.0, 8.0).0, 0.0, "the wall");
        assert_eq!(s.snapped(1, 8.0, 8.0).1, 0.0);
    }

    #[test]
    fn the_middle_circle_makes_a_tab_an_edge_one_gives_way_and_between_them_nothing() {
        let s = surface(&[Rect::new(600.0, 0.0, 300.0, 300.0), Rect::new(0.0, 0.0, 400.0, 400.0)]);
        let z = aim(&s, 2, How::Tab).unwrap();
        assert_eq!((z.how, z.target), (How::Tab, 2));
        for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] { assert_eq!(aim(&s, 2, How::Side(side)).unwrap().how, How::Side(side)); }
        let (_, cx, cy) = targets(s.get(2).unwrap().rect, RING, s.m.gap)[0];
        assert_eq!(s.drop_zone(1, cx - 80.0, cy, RING), None, "between two circles the panel only moves");
        assert_eq!(s.drop_zone(1, cx + RING / 2.0 - 1.0, cy, RING).unwrap().how, How::Tab, "anywhere in the circle");
        assert_eq!(s.drop_zone(1, 1000.0, 800.0, RING), None, "empty surface");
        assert_eq!(s.drop_zone(2, 750.0, 150.0 + 14.0, RING).map(|z| z.target), Some(1), "the held one is not a target");
    }

    #[test]
    fn dropping_in_the_middle_makes_tabs_with_the_dropped_one_in_front() {
        let mut s = surface(&[Rect::new(600.0, 0.0, 300.0, 300.0), Rect::new(0.0, 0.0, 400.0, 400.0)]);
        let z = aim(&s, 2, How::Tab).unwrap();
        s.apply_drop(1, z);
        assert_eq!(s.panels.len(), 1);
        let p = &s.panels[0];
        assert_eq!(p.rect, Rect::new(0.0, 0.0, 400.0, 400.0));
        assert_eq!(p.tabs.iter().map(|t| t.id).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(p.tab().id, 1);
    }

    #[test]
    fn giving_way_takes_two_circles_deep_at_least_the_minimum_at_most_half() {
        // Two 48px circles are 96px: less than the minimum width, so the minimum; whatever the dropped one's size.
        let mut s = surface(&[Rect::new(900.0, 0.0, 600.0, 300.0), Rect::new(0.0, 0.0, 800.0, 400.0)]);
        let z = aim(&s, 2, How::Side(Side::Right)).unwrap();
        assert_eq!(z.preview, Rect::new(680.0, 0.0, 120.0, 400.0));
        let (_, rx, _) = targets(s.get(2).unwrap().rect, RING, s.m.gap)[2];
        assert_eq!(rx, 740.0, "the circle in the middle of what the drop takes");
        s.apply_drop(1, z);
        assert_eq!(s.get(2).unwrap().rect, Rect::new(0.0, 0.0, 680.0, 400.0));
        let h = s.get(1).unwrap();
        assert_eq!((h.rect.w, h.rect.h, h.tx, h.ty), (120.0, 400.0, 680.0, 0.0));

        let narrow = surface(&[Rect::new(900.0, 0.0, 600.0, 300.0), Rect::new(0.0, 0.0, 200.0, 400.0)]);
        assert_eq!(aim(&narrow, 2, How::Side(Side::Left)).unwrap().preview.w, 100.0, "never more than half");
        let tall = surface(&[Rect::new(900.0, 0.0, 600.0, 300.0), Rect::new(0.0, 0.0, 800.0, 400.0)]);
        assert_eq!(aim(&tall, 2, How::Side(Side::Top)).unwrap().preview.h, 96.0, "two circles deep when that is more than the minimum");
    }

    #[test]
    fn shared_border_moves_both_and_respects_the_minimum() {
        let mut s = surface(&[Rect::new(0.0, 0.0, 300.0, 400.0), Rect::new(301.0, 0.0, 300.0, 400.0), Rect::new(700.0, 0.0, 100.0, 100.0)]);
        let (pid, e) = s.edges_at(297.0, 200.0).unwrap();
        assert_eq!(pid, 1);
        assert!(e.right && !e.left);
        let partners = s.partners(pid, e);
        assert_eq!(partners, [(2, Side::Left)]);
        s.resize(pid, e, &partners, 350.0, 200.0);
        assert_eq!(s.get(1).unwrap().rect.w, 350.0);
        let two = s.get(2).unwrap().rect;
        assert_eq!((two.x, two.right()), (350.0, 601.0));
        s.resize(pid, e, &partners, 900.0, 200.0);
        assert_eq!(s.get(2).unwrap().rect.w, MIN_W);
        s.resize(pid, e, &partners, 5.0, 200.0);
        assert_eq!(s.get(1).unwrap().rect.w, MIN_W);
    }

    #[test]
    fn inside_the_band_only_and_only_the_top_panel() {
        let s = surface(&[Rect::new(0.0, 0.0, 300.0, 300.0), Rect::new(100.0, 100.0, 300.0, 300.0)]);
        assert_eq!(s.edges_at(150.0, 150.0), None, "inside the top panel, away from its edges");
        assert_eq!(s.edges_at(103.0, 200.0).map(|e| e.0), Some(2));
        assert_eq!(s.edges_at(50.0, 50.0), None);
        assert_eq!(s.edges_at(1000.0, 800.0), None);
    }

    #[test]
    fn joints_show_shared_borders_and_walls() {
        let s = surface(&[Rect::new(0.0, 0.0, 300.0, 400.0), Rect::new(301.0, 100.0, 300.0, 400.0)]);
        let (shared, walls) = s.joints();
        assert_eq!(shared.len(), 1);
        assert_eq!((shared[0].y0, shared[0].y1), (100.0, 400.0));
        assert_eq!(walls.len(), 2, "first panel's left and top");
    }

    #[test]
    fn a_tab_pulled_out_is_a_panel_and_a_single_tab_cannot_be() {
        let mut s = surface(&[Rect::new(600.0, 0.0, 300.0, 300.0), Rect::new(0.0, 0.0, 400.0, 400.0)]);
        let z = aim(&s, 2, How::Tab).unwrap();
        s.apply_drop(1, z);
        let new = s.tear_out(2, 0, 500.0, 500.0).unwrap();
        assert_eq!(s.panels.len(), 2);
        assert_eq!(s.get(new).unwrap().tab().id, 1);
        assert_eq!(s.get(2).unwrap().tabs.len(), 1);
        assert_eq!(s.tear_out(2, 0, 1.0, 1.0), None);
    }

    #[test]
    fn closing_the_last_tab_closes_the_panel() {
        let mut s = surface(&[Rect::new(600.0, 0.0, 300.0, 300.0), Rect::new(0.0, 0.0, 400.0, 400.0)]);
        let z = aim(&s, 2, How::Tab).unwrap();
        s.apply_drop(1, z);
        assert!(s.remove_tab(1));
        assert_eq!(s.panels.len(), 1);
        assert!(s.remove_tab(2));
        assert!(s.panels.is_empty());
        assert!(!s.remove_tab(2));
    }

    #[test]
    fn window_resize_keeps_walls_and_borders() {
        let mut s = surface(&[Rect::new(0.0, 0.0, 750.0, 900.0), Rect::new(750.0, 0.0, 750.0, 900.0)]);
        s.rescale(1000.0, 600.0);
        assert_eq!(s.panels[0].rect, Rect::new(0.0, 0.0, 500.0, 600.0));
        assert_eq!(s.panels[1].rect, Rect::new(500.0, 0.0, 500.0, 600.0));
        assert_eq!(s.joints().0.len(), 1);
    }

    fn roomy(rects: &[Rect]) -> Surface {
        let mut s = surface(rects);
        s.m = Metrics { outer: 14.0, gap: 10.0, pad: 5.0 };
        s
    }

    #[test]
    fn with_a_gap_panels_rest_apart_and_still_count_as_together() {
        let s = roomy(&[Rect::new(14.0, 14.0, 300.0, 400.0), Rect::new(500.0, 14.0, 300.0, 400.0)]);
        assert_eq!(s.snapped(2, 330.0, 100.0).0, 324.0, "beside the other panel, leaving the gap");
        assert_eq!(s.snapped(1, 8.0, 8.0).0, 14.0, "on the wall's margin");
        let t = roomy(&[Rect::new(14.0, 14.0, 300.0, 400.0), Rect::new(324.0, 14.0, 300.0, 400.0)]);
        let (shared, walls) = t.joints();
        assert_eq!(shared.len(), 1);
        assert_eq!(shared[0].x0, 319.0, "in the middle of the gap");
        assert!(walls.iter().any(|l| l.x0 == 7.0), "in the middle of the margin");
        assert_eq!(t.partners(1, Edges { right: true, ..Default::default() }), [(2, Side::Left)]);
    }

    #[test]
    fn a_shared_border_keeps_the_gap() {
        let mut s = roomy(&[Rect::new(14.0, 14.0, 300.0, 400.0), Rect::new(324.0, 14.0, 300.0, 400.0)]);
        let e = Edges { right: true, ..Default::default() };
        let partners = s.partners(1, e);
        s.resize(1, e, &partners, 400.0, 100.0);
        let (a, b) = (s.get(1).unwrap().rect, s.get(2).unwrap().rect);
        assert_eq!(a.right(), 400.0);
        assert_eq!(b.x, 410.0);
        assert_eq!(b.right(), 624.0);
    }

    #[test]
    fn giving_way_leaves_the_gap() {
        let mut s = roomy(&[Rect::new(900.0, 14.0, 600.0, 300.0), Rect::new(14.0, 14.0, 810.0, 400.0)]);
        let z = aim(&s, 2, How::Side(Side::Left)).unwrap();
        assert_eq!(z.preview.w, 120.0);
        s.apply_drop(1, z);
        let t = s.get(2).unwrap().rect;
        assert_eq!((t.x, t.w), (144.0, 680.0), "the gap between them stays");
    }

    #[test]
    fn a_new_theme_keeps_what_was_together() {
        let mut s = surface(&[Rect::new(0.0, 0.0, 750.0, 900.0), Rect::new(750.0, 0.0, 750.0, 900.0)]);
        s.set_metrics(Metrics { outer: 14.0, gap: 10.0, pad: 5.0 });
        assert_eq!(s.panels[0].rect, Rect::new(14.0, 14.0, 731.0, 872.0));
        assert_eq!(s.panels[1].rect, Rect::new(755.0, 14.0, 731.0, 872.0));
        assert_eq!(s.joints().0.len(), 1);
        s.set_metrics(Metrics::default());
        assert_eq!(s.panels[0].rect, Rect::new(0.0, 0.0, 750.0, 900.0));
    }

    #[test]
    fn a_resized_window_keeps_gap_and_margin() {
        let mut s = roomy(&[Rect::new(14.0, 14.0, 731.0, 872.0), Rect::new(755.0, 14.0, 731.0, 872.0)]);
        s.rescale(1000.0, 600.0);
        let (a, b) = (s.panels[0].rect, s.panels[1].rect);
        assert_eq!((a.x, a.y, b.right(), b.bottom()), (14.0, 14.0, 986.0, 586.0));
        assert!((b.x - a.right() - 10.0).abs() < 1e-9);
    }

    #[test]
    fn the_app_sits_inside_the_frame() {
        let s = roomy(&[]);
        assert_eq!(s.app_of(Rect::new(100.0, 100.0, 400.0, 300.0)), Rect::new(105.0, 128.0, 390.0, 267.0));
    }

    #[test]
    fn the_first_layout_fills_the_surface_and_leaves_the_gaps() {
        let mut s = Surface::new(1500.0, 900.0);
        s.m = Metrics { outer: 14.0, gap: 10.0, pad: 5.0 };
        let r = |n: &str| s.first_place(n).unwrap();
        assert_eq!(r("map").x, 14.0);
        assert_eq!(r("term").right(), 1486.0);
        assert_eq!(r("view").x, r("map").right() + 10.0);
        assert_eq!(r("term").x, r("view").right() + 10.0);
        assert_eq!((r("view").y, r("view").bottom()), (14.0, 886.0), "the view, where the browser opens, is the whole middle");
        assert_eq!(r("sessions").y, r("map").bottom() + 10.0);
        assert_eq!(r("input").y, r("sessions").bottom() + 10.0);
        assert_eq!(r("input").bottom(), 886.0);
        assert_eq!(r("answer").y, r("term").bottom() + 10.0);
        assert_eq!(r("answer").bottom(), 886.0);
        assert!(s.first_place("other").is_none());
    }

    #[test]
    fn bars_stay_reachable() {
        let mut s = surface(&[Rect::new(0.0, 0.0, 300.0, 300.0)]);
        s.panels[0].tx = 5000.0;
        s.panels[0].ty = -50.0;
        s.keep_reachable(1);
        assert_eq!((s.panels[0].tx, s.panels[0].ty), (1460.0, 0.0));
    }

    #[test]
    fn the_tab_in_front_stays_when_another_goes() {
        let mut s = surface(&[Rect::new(0.0, 0.0, 750.0, 450.0)]);
        for id in [11, 12, 13] { s.panels[0].tabs.push(Tab { id, key: format!("app#{id}"), name: "t".into() }); }
        s.panels[0].active = 2;
        let first = s.panels[0].tabs[0].id;
        s.remove_tab(first);
        assert_eq!(s.panels[0].tab().id, 12, "one before it went");
        s.remove_tab(13);
        assert_eq!(s.panels[0].tab().id, 12, "one after it went");
        s.remove_tab(12);
        assert_eq!(s.panels[0].tab().id, 11, "itself");
    }

    #[test]
    fn layout_survives_saving_at_another_window_size() {
        let mut s = surface(&[Rect::new(0.0, 0.0, 750.0, 450.0), Rect::new(750.0, 450.0, 300.0, 450.0)]);
        let z = Zone { target: 1, how: How::Tab, preview: Rect::default() };
        s.panels.push(Panel::new(9, Tab { id: 9, key: "firefox#1".into(), name: "web".into() }, Rect::new(10.0, 10.0, 200.0, 200.0)));
        s.apply_drop(9, z);
        let text = serde_json::to_string(&s.to_saved((1500, 900))).unwrap();
        let saved = SavedLayout::parse(&text).unwrap();
        assert_eq!(saved.format, LAYOUT_FORMAT);
        assert_eq!(saved.window, Some((1500, 900)));

        let mut back = Surface::new(1000.0, 600.0);
        // Apps come back in any order; the top panel's app first.
        let two = back.place_saved(&saved, tab(2)).unwrap();
        let one = back.place_saved(&saved, tab(1)).unwrap();
        let web = back.place_saved(&saved, Tab { id: 3, key: "firefox#1".into(), name: "web".into() }).unwrap();
        assert_eq!(one, web, "the same tabs again");
        assert_eq!(back.panels.iter().map(|p| p.pid).collect::<Vec<_>>(), [two, one], "the same stacking: the drop raised the first panel");
        let p = back.get(one).unwrap();
        assert_eq!(p.rect, Rect::new(0.0, 0.0, 500.0, 300.0));
        assert_eq!(p.tabs.iter().map(|t| t.key.as_str()).collect::<Vec<_>>(), ["firefox#1", "app#1"]);
        assert_eq!(p.tab().key, "firefox#1");
        assert!(back.place_saved(&saved, tab(77)).is_err(), "not in the layout");
        // Reordered, closed and opened again: the rest keep the person's order.
        let key = |k: &str| Tab { id: k.len() as u64 + 900, key: k.into(), name: String::new() };
        let saved = SavedLayout { panels: vec![SavedPanel { x: 0.0, y: 0.0, w: 0.5, h: 0.5, active: "a".into(), tabs: ["a", "bb", "ccc"].map(String::from).to_vec() }], ..SavedLayout::default() };
        let mut s = Surface::new(1000.0, 600.0);
        for k in ["ccc", "a", "bb"] { s.place_saved(&saved, key(k)).unwrap(); }
        let keys = |s: &Surface| s.panels[0].tabs.iter().map(|t| t.key.clone()).collect::<Vec<_>>();
        assert_eq!(keys(&s), ["a", "bb", "ccc"], "as saved, whatever order they come in");
        let pid = s.panels[0].pid;
        s.move_tab(pid, 2, 0);
        let gone = s.panels[0].tabs.iter().find(|t| t.key == "bb").unwrap().id;
        s.remove_tab(gone);
        s.place_saved(&saved, key("bb")).unwrap();
        assert_eq!(keys(&s), ["bb", "ccc", "a"], "ccc stays before a");
    }

    #[test]
    fn a_broken_or_future_layout_file_does_not_fail() {
        assert!(SavedLayout::parse("{ not json").is_none());
        let future = SavedLayout::parse(r#"{"format":9,"panels":[],"something":1}"#).unwrap();
        assert_eq!(future.format, 9);
    }

    #[test]
    fn panels_saved_on_each_other_come_back_as_tabs() {
        let text = r#"{"format":1,"panels":[
            {"x":0.01,"y":0.640,"w":0.177,"h":0.344,"active":"files#1","tabs":["files#1"]},
            {"x":0.5,"y":0.0,"w":0.2,"h":0.2,"active":"small#1","tabs":["small#1"]},
            {"x":0.01,"y":0.639,"w":0.176,"h":0.345,"active":"sessions#1","tabs":["sessions#1"]},
            {"x":0.0,"y":0.0,"w":1.0,"h":1.0,"active":"big#1","tabs":["big#1"]}
        ]}"#;
        let l = SavedLayout::parse(text).unwrap();
        assert_eq!(l.panels.len(), 3, "a small panel over a big one stays its own");
        let joined = l.panels.iter().find(|p| p.active == "sessions#1").unwrap();
        assert_eq!(joined.tabs, vec!["sessions#1", "files#1"]);
    }

    #[test]
    fn a_tab_moves_into_another_panel_and_an_empty_panel_goes() {
        let mut s = surface(&[Rect::new(0.0, 0.0, 400.0, 400.0), Rect::new(500.0, 0.0, 400.0, 400.0)]);
        let (a, b) = (s.panels[0].pid, s.panels[1].pid);
        let moved = s.panels[0].tabs[0].id;
        assert!(s.move_tab_to(moved, b));
        assert!(s.get(a).is_none());
        assert_eq!(s.get(b).unwrap().tabs.len(), 2);
        assert!(!s.move_tab_to(moved, b), "already there");
    }

    #[test]
    fn the_first_layout_comes_back() {
        let mut s = surface(&[Rect::new(0.0, 0.0, 400.0, 400.0), Rect::new(500.0, 0.0, 400.0, 400.0), Rect::new(900.0, 400.0, 300.0, 300.0)]);
        let ids: Vec<u64> = s.panels.iter().map(|p| p.tabs[0].id).collect();
        let slot = |t: &Tab| if t.id == ids[0] || t.id == ids[1] { Some("view".to_string()) } else if t.id == ids[2] { Some("map".to_string()) } else { None };
        let second = s.panels[1].tabs[0].key.clone();
        s.reset_places(slot, |k| k == second);
        assert_eq!(s.panels.len(), 2);
        assert_eq!(s.panels[0].tabs.len(), 2, "one place, one panel");
        assert_eq!(s.panels[0].tab().key, second, "the one meant to be in front");
        assert_eq!(s.panels[0].rect, s.first_place("view").unwrap());
        assert_eq!(s.panels[1].rect, s.first_place("map").unwrap());
    }
    #[test]
    fn undoing_one_move_brings_back_only_the_panels_it_changed() {
        // 1 beside 2; then 1 was dropped beside 2 (both changed) and 3 moved on its own.
        let before = surface(&[Rect::new(0.0, 0.0, 400.0, 400.0), Rect::new(408.0, 0.0, 400.0, 400.0), Rect::new(900.0, 0.0, 200.0, 200.0)]).panels;
        let mut now = before.clone();
        (now[0].rect, now[1].rect) = (Rect::new(0.0, 0.0, 200.0, 400.0), Rect::new(208.0, 0.0, 600.0, 400.0));
        let was = touched(&before, &now);
        assert_eq!(was.iter().map(|p| p.pid).collect::<Vec<_>>(), [1, 2], "the third is not part of this move");
        now[2].set_rect(Rect::new(950.0, 300.0, 200.0, 200.0));
        let back = undo_one(&now, &was, |_| true);
        let at = |pid| back.iter().find(|p| p.pid == pid).unwrap().rect;
        assert_eq!((at(1), at(2)), (Rect::new(0.0, 0.0, 400.0, 400.0), Rect::new(408.0, 0.0, 400.0, 400.0)));
        assert_eq!(at(3), Rect::new(950.0, 300.0, 200.0, 200.0), "another move stays");
        // Dropped as a tab of 2: undoing takes it out of 2 again.
        let mut tabbed = before.clone();
        let moved = tabbed.remove(0).tabs.remove(0);
        tabbed[0].tabs.push(moved);
        let was = touched(&before, &tabbed);
        let back = undo_one(&tabbed, &was, |_| true);
        assert_eq!(back.iter().map(|p| (p.pid, p.tabs.iter().map(|t| t.id).collect::<Vec<_>>())).collect::<Vec<_>>(), [(3, vec![3]), (1, vec![1]), (2, vec![2])]);
        let back = undo_one(&tabbed, &was, |id| id != 1);
        assert_eq!(back.iter().map(|p| p.pid).collect::<Vec<_>>(), [3, 2], "a window closed since stays out");
        assert_eq!(home_of(&tabbed, 1), Some(Home::Join(2)));
        assert_eq!(home_of(&before, 3), Some(Home::Place(Rect::new(900.0, 0.0, 200.0, 200.0))));
    }

}
