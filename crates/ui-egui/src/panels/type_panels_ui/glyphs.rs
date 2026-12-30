//! The Glyphs panel body: the framework's `GlyphsPanel` over PhotoCraft's text engine.

use std::hash::{Hash, Hasher};

use craft::font_manager::glyphs::{CATEGORIES, GlyphCell, GlyphSource, GlyphsPanel, RecentGlyph};
use craft::ui::contract::Bind;
use serde_json::json;

use super::run;
use crate::PhotocraftApp;
use crate::type_tool;

/// The glyph cells of the shared text engine. It holds no lock between calls.
pub(crate) struct PhotoGlyphs;

/// The style of `family`'s named face `style`, as the engine's face lookup takes it.
fn char_style_for(family: &str, style: &str) -> photocraft_doc::text::CharStyle {
    let mut st = photocraft_doc::text::CharStyle { font_family: family.into(), ..Default::default() };
    photocraft_engine::type_cmds::apply_char_props(&mut st, &json!({ "fontStyle": style }));
    st
}

/// Whether `c` belongs to the panel's `category` (a [`CATEGORIES`] id).
fn in_category(c: char, category: &str) -> bool {
    let u = c as u32;
    match category {
        "Latin" => ["Basic Latin", "Latin 1", "Latin Extended-A", "Latin Extended-B"].iter().any(|name| photocraft_text::glyphs::in_category(c, name)),
        "Letterlike Symbols" => (0x2100..=0x214F).contains(&u),
        "Superscripts and Subscripts" => (0x2070..=0x209F).contains(&u) || matches!(u, 0xB9 | 0xB2 | 0xB3),
        // Alternates belong to a text selection's glyph, which the engine does not list per face.
        "Alternates for Selection" => false,
        other => photocraft_text::glyphs::in_category(c, other),
    }
}

impl GlyphSource for PhotoGlyphs {
    /// The face's mapped characters in the category. The entire font also has every other glyph but glyph 0: the
    /// spaces with a glyph of their own as characters, then the glyphs text has no character for, by id (#30302).
    fn cells(&self, family: &str, style: &str, category: &str) -> Vec<GlyphCell> {
        let st = char_style_for(family, style);
        let mut eng = photocraft_text::shared().lock().unwrap_or_else(|e| e.into_inner());
        let mut chars = eng.fonts.charmap_for_style(&st);
        if category != CATEGORIES[0] {
            drop(eng);
            return chars.into_iter().filter(|c| in_category(*c, category)).map(GlyphCell::Char).collect();
        }
        let unlisted = photocraft_text::glyphs::unlisted_glyphs(&mut eng, &st);
        drop(eng);
        chars.extend(unlisted.iter().filter_map(|(_, c)| *c));
        chars.sort_unstable();
        let unencoded = unlisted.into_iter().filter(|(_, c)| c.is_none()).map(|(id, _)| GlyphCell::Glyph(id));
        chars.into_iter().map(GlyphCell::Char).chain(unencoded).collect()
    }

    fn glyph(&self, family: &str, style: &str, cell: GlyphCell, px: u32) -> Option<egui::ColorImage> {
        let st = char_style_for(family, style);
        let (n, alpha) = {
            let mut eng = photocraft_text::shared().lock().unwrap_or_else(|e| e.into_inner());
            match cell {
                GlyphCell::Char(c) => photocraft_text::glyphs::preview(&mut eng, &st, c, px),
                GlyphCell::Glyph(id) => photocraft_text::glyphs::preview_glyph(&mut eng, &st, id, px)?,
                _ => return None,
            }
        };
        if n == 0 {
            return None;
        }
        let pixels: Vec<u8> = alpha.iter().flat_map(|a| [255, 255, 255, *a]).collect();
        Some(egui::ColorImage::from_rgba_unmultiplied([n as usize, n as usize], &pixels))
    }

    fn ready(&self) -> bool {
        photocraft_text::try_shared().is_some()
    }

    fn revision(&self) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (photocraft_text::fonts::shared_generation(), photocraft_text::served::generation()).hash(&mut hasher);
        hasher.finish()
    }
}

/// What the panel shows of the app: its font, whether a glyph has somewhere to go, and the recent glyphs,
/// which also change without a command.
pub(crate) fn panel_key(app: &PhotocraftApp) -> ((String, String), bool, &[RecentGlyph]) {
    (face(app), can_insert(app), &app.ui.type_panels.glyph_settings.recent)
}

/// The family and style of `st`, as the panel names them.
fn font_of(st: &photocraft_doc::text::CharStyle) -> (String, String) {
    let family = if st.font_family.is_empty() { photocraft_text::fonts::DEFAULT_FAMILY } else { &st.font_family };
    (family.into(), type_tool::selected_style(st))
}

/// Font family and style the panel shows: a choice made during the running text edit, else the font at the
/// caret or the selection's start, else the first one of the type layer a choice would change, else the Type tool's.
/// The style is the face's own name, never translated: a choice hands it to the engine.
fn face(app: &PhotocraftApp) -> (String, String) {
    face_named(app, &mut font_of)
}

/// [`face`], with `name` giving the family and style a text style has.
fn face_named(app: &PhotocraftApp, name: &mut impl FnMut(&photocraft_doc::text::CharStyle) -> (String, String)) -> (String, String) {
    if let (Some(ed), Some((session, face))) = (&app.ui.text_edit, &app.ui.type_panels.glyph_edit_face)
        && ed.session == *session
    {
        return face.clone();
    }
    if let Some((st, _)) = type_tool::styles_at(app) {
        return name(&st);
    }
    let or = |name: &str, default: &str| if name.is_empty() { default.to_string() } else { name.to_string() };
    let tool = &app.ui.tool_options;
    (or(&tool.type_font, photocraft_text::fonts::DEFAULT_FAMILY), or(&tool.type_style, "Regular"))
}

/// Applies a font chosen in the panel, `was` being the face it showed before: to the selected type layers as one
/// history state, which new type keeps too, or without one to the Type tool (#30291). While text is edited it only
/// changes what the panel shows.
fn choose_face(app: &mut PhotocraftApp, was: &(String, String), (family, mut style): (String, String)) {
    if family != was.0 {
        photocraft_text::served::request(&family);
    }
    if let Some(ed) = &app.ui.text_edit {
        // The panel keeps the style's name when the family changes; a glyph must not take one the family has not.
        let styles = type_tool::styles_unless_scanning(&family);
        if !styles.contains(&style)
            && let Some(other) = styles.iter().find(|s| *s == "Regular").or(styles.first())
        {
            style.clone_from(other);
        }
        app.ui.type_panels.glyph_edit_face = Some((ed.session.clone(), (family, style)));
        return;
    }
    // Only what was chosen: the layers keep the other, which can differ from layer to layer.
    let mut props = json!({});
    if family != was.0 {
        props["font"] = json!(family);
    }
    if style != was.1 {
        props["fontStyle"] = json!(style);
    }
    if props == json!({}) {
        return;
    }
    if type_tool::formatting_params(app).is_none() {
        type_tool::apply_defaults(app, &props);
        return;
    }
    if let Err(e) = type_tool::apply_to_target(app, props) {
        app.ui.status = e;
        app.ui.status_error = true;
    }
}

/// Only an open text edit in the active document takes a glyph (#30282).
fn can_insert(app: &PhotocraftApp) -> bool {
    app.ui.text_edit.is_some() && !type_tool::edit_is_elsewhere(app)
}

/// The `glyphs` registry body.
pub(crate) fn body(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let was = face(app);
    let (mut family, mut style) = was.clone();
    let can = can_insert(app);
    let families = type_tool::families_unless_scanning();
    let styles = type_tool::styles_unless_scanning(&family);
    let out =
        GlyphsPanel::new(tl!("Glyphs"), &PhotoGlyphs, Bind::bound(&mut family), Bind::bound(&mut style), Bind::bound(&mut app.ui.type_panels.glyph_settings))
            .families(&families)
            .styles(&styles)
            .can_insert(can)
            .show(ui);
    if out.font_changed {
        let mut fonts = type_tool::font_state(app);
        fonts.settings.note_recent(&family);
        type_tool::finish_font_state(app, fonts);
        choose_face(app, &was, (family, style));
    }
    match out.activated {
        Some(GlyphCell::Char(c)) => {
            let recent_font = out.font.as_ref().filter(|_| out.recent).map(|font| (font.family.as_str(), font.style.as_str()));
            insert(app, &c.to_string(), recent_font);
        }
        // An insertion takes a character, and this glyph has none that text can hold.
        Some(GlyphCell::Glyph(_)) => {
            app.ui.status_error = true;
            app.ui.status = tl!("This glyph has no character that can be inserted into text").into();
        }
        _ => {}
    }
}

/// A glyph matching the first run inherits its settings, including a weight slider value. Over several fonts a
/// grid glyph also inherits the first run's font (#30288). A recent glyph keeps its own font (#30286).
fn brings_font(
    app: &PhotocraftApp,
    (family, style): (&str, &str),
    recent: bool,
    name: &mut impl FnMut(&photocraft_doc::text::CharStyle) -> (String, String),
) -> bool {
    let mut fonts = styles_replaced(app).into_iter().map(|st| name(&st));
    fonts.next().is_some_and(|first| (first.0.as_str(), first.1.as_str()) != (family, style) && (recent || fonts.all(|other| other == first)))
}

/// `name`, asked once for each font: the same family, face name, PostScript name and slant give the one answer it gave
/// first (what [`font_of`] reads of a style is only these four).
fn resolved_once(
    mut name: impl FnMut(&photocraft_doc::text::CharStyle) -> (String, String),
) -> impl FnMut(&photocraft_doc::text::CharStyle) -> (String, String) {
    type Key = (String, String, Option<String>, bool);
    let mut seen: Vec<(Key, (String, String))> = Vec::new();
    move |st| {
        let key = (st.font_family.clone(), st.font_style.clone(), st.postscript_name.clone(), st.italic);
        if let Some((_, known)) = seen.iter().find(|(k, _)| *k == key) {
            return known.clone();
        }
        let known = name(st);
        seen.push((key, known.clone()));
        known
    }
}

/// The styles of the runs a glyph inserted now replaces: those of the selection; at a caret the one before it, at the
/// start the one after it, as `type.insertText` takes them.
fn styles_replaced(app: &PhotocraftApp) -> Vec<photocraft_doc::text::CharStyle> {
    let Some(text) = type_tool::target_text(app) else { return Vec::new() };
    let len = text.text.len();
    let byte = |chars: usize| text.text.char_indices().nth(chars).map_or(len, |(at, _)| at);
    let (a, b) = app.ui.text_edit.as_ref().map_or((len, len), |ed| (byte(ed.caret.min(ed.anchor)), byte(ed.caret.max(ed.anchor))));
    let (a, b) = if a < b { (a, b) } else { (a.saturating_sub(1), a.max(1)) };
    let mut end = 0;
    text.char_runs()
        .into_iter()
        .filter_map(|run| {
            let start = end;
            end += run.len;
            // Empty text has one empty run: the style of what is typed first.
            (len == 0 || (start < b && end > a)).then_some(run.style)
        })
        .collect()
}

/// Inserts `g` into the open text edit, replacing the selection. It uses the recent glyph's own font or the panel's
/// font where [`brings_font`] says so, and takes the size, baseline shift and character toggles set at a bare caret.
pub(crate) fn insert(app: &mut PhotocraftApp, g: &str, recent_font: Option<(&str, &str)>) -> bool {
    let Some(ed) = app.ui.text_edit.as_ref().filter(|_| !type_tool::edit_is_elsewhere(app)) else { return false };
    // One resolution per font: the style names depend on whether the font engine is free, which can change in between.
    let mut name = resolved_once(font_of);
    let panel_font;
    let (family, style) = if let Some(font) = recent_font {
        font
    } else {
        panel_font = face_named(app, &mut name);
        (panel_font.0.as_str(), panel_font.1.as_str())
    };
    let (a, b) = (ed.caret.min(ed.anchor), ed.caret.max(ed.anchor));
    // A glyph in a text edit is part of the edit's one state, named like typing (#30295).
    let mut p = json!({ "layer": ed.layer, "text": g, "range": [a, b], "coalesce": ed.session, "label": "Edit Type Layer" });
    if brings_font(app, (family, style), recent_font.is_some(), &mut name) {
        p["font"] = json!(family);
        p["fontStyle"] = json!(style);
    }
    if let Some(settings) = type_tool::insertion_style::pending_settings(app) {
        p["style"] = settings;
    }
    let Some(r) = run(app, "type.insertText", p) else { return false };
    if let (Some(e), Some(c)) = (app.ui.text_edit.as_mut(), r["caret"].as_u64()) {
        e.caret = c as usize;
        e.anchor = e.caret;
    }
    true
}

#[cfg(test)]
#[path = "glyphs_insert_font_tests.rs"]
mod insert_font_tests;

#[cfg(test)]
#[path = "glyphs_font_choice_tests.rs"]
mod font_choice_tests;

#[cfg(test)]
#[path = "glyphs_scale_tests.rs"]
mod scale_tests;

#[cfg(test)]
#[path = "glyphs_unencoded_tests.rs"]
mod unencoded_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of_active(app: &PhotocraftApp) -> String {
        let st = app.session.active().unwrap();
        let Some(photocraft_doc::LayerContent::Text(t)) = st.active_layer.and_then(|id| st.doc.layer(id)).map(|l| &l.content) else { panic!("not text") };
        t.text.clone()
    }

    #[test]
    fn glyph_insertion_and_recent() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 300, "height": 120, "background": "white"})).unwrap();
        app.run("type.create", json!({"x": 10, "y": 60, "text": "ab"})).unwrap();
        app.sync_views();
        let layer = app.session.active().unwrap().active_layer.unwrap().0;
        app.ui.text_edit = Some(crate::state::TextEdit {
            layer,
            document: None,
            caret: 2,
            anchor: 2,
            session: "glyphs".into(),
            created: false,
            mask: false,
            mask_start_mode: None,
        });
        assert!(insert(&mut app, "→", None));
        assert!(insert(&mut app, "€", None));
        assert_eq!(text_of_active(&app), "ab→€");
        assert_eq!(app.ui.text_edit.as_ref().map(|e| (e.caret, e.anchor)), Some((4, 4)));
        app.ui.text_edit = None;
        assert!(!insert(&mut app, "!", None));
        assert_eq!(text_of_active(&app), "ab→€");
    }
}

#[cfg(test)]
#[path = "glyphs_outside_edit_tests.rs"]
mod outside_edit_tests;

#[cfg(test)]
#[path = "glyphs_recent_font_tests.rs"]
mod recent_font_tests;

#[cfg(test)]
#[path = "glyphs_history_tests.rs"]
mod history_tests;
