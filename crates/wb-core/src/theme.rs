//! What a theme can change in the frame the compositor draws: not only colours but also the space around panels,
//! borders, corners, shadows and gradients. The format for people who make themes is in
//! addons/themes/README.md, and a key added here is added there.
//!
//! The program itself holds only `default`. Every other theme is an add-on, a folder in `addons/themes/` of the data
//! directory: delete the folder and the theme and its settings are gone (see `addons`).
use std::{fs, path::{Path, PathBuf}};

use serde_json::Value;
use crate::{log as record, paths::Data};

mod declared;
pub use declared::*;

pub const DEFAULT: &str = "default";
/// The theme in force before one is chosen, or when the chosen one's folder is gone (an add-on: then the default).
pub const FIRST: &str = "light";
const DEFAULT_TEXT: &str = include_str!("../../../config/themes/default.json");

pub type Colour = [f32; 4];

/// WCAG 2 contrast ratio of two colours, 1 to 21.
fn contrast(a: Colour, b: Colour) -> f32 {
    let lum = |c: Colour| {
        let f = |v: f32| if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
    };
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// The title of a panel behind: the text faded toward the background, but no further than it still reads on the title
/// bar, 4.5:1 (WCAG 2 AA for text). A theme whose own text is below that gets its text.
fn soft_ink(text: Colour, background: Colour, bar: Colour) -> Colour {
    (10..=20).map(|i| i as f32 / 20.0)
        .map(|t| [text[0] * t + background[0] * (1.0 - t), text[1] * t + background[1] * (1.0 - t), text[2] * t + background[2] * (1.0 - t), 1.0])
        .find(|c| contrast(*c, bar) >= 4.5)
        .unwrap_or(text)
}

/// When the lines that show which panels hold together are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JointShow {
    Always,
    /// While a panel or a border is being dragged, or the pointer is on a border.
    Active,
    Never,
}

impl JointShow {
    fn parse(text: Option<&str>) -> Self {
        match text { Some("active") => JointShow::Active, Some("never") => JointShow::Never, _ => JointShow::Always }
    }
    pub fn visible(self, busy: bool) -> bool {
        match self { JointShow::Always => true, JointShow::Active => busy, JointShow::Never => false }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub name: String,
    pub surface_top: Colour,
    pub surface_bottom: Colour,
    pub panel: Colour,
    pub bar_top: Colour,
    pub bar_bottom: Colour,
    pub front_top: Colour,
    pub front_bottom: Colour,
    pub border: Colour,
    pub front_border: Colour,
    pub shadow: Colour,
    pub tab_front: Colour,
    pub ink: [u8; 3],
    pub ink_soft: [u8; 3],
    pub accent: Colour,
    pub shared: Colour,
    pub wall: Colour,
    pub edge: Colour,
    /// The dot in the middle of a title bar that docks the panel when dragged, and its diameter.
    pub dock_dot: Colour,
    pub dock_dot_size: f64,
    /// The five targets shown on each panel while one is docked, soft circles of this diameter.
    pub dock_ring: Colour,
    pub dock_ring_size: f64,
    /// Empty space between the window's edge and a panel on a wall.
    pub outer: f64,
    /// Empty space between two panels that sit together.
    pub gap: f64,
    /// Panel frame around the app, left, right and below.
    pub pad: f64,
    pub radius: f64,
    pub border_width: f64,
    pub shadow_size: f64,
    /// Depth, each a share from 0 to 1 (percent in the file); 0 leaves a theme flat. How far the shadow falls below
    /// a panel, as a share of its size, and how high the panels behind stand against the front one.
    pub shadow_drop: f64,
    pub back_lift: f64,
    /// A border lighter at the top and darker at the bottom, as lit from above.
    pub border_light: f64,
    pub border_shade: f64,
    /// A glossy title bar: its upper half lighter, a bright line along its top, a shade at its foot.
    pub bar_gloss: f64,
    pub bar_shine: f64,
    pub bar_shade: f64,
    /// One light above the window's top middle: on the surface, fainter on the panels, darker towards the edges.
    pub surface_light: f64,
    pub surface_vignette: f64,
    pub panel_light: f64,
    pub panel_shade: f64,
    /// How opaque the window's surface (the desktop shows through), every panel, and the panels behind the front one.
    pub window_opacity: f64,
    pub panel_opacity: f64,
    pub back_opacity: f64,
    /// Glass: how far, in pixels, what lies under a floating panel is blurred (0: no glass). Seen where the panel is see-through.
    pub glass_blur: f64,
    /// How much the docking targets enlarge what lies under them, like a drop of water (0: not at all).
    pub dock_refraction: f64,
    pub joint_width: f64,
    pub joint_show: JointShow,
    pub background: Colour,
    pub surface: Colour,
    /// Font of the panels and its size in points.
    pub font: String,
    pub font_size: f64,
    /// Size of the title bar text, in pixels.
    pub title_size: f64,
    /// Font of the title bar text, its weight (100 to 900, as CSS) and pixels added after each letter.
    pub title_font: String,
    pub title_weight: f64,
    pub title_spacing: f64,
    /// Font of the conversation terminals and its size in points.
    pub terminal_font: String,
    pub terminal_size: f64,
    /// The settings the theme offers for itself (`settings`), with their values in force.
    pub declared: Vec<Declared>,
}

/// What the theme settings show for a key.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind { Colour, Number(f64, f64), Font, Joint }

/// Every key the theme settings show, in groups: (group, part, key, kind), a group's colours after its other keys. The format
/// is in addons/themes/README.md.
pub const FIELDS: &[(&str, &str, &str, Kind)] = &[
    ("base", "base", "background", Kind::Colour), ("base", "base", "surface", Kind::Colour),
    ("base", "base", "accent", Kind::Colour), ("base", "base", "text", Kind::Colour),
    ("font", "base", "font_size", Kind::Number(6.0, 24.0)), ("font", "base", "font", Kind::Font),
    ("font", "base", "terminal_size", Kind::Number(6.0, 32.0)), ("font", "base", "terminal_font", Kind::Font),
    ("panel", "frame", "radius", Kind::Number(0.0, 64.0)), ("panel", "frame", "gap", Kind::Number(0.0, 64.0)),
    ("panel", "frame", "outer", Kind::Number(0.0, 64.0)), ("panel", "frame", "pad", Kind::Number(0.0, 64.0)),
    ("panel", "frame", "panel", Kind::Colour),
    ("opacity", "frame", "window_opacity", Kind::Number(0.0, 100.0)), ("opacity", "frame", "panel_opacity", Kind::Number(0.0, 100.0)),
    ("opacity", "frame", "back_opacity", Kind::Number(0.0, 100.0)), ("opacity", "frame", "glass_blur", Kind::Number(0.0, 64.0)),
    ("light", "frame", "shadow_size", Kind::Number(0.0, 64.0)), ("light", "frame", "shadow_drop", Kind::Number(0.0, 100.0)),
    ("light", "frame", "back_lift", Kind::Number(0.0, 100.0)),
    ("light", "frame", "surface_light", Kind::Number(0.0, 100.0)), ("light", "frame", "panel_light", Kind::Number(0.0, 100.0)),
    ("light", "frame", "surface_vignette", Kind::Number(0.0, 100.0)), ("light", "frame", "panel_shade", Kind::Number(0.0, 100.0)),
    ("light", "frame", "shadow", Kind::Colour),
    ("bar", "base", "title_size", Kind::Number(8.0, 32.0)), ("bar", "base", "title_font", Kind::Font),
    ("bar", "base", "title_weight", Kind::Number(100.0, 900.0)), ("bar", "base", "title_spacing", Kind::Number(0.0, 10.0)),
    ("bar", "frame", "bar_gloss", Kind::Number(0.0, 100.0)), ("bar", "frame", "bar_shine", Kind::Number(0.0, 100.0)),
    ("bar", "frame", "bar_shade", Kind::Number(0.0, 100.0)),
    ("bar", "frame", "front_top", Kind::Colour), ("bar", "frame", "front_bottom", Kind::Colour),
    ("bar", "frame", "bar_top", Kind::Colour), ("bar", "frame", "bar_bottom", Kind::Colour), ("bar", "frame", "tab_front", Kind::Colour),
    ("border", "frame", "border_width", Kind::Number(0.0, 64.0)),
    ("border", "frame", "border_light", Kind::Number(0.0, 100.0)), ("border", "frame", "border_shade", Kind::Number(0.0, 100.0)),
    ("border", "frame", "front_border", Kind::Colour), ("border", "frame", "border", Kind::Colour),
    ("surface", "frame", "surface_top", Kind::Colour), ("surface", "frame", "surface_bottom", Kind::Colour),
    ("joint", "frame", "joint_show", Kind::Joint), ("joint", "frame", "joint_width", Kind::Number(0.0, 64.0)),
    ("joint", "frame", "shared", Kind::Colour), ("joint", "frame", "wall", Kind::Colour), ("joint", "frame", "edge", Kind::Colour),
    ("dock", "frame", "dock_dot_size", Kind::Number(4.0, 32.0)), ("dock", "frame", "dock_ring_size", Kind::Number(16.0, 64.0)),
    ("dock", "frame", "dock_refraction", Kind::Number(0.0, 100.0)),
    ("dock", "frame", "dock_dot", Kind::Colour), ("dock", "frame", "dock_ring", Kind::Colour),
];

fn parse_hex(text: &str) -> Option<Colour> {
    let h = text.strip_prefix('#')?;
    if !h.is_ascii() || (h.len() != 6 && h.len() != 8) { return None; }
    let at = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok().map(|v| v as f32 / 255.0);
    Some([at(0)?, at(2)?, at(4)?, if h.len() == 8 { at(6)? } else { 1.0 }])
}

/// Colours in a theme are as written; drawing wants them premultiplied.
pub fn premultiplied(c: Colour) -> Colour { [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]] }

/// A colour as CSS writes it, `#rrggbb`, its alpha left out.
pub fn hex(c: Colour) -> String { ink_hex(bytes(c)) }

/// A text colour (`Theme::ink`) as CSS writes it, `#rrggbb`.
pub fn ink_hex(c: [u8; 3]) -> String { format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]) }

fn bytes(c: Colour) -> [u8; 3] { [(c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8] }

impl Theme {
    /// The panels let what lies under them show through: a panel's app then leaves its background to the panel's fill.
    /// Not in a panel moved out to a window on the desktop: there nothing fills under it.
    pub fn see_through(&self) -> bool {
        self.panel_opacity * self.back_opacity < 1.0 && std::env::var_os(crate::view::ENV_OUTSIDE).is_none()
    }

    pub fn parse(name: &str, text: &str) -> Option<Theme> {
        let v: Value = serde_json::from_str(text).ok()?;
        let palette = v.get("palette").cloned().unwrap_or(Value::Null);
        let colour = |part: &str, key: &str, default: &str| -> Colour {
            let raw = v.get(part).and_then(|p| p.get(key)).and_then(Value::as_str).unwrap_or(default);
            let named = palette.get(raw).and_then(Value::as_str).unwrap_or(raw);
            parse_hex(named).or_else(|| parse_hex(default)).unwrap_or([0.0, 0.0, 0.0, 1.0])
        };
        let text_of = |key: &str, default: &str| v.get("base").and_then(|p| p.get(key)).and_then(Value::as_str).filter(|t| !t.trim().is_empty()).unwrap_or(default).to_string();
        let size = |key: &str, range: std::ops::RangeInclusive<f64>, default: f64| v.get("base").and_then(|p| p.get(key)).and_then(Value::as_f64).filter(|n| range.contains(n)).unwrap_or(default);
        let number = |key: &str, default: f64| v.get("frame").and_then(|p| p.get(key)).and_then(Value::as_f64).filter(|n| (0.0..=64.0).contains(n)).unwrap_or(default);
        let share = |key: &str, default: f64| v.get("frame").and_then(|p| p.get(key)).and_then(Value::as_f64).filter(|n| (0.0..=100.0).contains(n)).unwrap_or(default) / 100.0;

        let background = colour("base", "background", "#eff1f5");
        let surface = colour("base", "surface", "#e6e9ef");
        let text_colour = colour("base", "text", "#4c4f69");
        let accent = colour("base", "accent", "#1e66f5");
        let (bg, sf) = (hex(background), hex(surface));
        let surface_top = colour("frame", "surface_top", &bg);
        let bar_top = colour("frame", "bar_top", &sf);
        let front_top = colour("frame", "front_top", &hex(bar_top));
        let soft_mix = soft_ink(text_colour, background, bar_top);
        Some(Theme {
            name: name.to_string(),
            surface_top,
            surface_bottom: colour("frame", "surface_bottom", &hex(surface_top)),
            panel: colour("frame", "panel", &bg),
            bar_top,
            bar_bottom: colour("frame", "bar_bottom", &hex(bar_top)),
            front_top,
            front_bottom: colour("frame", "front_bottom", &hex(front_top)),
            border: colour("frame", "border", &sf),
            front_border: colour("frame", "front_border", &hex(accent)),
            shadow: colour("frame", "shadow", "#00000040"),
            tab_front: colour("frame", "tab_front", &bg),
            ink: bytes(text_colour),
            ink_soft: bytes(soft_mix),
            accent,
            shared: colour("frame", "shared", "#fe640b"),
            wall: colour("frame", "wall", "#04a5e5"),
            edge: colour("frame", "edge", "#d20f39"),
            dock_dot: colour("frame", "dock_dot", "#e64553"),
            dock_dot_size: number("dock_dot_size", 10.0).max(4.0),
            dock_ring: v.get("frame").and_then(|p| p.get("dock_ring")).and_then(Value::as_str).and_then(parse_hex).unwrap_or([accent[0], accent[1], accent[2], 0.5]),
            dock_ring_size: number("dock_ring_size", 48.0).max(16.0),
            outer: number("outer", 0.0),
            gap: number("gap", 0.0),
            pad: number("pad", 0.0),
            radius: number("radius", 0.0),
            border_width: number("border_width", 0.0),
            shadow_size: number("shadow_size", 0.0),
            shadow_drop: share("shadow_drop", 0.0),
            back_lift: share("back_lift", 55.0),
            border_light: share("border_light", 0.0),
            border_shade: share("border_shade", 0.0),
            bar_gloss: share("bar_gloss", 0.0),
            bar_shine: share("bar_shine", 0.0),
            bar_shade: share("bar_shade", 0.0),
            surface_light: share("surface_light", 0.0),
            surface_vignette: share("surface_vignette", 0.0),
            panel_light: share("panel_light", 0.0),
            panel_shade: share("panel_shade", 0.0),
            window_opacity: share("window_opacity", 100.0),
            panel_opacity: share("panel_opacity", 100.0),
            back_opacity: share("back_opacity", 100.0),
            glass_blur: number("glass_blur", 0.0),
            dock_refraction: share("dock_refraction", 0.0),
            joint_width: number("joint_width", 2.0),
            joint_show: JointShow::parse(v.get("frame").and_then(|p| p.get("joint_show")).and_then(Value::as_str)),
            background,
            surface,
            font: text_of("font", "sans-serif"),
            font_size: size("font_size", 6.0..=24.0, 10.0),
            title_size: size("title_size", 8.0..=32.0, 14.0),
            title_font: text_of("title_font", "sans"),
            title_weight: size("title_weight", 100.0..=900.0, 700.0),
            title_spacing: size("title_spacing", 0.0..=10.0, 0.0),
            terminal_font: text_of("terminal_font", "monospace"),
            terminal_size: size("terminal_size", 6.0..=32.0, 12.0),
            declared: Declared::parse(&v),
        })
    }

    /// The value in force for a key of FIELDS: a colour as `#rrggbb` or `#rrggbbaa`, a number, a font or a joint choice.
    pub fn value(&self, key: &str) -> Value {
        let c = |c: Colour| {
            let b = |x: f32| (x * 255.0).round() as u8;
            Value::from(if c[3] >= 1.0 { format!("#{:02x}{:02x}{:02x}", b(c[0]), b(c[1]), b(c[2])) } else { format!("#{:02x}{:02x}{:02x}{:02x}", b(c[0]), b(c[1]), b(c[2]), b(c[3])) })
        };
        let pc = |x: f64| Value::from((x * 1000.0).round() / 10.0);
        let ink = |i: [u8; 3]| Value::from(ink_hex(i));
        match key {
            "background" => c(self.background), "surface" => c(self.surface), "text" => ink(self.ink), "accent" => c(self.accent),
            "font" => self.font.clone().into(), "font_size" => self.font_size.into(), "title_size" => self.title_size.into(),
            "title_font" => self.title_font.clone().into(), "title_weight" => self.title_weight.into(), "title_spacing" => self.title_spacing.into(),
            "terminal_font" => self.terminal_font.clone().into(), "terminal_size" => self.terminal_size.into(),
            "outer" => self.outer.into(), "gap" => self.gap.into(), "pad" => self.pad.into(), "radius" => self.radius.into(),
            "border_width" => self.border_width.into(), "shadow_size" => self.shadow_size.into(), "joint_width" => self.joint_width.into(),
            "joint_show" => match self.joint_show { JointShow::Always => "always", JointShow::Active => "active", JointShow::Never => "never" }.into(),
            "shadow" => c(self.shadow), "panel" => c(self.panel), "bar_top" => c(self.bar_top), "bar_bottom" => c(self.bar_bottom),
            "front_top" => c(self.front_top), "front_bottom" => c(self.front_bottom), "tab_front" => c(self.tab_front),
            "border" => c(self.border), "front_border" => c(self.front_border), "surface_top" => c(self.surface_top),
            "surface_bottom" => c(self.surface_bottom), "shared" => c(self.shared), "wall" => c(self.wall), "edge" => c(self.edge),
            "shadow_drop" => pc(self.shadow_drop), "back_lift" => pc(self.back_lift), "border_light" => pc(self.border_light),
            "border_shade" => pc(self.border_shade), "bar_gloss" => pc(self.bar_gloss), "bar_shine" => pc(self.bar_shine),
            "bar_shade" => pc(self.bar_shade), "surface_light" => pc(self.surface_light), "surface_vignette" => pc(self.surface_vignette),
            "panel_light" => pc(self.panel_light), "panel_shade" => pc(self.panel_shade),
            "window_opacity" => pc(self.window_opacity), "panel_opacity" => pc(self.panel_opacity), "back_opacity" => pc(self.back_opacity), "glass_blur" => self.glass_blur.into(), "dock_refraction" => pc(self.dock_refraction),
            "dock_dot" => c(self.dock_dot), "dock_dot_size" => self.dock_dot_size.into(), "dock_ring" => c(self.dock_ring), "dock_ring_size" => self.dock_ring_size.into(),
            _ => Value::Null,
        }
    }

    /// `default`, or the add-on of that id; what the person changed lies over it.
    pub fn load(data: &Data, name: &str) -> Option<Theme> {
        let text = if name == DEFAULT { DEFAULT_TEXT.to_string() } else {
            if !valid_id(name) { return None; }
            fs::read_to_string(folder(data, name).join("theme.json")).ok()?
        };
        let settings = settings_file(data, name);
        let joined = match fs::read_to_string(settings).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            Some(over) => { let Ok(mut base) = serde_json::from_str::<Value>(&text) else { return None }; merge(&mut base, &over); base.to_string() }
            None => text,
        };
        let t = Theme::parse(name, &joined);
        if t.is_none() { record::warn("screen", "theme not read", "the file format differs", &[("theme", name.to_string())]); }
        t
    }
}

fn settings_file(data: &Data, name: &str) -> PathBuf {
    if name == DEFAULT { data.root.join("addons/themes-default-settings.json") } else { folder(data, name).join("settings.json") }
}

fn write_json(path: &Path, v: &Value) -> std::io::Result<()> {
    crate::paths::write_atomic(path, serde_json::to_string_pretty(v)?)
}

/// A value the person changed in the theme settings: it goes in the theme's settings.json, over its theme.json.
pub fn set(data: &Data, name: &str, part: &str, key: &str, value: Value) -> std::io::Result<()> {
    if name != DEFAULT && !valid_id(name) { return Err(std::io::Error::other("no such theme")); }
    let path = settings_file(data, name);
    let mut over = fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).filter(Value::is_object).unwrap_or_else(|| serde_json::json!({}));
    if !over.get(part).is_some_and(Value::is_object) { over[part] = serde_json::json!({}); }
    over[part][key] = value;
    write_json(&path, &over)
}

/// Back to the theme as it came: what the person changed is gone.
pub fn reset(data: &Data, name: &str) -> std::io::Result<()> {
    match fs::remove_file(settings_file(data, name)) { Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e), _ => Ok(()) }
}

/// A new theme from the one in force and what was changed in it: a new add-on folder, its id returned.
pub fn save_as(data: &Data, from: &str, name: &str) -> std::io::Result<String> { save_as_in(data, from, name, crate::i18n::lang()) }

/// `lang`: the language the person uses, the one the name typed is in.
fn save_as_in(data: &Data, from: &str, name: &str, lang: &str) -> std::io::Result<String> {
    let name = name.trim();
    if name.is_empty() { return Err(std::io::Error::other("a theme needs a name")); }
    let base = if from == DEFAULT { DEFAULT_TEXT.to_string() } else { fs::read_to_string(folder(data, from).join("theme.json"))? };
    let mut theme: Value = serde_json::from_str(&base).map_err(std::io::Error::other)?;
    if let Some(over) = fs::read_to_string(settings_file(data, from)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) { merge(&mut theme, &over); }
    // The name typed is in the person's language: in English it is `name`, else that language's in `names`, so
    // English keeps its own and the other languages keep the old theme's.
    if lang == crate::i18n::DEFAULT || !theme.is_object() { theme["name"] = name.into(); }
    else if let Some(o) = theme.as_object_mut() {
        if !o.get("names").is_some_and(Value::is_object) { o.insert("names".into(), Value::Object(Default::default())); }
        o["names"][lang] = name.into();
    }
    let slug: String = name.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let slug = slug.trim_matches('-').to_string();
    let stem = if valid_id(&slug) { slug } else { "theme".to_string() };
    // Not a theme the program brings, though deleted: it would be written over at the next start.
    let id = (0..).map(|n| if n == 0 { stem.clone() } else { format!("{stem}-{n}") })
        .find(|id| valid_id(id) && !folder(data, id).exists() && !crate::addons::bundled(&format!("themes/{id}"))).unwrap();
    write_json(&folder(data, &id).join("theme.json"), &theme)?;
    Ok(id)
}

/// The conversation terminal's settings (Alacritty, read again by it when the file changes): the theme's terminal
/// font, size and colours, and Shift+Enter as Claude Code's new line.
pub fn write_terminal_config(data: &Data) -> std::io::Result<PathBuf> {
    let text = terminal_config(&load_active(data));
    // In a folder of its own: Alacritty watches the whole folder, and the cache is opened many times a second.
    let dir = data.cache().join("terminal");
    let path = dir.join("alacritty.toml");
    if fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
        fs::create_dir_all(&dir)?;
        crate::paths::write_atomic(&path, text)?;
    }
    Ok(path)
}

fn terminal_config(t: &Theme) -> String {
    // A see-through panel: the terminal leaves its background to the panel's fill, so only that fades and the text stays solid.
    let opacity = if t.see_through() { 0.0 } else { 1.0 };
    let base = include_str!("../../../config/alacritty.toml").replacen("[window]\n", &format!("[window]\nopacity = {opacity:.1}\n"), 1);
    format!("{}\n[font]\nnormal = {{ family = {:?} }}\nsize = {:.1}\n\n[colors.primary]\nbackground = {:?}\nforeground = {:?}\n",
        base, t.terminal_font, t.terminal_size, hex(t.panel), ink_hex(t.ink))
}

fn valid_id(id: &str) -> bool { id != DEFAULT && crate::addons::valid_id(id) }

fn folder(data: &Data, id: &str) -> PathBuf { data.root.join("addons/themes").join(id) }

fn merge(into: &mut Value, over: &Value) {
    match (into.as_object_mut(), over.as_object()) {
        (Some(a), Some(b)) => for (k, v) in b { match a.get_mut(k) { Some(x) => merge(x, v), None => { a.insert(k.clone(), v.clone()); } } },
        _ => *into = over.clone(),
    }
}

/// The name a theme gives itself in a language: from its `names`, else its English `name`.
fn own_name(v: &Value, lang: &str) -> Option<String> {
    let text = |x: Option<&Value>| x.and_then(Value::as_str).filter(|n| !n.is_empty()).map(String::from);
    text(v.get("names").and_then(|m| m.get(lang))).or_else(|| text(v.get("name")))
}

/// Where a theme stands in the list, 0 the highest and 9 the lowest; themes of a grade by name, those of grade 0 the
/// newest first. Grades are this Whaybench's own, not a theme's: each is given when its folder is first seen (Light 3,
/// Dark 4, Flat 5, any other 7, a theme downloaded or made too) and changed in the theme settings to 1 to 9. Grade 0
/// is the program's: a theme an update brings (one the bundled add-ons put in for the first time, `welcome`) comes in
/// at 0, but not on a first start nor when the grades were lost; at most three at once (a fourth puts the oldest at 7),
/// and it goes to 7 once it has been the theme in use for 15 minutes in all; the person can put it at 1 to 9 before.
/// All is kept in `theme-grades.json` with an HMAC-SHA256 of its text under a key of this data folder
/// (`theme-grades.key`): a file changed by hand, or missing, or without its key starts the grades again as on a first
/// start. A grade goes with its theme's folder.
pub const GRADES: std::ops::RangeInclusive<u8> = 0..=9;
/// The grades the person can give.
pub const PERSON_GRADES: std::ops::RangeInclusive<u8> = 1..=9;
/// How long a new theme stays at grade 0 while in use, and how many can be there at once.
pub const NEW_FOR_SECS: u64 = 15 * 60;
const NEW_AT_ONCE: usize = 3;

/// A theme at grade 0: the order it came in (higher is newer) and how long it has been in use, in seconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct New { pub order: u64, pub used: u64 }

/// The kept grades, the themes at grade 0, the order number the next one to come in takes, and what a later version
/// keeps here (left as it is).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Grades {
    pub grades: std::collections::BTreeMap<String, u8>,
    #[serde(default)]
    pub new: std::collections::BTreeMap<String, New>,
    #[serde(default)]
    pub next: u64,
    #[serde(flatten)]
    pub later: serde_json::Map<String, Value>,
}

fn first_grade(id: &str) -> u8 { match id { "light" => 3, "dark" => 4, "flat" => 5, _ => 7 } }

fn grades_file(data: &Data) -> PathBuf { data.root.join("theme-grades.json") }
fn key_file(data: &Data) -> PathBuf { data.root.join("theme-grades.key") }
/// In the cache, which the panels do not watch whole: taking the lock is no news to them.
fn grades_lock(data: &Data) -> PathBuf { data.cache().join("theme-grades.lock") }

/// This data folder's key: none when there is none yet; made (from the system's random source) only by a writer,
/// under the grades' lock. A read that fails otherwise is an error, never taken for "no key".
fn grades_key(data: &Data, make: bool) -> std::io::Result<Option<Vec<u8>>> {
    match fs::read(key_file(data)) {
        Ok(k) if k.len() >= 32 => Ok(Some(k)),
        Ok(_) if !make => Ok(None),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ if !make => Ok(None),
        _ => {
            let mut k = vec![0u8; 32];
            use std::io::Read;
            fs::File::open("/dev/urandom")?.read_exact(&mut k)?;
            crate::paths::write_atomic(&key_file(data), &k)?;
            Ok(Some(k))
        }
    }
}

fn mac_of(key: &[u8], text: &str) -> Option<String> {
    use hmac::{KeyInit, Mac};
    let mut m = hmac::Hmac::<sha2::Sha256>::new_from_slice(key).ok()?;
    m.update(text.as_bytes());
    Some(m.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect())
}

/// What the grades file holds: nothing (no file: a first start, or lost), grades that check, a file that does not
/// check (a hand edit, or no key: as a first start), or a file or key that could not be read now (nothing is written
/// then). The check is over the text as stored, so a later version's fields keep it checking.
enum Kept { Nothing, Good(Grades), Bad, Unreadable }

fn kept_grades(data: &Data) -> Kept {
    let text = match fs::read_to_string(grades_file(data)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Kept::Nothing,
        Err(_) => return Kept::Unreadable,
    };
    let key = match grades_key(data, false) { Ok(Some(k)) => k, Ok(None) => return Kept::Bad, Err(_) => return Kept::Unreadable };
    let checked = || -> Option<Grades> {
        let v: Value = serde_json::from_str(&text).ok()?;
        let themes = v.get("themes")?;
        let g: Grades = serde_json::from_value(themes.clone()).ok()?;
        (g.grades.values().all(|x| GRADES.contains(x)) && mac_of(&key, &serde_json::to_string(themes).ok()?)? == v.get("mac")?.as_str()?).then_some(g)
    };
    checked().map_or(Kept::Bad, Kept::Good)
}

fn keep_grades(data: &Data, g: &Grades) -> std::io::Result<()> {
    let themes = serde_json::to_value(g)?;
    let key = grades_key(data, true)?.ok_or_else(|| std::io::Error::other("no key for the theme grades"))?;
    let mac = mac_of(&key, &serde_json::to_string(&themes)?).ok_or_else(|| std::io::Error::other("no check for the theme grades"))?;
    crate::paths::write_atomic(&grades_file(data), serde_json::to_string_pretty(&serde_json::json!({ "themes": themes, "mac": mac }))?)
}

/// The grades for the theme folders there are now, from the kept ones: first grades for folders new to them, none for
/// folders gone; themes at grade 0 over their time or past three put at 7.
fn settled(kept: Option<Grades>, ids: &[String]) -> Grades {
    let kept = kept.unwrap_or_default();
    let top = kept.new.values().map(|n| n.order + 1).max().unwrap_or(0);
    let mut g = Grades { next: kept.next.max(top), later: kept.later.clone(), ..Default::default() };
    for id in ids {
        let grade = kept.grades.get(id).copied().unwrap_or_else(|| first_grade(id));
        g.grades.insert(id.clone(), grade);
        if grade == 0 { g.new.insert(id.clone(), kept.new.get(id).copied().unwrap_or_default()); }
    }
    let mut zero: Vec<(String, New)> = g.new.clone().into_iter().collect();
    zero.sort_by_key(|(_, n)| std::cmp::Reverse(n.order));
    for (k, (id, n)) in zero.iter().enumerate() {
        if k >= NEW_AT_ONCE || n.used >= NEW_FOR_SECS { g.grades.insert(id.clone(), 7); g.new.remove(id); }
    }
    g
}

/// The folders of themes there are, whether or not their theme.json reads now: a grade goes only with its folder.
fn theme_dirs(data: &Data) -> std::io::Result<Vec<String>> {
    let dir = match fs::read_dir(data.root.join("addons/themes")) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut ids = Vec::new();
    for e in dir { let e = e?; if e.path().is_dir() && let Some(id) = e.file_name().to_str().filter(|id| valid_id(id)) { ids.push(id.to_string()); } }
    Ok(ids)
}

/// Reads, changes and writes the grades under one lock, so two programs at once lose nothing of each other's. `change`
/// is told whether the grades were kept before (else this is as a first start). Nothing is written when the file or the
/// folders could not be read.
fn with_grades<T>(data: &Data, change: impl FnOnce(&mut Grades, bool) -> T) -> std::io::Result<T> {
    crate::container::flocked(&grades_lock(data), || {
        let kept = match kept_grades(data) { Kept::Good(g) => Some(g), Kept::Unreadable => return Err("the theme grades cannot be read".into()), _ => None };
        let ids = theme_dirs(data).map_err(|e| e.to_string())?;
        let before = kept.is_some();
        let mut g = settled(kept, &ids);
        let out = change(&mut g, before);
        let g = settled(Some(g), &ids);
        keep_grades(data, &g).map_err(|e| e.to_string())?;
        Ok(out)
    }).map_err(std::io::Error::other)
}

/// A write that failed (in this data folder) is tried again after a minute, not on every look at the list; told once a
/// run.
fn failed_lately(data: &Data, e: Option<&str>) -> bool {
    static LAST: std::sync::Mutex<Vec<(PathBuf, std::time::Instant)>> = std::sync::Mutex::new(Vec::new());
    static TOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(e) = e {
        last.retain(|(root, _)| *root != data.root);
        last.push((data.root.clone(), std::time::Instant::now()));
        if !TOLD.swap(true, std::sync::atomic::Ordering::Relaxed) { record::warn("theme", "theme grades not kept", e, &[]); }
        return true;
    }
    last.iter().any(|(root, t)| *root == data.root && t.elapsed() < std::time::Duration::from_secs(60))
}

/// The grades of the theme folders there are now, written again (under the lock) when that changed anything. When the
/// file or the folders cannot be read now, the first grades for those that can, written nowhere.
pub fn grades(data: &Data) -> Grades {
    let kept = kept_grades(data);
    let Ok(ids) = theme_dirs(data) else { return settled(None, &[]) };
    let g = settled(match &kept { Kept::Good(g) => Some(g.clone()), _ => None }, &ids);
    if matches!(&kept, Kept::Good(k) if *k == g) || matches!(kept, Kept::Unreadable) || failed_lately(data, None) { return g; }
    with_grades(data, |g, _| g.clone()).unwrap_or_else(|e| { failed_lately(data, Some(&e.to_string())); g })
}

/// At a start, after the bundled add-ons were put in: the themes an update brought (`arrived`, in the program's order)
/// come in at grade 0, the newest last, when the grades were kept before (not on a first start, nor when they were
/// lost); and the grades are written, so they are there whatever runs next. Once written, they are no longer waiting.
pub fn welcome(data: &Data, arrived: &[String]) {
    let r = with_grades(data, |g, before| {
        if !before { return; }
        for id in arrived {
            if !g.grades.contains_key(id) { continue; }
            g.grades.insert(id.clone(), 0);
            g.new.insert(id.clone(), New { order: g.next, used: 0 });
            g.next += 1;
        }
    });
    match r { Ok(()) => crate::addons::welcomed(data), Err(e) => { failed_lately(data, Some(&e.to_string())); } }
}

/// The person's grade for a theme, from the theme settings: 1 to 9 (a theme of grade 0 too; 0 is not theirs to give).
pub fn set_grade(data: &Data, id: &str, grade: u8) -> std::io::Result<()> {
    if !PERSON_GRADES.contains(&grade) || !valid_id(id) { return Err(std::io::Error::other("no such grade or theme")); }
    with_grades(data, |g, _| {
        if !g.grades.contains_key(id) { return Err(std::io::Error::other("no such theme")); }
        g.grades.insert(id.to_string(), grade);
        g.new.remove(id);
        Ok(())
    })?
}

/// The themes at grade 0 now, and their time in use, as kept (nothing is written).
pub fn promoted(data: &Data) -> std::collections::BTreeMap<String, New> {
    match kept_grades(data) { Kept::Good(g) => g.new, _ => Default::default() }
}

/// The theme chosen to be in use, or the one used when none is.
pub fn active_id(data: &Data) -> String {
    fs::read_to_string(active_file(data)).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("active").and_then(Value::as_str).map(String::from)).unwrap_or_else(|| FIRST.to_string())
}

/// `secs` more of theme `id` in use: a theme at grade 0 counts toward its 15 minutes; any other is not written.
pub fn count_use(data: &Data, id: &str, secs: u64) {
    if !matches!(kept_grades(data), Kept::Good(g) if g.new.contains_key(id)) { return; }
    if let Err(e) = with_grades(data, |g, _| if let Some(n) = g.new.get_mut(id) { n.used += secs; }) { failed_lately(data, Some(&e.to_string())); }
}

/// The time each theme is in use, while a theme is at grade 0 (else it has nothing to count): looked at every second;
/// the time between two looks (at most two seconds of it: a stop of the program or the machine is not use) goes to the
/// theme in use during it. Written when the theme changes, every minute, when a theme's 15 minutes are reached, and
/// when Whaybench stops (each write wakes the panels that watch the data folder, so not more often). Only a theme whose theme.json reads counts (else the one shown is another).
#[derive(Debug, Default)]
pub struct UseClock { on: Option<String>, pending: f64, left: Option<f64> }

impl UseClock {
    /// One look: `active` the theme chosen now, `dt` seconds since the last look. False when no theme is at grade 0
    /// any more: nothing more to count.
    pub fn step(&mut self, data: &Data, active: &str, dt: f64) -> bool {
        if self.on.is_some() { self.pending += dt.clamp(0.0, 2.0); }
        let other = self.on.as_deref() != Some(active);
        if other || self.pending >= 60.0 || self.left.is_some_and(|l| self.pending >= l) {
            self.flush(data);
            if other { self.on = Some(active.to_string()); self.pending = 0.0; }
            let now = promoted(data);
            self.left = self.on.as_ref().and_then(|id| now.get(id)).map(|n| NEW_FOR_SECS.saturating_sub(n.used) as f64);
            return !now.is_empty();
        }
        true
    }
    /// What is counted and not yet written, written now.
    pub fn flush(&mut self, data: &Data) {
        let whole = self.pending.floor();
        if let Some(id) = &self.on && self.left.is_some() && whole >= 1.0 && Theme::load(data, id).is_some() { count_use(data, id, whole as u64); }
        self.pending -= whole;
        self.left = self.left.map(|l| l - whole);
    }
}

/// The clock of this program, for the thread that looks and for the stop that writes what is left.
pub fn use_clock() -> &'static std::sync::Mutex<UseClock> {
    static CLOCK: std::sync::OnceLock<std::sync::Mutex<UseClock>> = std::sync::OnceLock::new();
    CLOCK.get_or_init(Default::default)
}

/// The themes there are now, by grade and then by the name the menu shows (in the person's language).
pub fn list(data: &Data) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = fs::read_dir(data.root.join("addons/themes")).into_iter().flatten().flatten().filter(|e| e.path().is_dir()).filter_map(|e| {
        let id = e.file_name().to_string_lossy().to_string();
        if !valid_id(&id) { return None; }
        let v: Value = serde_json::from_str(&fs::read_to_string(e.path().join("theme.json")).ok()?).ok()?;
        let name = crate::i18n::name_in_language(&format!("theme-{id}")).or_else(|| own_name(&v, crate::i18n::lang())).unwrap_or_else(|| id.clone());
        Some((id, name))
    }).collect();
    let g = grades(data);
    // At grade 0 the newest first, then by name.
    found.sort_by_cached_key(|(id, name)| (g.grades.get(id).copied().unwrap_or(7), std::cmp::Reverse(g.new.get(id).map_or(0, |n| n.order)), name.to_lowercase(), id.clone()));
    // The default is not offered: Light's first colours are the same. Only when there is no theme folder at all.
    if found.is_empty() { found.push((DEFAULT.to_string(), crate::i18n::t("default").to_string())); }
    found
}

fn active_file(data: &Data) -> std::path::PathBuf { data.root.join("theme.json") }

/// The theme chosen last time, or the default.
pub fn load_active(data: &Data) -> Theme {
    let chosen = fs::read_to_string(active_file(data)).ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("active").and_then(Value::as_str).map(String::from))
        .unwrap_or_else(|| FIRST.to_string());
    // Its folder may be gone: then the first theme, else the default, which is always there.
    Theme::load(data, &chosen).or_else(|| Theme::load(data, FIRST)).or_else(|| Theme::load(data, DEFAULT)).expect("the default theme is part of the program")
}

pub fn save_active(data: &Data, name: &str) -> std::io::Result<()> {
    let text = serde_json::json!({ "active": name }).to_string();
    crate::paths::write_atomic(Path::new(&active_file(data)), text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_terminal_leaves_its_background_to_a_see_through_panel() {
        let with = |frame: &str| terminal_config(&Theme::parse("t", &format!(r#"{{"frame": {{{frame}}}}}"#)).unwrap());
        assert!(with("").contains("[window]\nopacity = 1.0\n"));
        assert!(with(r#""back_opacity": 50"#).contains("[window]\nopacity = 0.0\n"));
        assert!(with(r#""panel_opacity": 60"#).contains("[window]\nopacity = 0.0\n"));
    }
    #[test]
    fn a_title_behind_reads_on_its_bar() {
        let hex = |h: &str| { let v = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).unwrap() as f32 / 255.0; [v(1), v(3), v(5), 1.0] };
        // The default theme: half way to the background was 2.4:1.
        let soft = soft_ink(hex("#4c4f69"), hex("#eff1f5"), hex("#f4f6fa"));
        assert!(contrast(soft, hex("#f4f6fa")) >= 4.5);
        assert!(contrast(soft, hex("#f4f6fa")) < contrast(hex("#4c4f69"), hex("#f4f6fa")), "still fainter than the front title");
        assert_eq!(soft_ink(hex("#777777"), hex("#ffffff"), hex("#888888")), hex("#777777"), "text below 4.5:1 is kept");
    }
    pub(super) fn scratch(tag: &str) -> Data {
        let dir = std::env::temp_dir().join(format!("wb-theme-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Data::new(dir)
    }
    #[test]
    fn grades_order_the_list_and_only_the_settings_change_them() {
        let d = scratch("grades");
        crate::addons::install_bundled(&d);
        let put = |id: &str, json: &str| { fs::create_dir_all(folder(&d, id)).unwrap(); fs::write(folder(&d, id).join("theme.json"), json).unwrap(); };
        put("zebra", r#"{"format": 1, "name": "Apple"}"#);
        put("aardvark", r#"{"format": 1, "name": "Zoo"}"#);
        let ids = |d: &Data| list(d).into_iter().map(|x| x.0).collect::<Vec<_>>();
        assert_eq!(ids(&d), ["light", "dark", "flat", "zebra", "wada-sanzo", "aardvark"], "a first start: first grades, no 0");
        assert!(set_grade(&d, "aardvark", 0).is_err(), "grade 0 is not the person's to give");
        set_grade(&d, "aardvark", 1).unwrap();
        set_grade(&d, "light", 9).unwrap();
        assert_eq!(ids(&d), ["aardvark", "dark", "flat", "zebra", "wada-sanzo", "light"]);
        // A theme.json that does not read for a while keeps its grade: it goes only with the folder.
        put("aardvark", "{ broken");
        assert_eq!(grades(&d).grades.get("aardvark"), Some(&1));
        put("aardvark", r#"{"format": 1, "name": "Zoo"}"#);
        assert_eq!(ids(&d)[0], "aardvark");
        // A file that cannot be read now is not written over.
        use std::os::unix::fs::PermissionsExt;
        let file = grades_file(&d);
        let before = fs::read_to_string(&file).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&file).is_err() {
            let _ = grades(&d);
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), before);
        } else { fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap(); }
        // Changed by hand, the file does not check: the grades start again as on a first start.
        assert!(before.contains("\"light\": 9"));
        fs::write(&file, before.replace("\"light\": 9", "\"light\": 1")).unwrap();
        assert_eq!(ids(&d), ["light", "dark", "flat", "zebra", "wada-sanzo", "aardvark"]);
        // A field a later version adds keeps the file checking, and is kept when this one writes.
        set_grade(&d, "zebra", 2).unwrap();
        let mut v: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        v["themes"]["later"] = serde_json::json!(1);
        v["mac"] = mac_of(&grades_key(&d, false).unwrap().unwrap(), &serde_json::to_string(&v["themes"]).unwrap()).unwrap().into();
        fs::write(&file, v.to_string()).unwrap();
        assert_eq!(grades(&d).grades["zebra"], 2);
        set_grade(&d, "zebra", 3).unwrap();
        assert!(fs::read_to_string(&file).unwrap().contains("\"later\": 1"));
        // A grade goes with its folder: the theme downloaded again starts at 7.
        fs::remove_dir_all(folder(&d, "zebra")).unwrap();
        assert!(!grades(&d).grades.contains_key("zebra"));
        put("zebra", r#"{"format": 1, "name": "Apple"}"#);
        assert_eq!(grades(&d).grades["zebra"], 7);
        assert!(set_grade(&d, "zebra", 10).is_err());
    }
    #[test]
    fn a_theme_an_update_brings_comes_in_at_grade_0_and_leaves_after_15_minutes_in_use() {
        let d = scratch("welcome");
        // A first start: the program's themes, none at 0, the grades written.
        assert!(crate::addons::install_bundled(&d).is_empty());
        welcome(&d, &[]);
        assert!(promoted(&d).is_empty() && grades_file(&d).exists());
        // An update brings Wada Sanzo (as if it were new: not in the record of what was put in).
        let marker = d.root.join("addons/installed.json");
        let done: Vec<String> = serde_json::from_str(&fs::read_to_string(&marker).unwrap()).unwrap();
        fs::write(&marker, serde_json::to_string(&done.iter().filter(|p| *p != "themes/wada-sanzo").collect::<Vec<_>>()).unwrap()).unwrap();
        fs::remove_dir_all(folder(&d, "wada-sanzo")).unwrap();
        let _ = grades(&d);
        let arrived = crate::addons::install_bundled(&d);
        assert_eq!(arrived, ["wada-sanzo"]);
        welcome(&d, &arrived);
        assert_eq!(list(&d)[0].0, "wada-sanzo", "at the top");
        assert!(!d.root.join("addons/arriving.json").exists(), "welcomed: no longer waiting");
        // A copy saved under a bundled theme's name takes another; a bundled theme back from the trash is not an update's.
        fs::remove_dir_all(folder(&d, "flat")).unwrap();
        let _ = grades(&d);
        assert_ne!(save_as(&d, "light", "Flat").unwrap(), "flat");
        fs::create_dir_all(folder(&d, "flat")).unwrap();
        fs::write(folder(&d, "flat").join("theme.json"), r#"{"format": 1, "name": "Flat"}"#).unwrap();
        assert_eq!(grades(&d).grades["flat"], 5);
        // In use: counted to the second, written every minute and at 900 s; a gap past 2 s is not use.
        save_active(&d, "wada-sanzo").unwrap();
        let mut c = UseClock::default();
        assert!(c.step(&d, "wada-sanzo", 0.0));
        for _ in 0..899 { assert!(c.step(&d, "wada-sanzo", 1.0)); }
        assert_eq!(promoted(&d)["wada-sanzo"].used, 840, "written every minute");
        c.flush(&d);
        assert_eq!((promoted(&d)["wada-sanzo"].used, grades(&d).grades["wada-sanzo"]), (899, 0), "and when Whaybench stops");
        // A gap of 600 s (the machine stopped) counts 2: 901, out at once.
        assert!(!c.step(&d, "wada-sanzo", 600.0), "nothing at 0 any more: nothing more to count");
        assert_eq!(grades(&d).grades["wada-sanzo"], 7, "15 minutes: out");
    }
    #[test]
    fn an_update_s_theme_waits_for_its_grade_and_never_takes_a_person_s_folder() {
        let d = scratch("arriving");
        crate::addons::install_bundled(&d);
        welcome(&d, &[]);
        let marker = d.root.join("addons/installed.json");
        let drop = |place: &str| {
            let done: Vec<String> = serde_json::from_str(&fs::read_to_string(&marker).unwrap()).unwrap();
            fs::write(&marker, serde_json::to_string(&done.iter().filter(|p| *p != place).collect::<Vec<_>>()).unwrap()).unwrap();
        };
        // Brought while the grades cannot be read: it waits, and comes in at 0 at the next start.
        drop("themes/wada-sanzo");
        fs::remove_dir_all(folder(&d, "wada-sanzo")).unwrap();
        let _ = grades(&d);
        let key = d.root.join("theme-grades.key");
        let k = fs::read(&key).unwrap();
        fs::remove_file(&key).unwrap();
        fs::create_dir(&key).unwrap();
        assert_eq!(crate::addons::install_bundled(&d), ["wada-sanzo"]);
        welcome(&d, &["wada-sanzo".to_string()]);
        assert!(d.root.join("addons/arriving.json").exists(), "not welcomed: still waiting");
        fs::remove_dir(&key).unwrap();
        fs::write(&key, k).unwrap();
        let arrived = crate::addons::install_bundled(&d);
        assert_eq!(arrived, ["wada-sanzo"]);
        welcome(&d, &arrived);
        assert_eq!(grades(&d).grades["wada-sanzo"], 0);
        // A folder of that name already there is the person's: not an update's.
        drop("themes/flat");
        fs::write(folder(&d, "flat").join("theme.json"), r#"{"format": 1, "name": "Mine"}"#).unwrap();
        assert!(crate::addons::install_bundled(&d).is_empty());
        assert!(fs::read_to_string(folder(&d, "flat").join("theme.json")).unwrap().contains("Mine"), "the person's theme is not written over");
    }
    #[test]
    fn at_grade_0_the_newest_first_three_at_most() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut g = settled(None, &ids(&["a", "b", "c", "d"]));
        for (k, id) in ["a", "b", "c", "d"].iter().enumerate() { g.grades.insert(id.to_string(), 0); g.new.insert(id.to_string(), New { order: k as u64, used: 0 }); }
        let g = settled(Some(g), &ids(&["a", "b", "c", "d"]));
        assert_eq!((g.grades["a"], g.grades["b"], g.grades["c"], g.grades["d"]), (7, 0, 0, 0), "the oldest goes");
        assert_eq!(g.next, 4, "the next comes after the newest");
        let mut g = g;
        g.new.get_mut("c").unwrap().used = NEW_FOR_SECS - 1;
        assert_eq!(settled(Some(g.clone()), &ids(&["a", "b", "c", "d"])).grades["c"], 0);
        g.new.get_mut("c").unwrap().used = NEW_FOR_SECS;
        assert_eq!(settled(Some(g), &ids(&["a", "b", "c", "d"])).grades["c"], 7);
    }
    #[test]
    fn a_theme_names_itself_in_a_language() {
        let v: Value = serde_json::from_str(r#"{"name": "Rose", "names": {"ko": "Rose in ko", "fr": ""}}"#).unwrap();
        assert_eq!(own_name(&v, "ko").as_deref(), Some("Rose in ko"));
        assert_eq!(own_name(&v, "fr").as_deref(), Some("Rose"), "an empty name is no name");
        assert_eq!(own_name(&v, "en").as_deref(), Some("Rose"));
        assert_eq!(own_name(&serde_json::json!({}), "ko"), None, "then the folder name");
    }
    #[test]
    fn the_default_is_in_the_program_and_dark_is_an_add_on() {
        let d = scratch("seed");
        assert!(Theme::load(&d, DEFAULT).is_some_and(|t| t.gap > 0.0 && t.radius > 0.0 && t.border_width > 0.0));
        assert!(Theme::load(&d, "dark").is_none(), "nothing but the default before it is put there");
        crate::addons::install_bundled(&d);
        let dark = Theme::load(&d, "dark").unwrap();
        assert_ne!(dark.surface_top, Theme::load(&d, DEFAULT).unwrap().surface_top);
        assert_eq!(dark.border_width, 1.0);
        let ids: Vec<String> = list(&d).into_iter().map(|x| x.0).collect();
        assert_eq!(ids, vec!["light", "dark", "flat", "wada-sanzo"], "by first grade (3, 4, 5, 7); the default is not offered");
        assert_eq!(list(&d)[1].1, "Dark", "the name in the theme file");
        assert_eq!(load_active(&d).name, FIRST, "before a theme is chosen");
    }
    #[test]
    fn a_change_lies_over_the_theme_and_a_new_theme_keeps_it() {
        let d = scratch("set");
        crate::addons::install_bundled(&d);
        set(&d, "flat", "frame", "radius", 6.0.into()).unwrap();
        set(&d, "flat", "base", "font", "Noto Sans".into()).unwrap();
        let t = Theme::load(&d, "flat").unwrap();
        assert_eq!((t.radius, t.font.as_str()), (6.0, "Noto Sans"));
        assert_eq!(t.value("radius"), Value::from(6.0));
        fs::write(folder(&d, "flat").join("theme.json"), r#"{"format": 1, "name": "Flat", "names": {"ko": "Flat in ko", "fr": "Plat"}}"#).unwrap();
        let id = save_as_in(&d, "flat", "ÄÖ", "en").unwrap();
        assert_eq!(id, "theme");
        let read = |id: &str| -> Value { serde_json::from_str(&fs::read_to_string(folder(&d, id).join("theme.json")).unwrap()).unwrap() };
        assert_eq!((read(&id)["name"].as_str(), read(&id)["names"]["ko"].as_str()), (Some("ÄÖ"), Some("Flat in ko")), "in English, only the English name");
        let ko = save_as_in(&d, "flat", "Mine in ko", "ko").unwrap();
        assert_eq!(ko, "mine-in-ko");
        assert_eq!((read(&ko)["name"].as_str(), read(&ko)["names"]["ko"].as_str(), read(&ko)["names"]["fr"].as_str()), (Some("Flat"), Some("Mine in ko"), Some("Plat")), "in Korean, only the Korean name");
        fs::remove_dir_all(folder(&d, &ko)).unwrap();
        fs::write(folder(&d, "flat").join("theme.json"), r#"{"format": 1, "name": "Flat"}"#).unwrap();
        let ko = save_as_in(&d, "flat", "Mine in ko", "ko").unwrap();
        assert_eq!(read(&ko)["names"]["ko"].as_str(), Some("Mine in ko"), "names made when the theme had none");
        fs::remove_dir_all(folder(&d, &ko)).unwrap();
        assert_eq!(save_as(&d, "flat", "Flat Two").unwrap(), "flat-two");
        let mine = Theme::load(&d, &id).unwrap();
        assert_eq!((mine.radius, mine.font.as_str()), (6.0, "Noto Sans"));
        reset(&d, "flat").unwrap();
        assert_eq!(Theme::load(&d, "flat").unwrap().radius, 0.0);
        assert_eq!(Theme::load(&d, &id).unwrap().radius, 6.0, "the new theme keeps what it was made with");
        for (_, _, key, _) in FIELDS { assert!(!mine.value(key).is_null(), "{key}"); }
    }
    #[test]
    fn deleting_the_folder_removes_the_theme_and_it_stays_deleted() {
        let d = scratch("gone");
        crate::addons::install_bundled(&d);
        save_active(&d, "dark").unwrap();
        fs::write(folder(&d, "dark").join("settings.json"), r#"{"frame":{"gap":40}}"#).unwrap();
        assert_eq!(load_active(&d).name, "dark");
        assert_eq!(load_active(&d).gap, 40.0, "its settings lie over it");
        fs::remove_dir_all(folder(&d, "dark")).unwrap();
        assert_eq!(load_active(&d).name, FIRST, "back to the first theme");
        assert!(!list(&d).iter().any(|x| x.0 == "dark"));
        crate::addons::install_bundled(&d);
        assert!(!folder(&d, "dark").exists(), "a deleted one does not come back at the next start");
    }
    #[test]
    fn someone_elses_theme_is_found_and_bad_ones_are_not() {
        let d = scratch("other");
        let put = |id: &str, text: &str| { fs::create_dir_all(folder(&d, id)).unwrap(); fs::write(folder(&d, id).join("theme.json"), text).unwrap(); };
        put("sea", r##"{"format":1,"base":{"background":"#001122"},"later":{"unknown":1}}"##);
        put("broken", "{ not json");
        fs::create_dir_all(folder(&d, "empty")).unwrap();
        let ids: Vec<String> = list(&d).into_iter().map(|x| x.0).collect();
        assert_eq!(ids, vec!["sea"], "a name that is its folder's when it has none; unreadable ones are left out");
        assert_eq!(Theme::load(&d, "sea").unwrap().panel, parse_hex("#001122").unwrap());
        assert!(Theme::load(&d, "broken").is_none());
        assert!(Theme::load(&d, "../sea").is_none(), "an id stays inside the folder");
        fs::remove_dir_all(folder(&d, "sea")).unwrap();
        assert_eq!(list(&d).into_iter().map(|x| x.0).collect::<Vec<_>>(), vec![DEFAULT], "with no theme at all, the default");
        assert_eq!(load_active(&d).name, DEFAULT);
    }
    #[test]
    fn the_guide_names_every_key_the_program_reads() {
        for key in ["background", "surface", "text", "accent", "outer", "gap", "pad", "radius", "border_width", "shadow_size", "joint_width", "joint_show", "surface_top", "surface_bottom", "panel", "bar_top", "bar_bottom", "front_top", "front_bottom", "border", "front_border", "tab_front", "shadow", "shared", "wall", "edge", "shadow_drop", "back_lift", "border_light", "border_shade", "bar_gloss", "bar_shine", "bar_shade", "surface_light", "surface_vignette", "panel_light", "panel_shade", "window_opacity", "panel_opacity", "back_opacity", "glass_blur", "dock_refraction"] {
            assert!(include_str!("../../../addons/themes/README.md").contains(&format!("`{key}`")), "{key} is not in addons/themes/README.md");
            assert!(DEFAULT_TEXT.contains(&format!("\"{key}\"")), "{key} is not in the default theme");
        }
    }
    #[test]
    fn palette_names_and_bad_values() {
        let t = Theme::parse("x", r##"{"palette":{"sky":"#102030"},"base":{"background":"sky","text":"no-such"},"frame":{"gap":12,"radius":-3,"shadow":"#00000080"}}"##).unwrap();
        assert_eq!(t.panel, parse_hex("#102030").unwrap());
        assert_eq!(t.ink, bytes(parse_hex("#4c4f69").unwrap()), "a bad colour takes the default");
        assert_eq!(t.gap, 12.0);
        assert_eq!(t.radius, 0.0, "a bad number takes the default");
        assert!((t.shadow[3] - 0.502).abs() < 0.01);
        assert!(Theme::parse("x", "{ not json").is_none());
    }
    #[test]
    fn joint_lines_default_to_2px_always_and_can_be_set() {
        let t = Theme::parse("x", "{}").unwrap();
        assert_eq!((t.joint_width, t.joint_show), (2.0, JointShow::Always));
        let b = Theme::parse(DEFAULT, DEFAULT_TEXT).unwrap();
        assert_eq!((b.joint_width, b.joint_show), (2.0, JointShow::Always));
        let a = Theme::parse("x", r#"{"frame":{"joint_width":1,"joint_show":"active"}}"#).unwrap();
        assert_eq!((a.joint_width, a.joint_show), (1.0, JointShow::Active));
        assert_eq!(Theme::parse("x", r#"{"frame":{"joint_show":"never"}}"#).unwrap().joint_show, JointShow::Never);
        assert_eq!(Theme::parse("x", r#"{"frame":{"joint_show":"what"}}"#).unwrap().joint_show, JointShow::Always);
    }
    #[test]
    fn when_joint_lines_show() {
        assert!(JointShow::Always.visible(false));
        assert!(JointShow::Active.visible(true) && !JointShow::Active.visible(false));
        assert!(!JointShow::Never.visible(true));
    }
    #[test]
    fn premultiplying() {
        assert_eq!(premultiplied([1.0, 0.5, 0.0, 0.5]), [0.5, 0.25, 0.0, 0.5]);
    }
}
