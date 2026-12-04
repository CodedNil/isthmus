use crate::{
    app::{Background, CantusApp},
    catalog::AppCatalog,
    config::SearchProvider,
    interaction::key,
    platform::{self, DesktopApp},
    render::{
        GAP, PADDING, TEXT_COLOR, TEXT_HEADING, TEXT_SMALL, TEXT_TITLE, UNIT, UiContext,
        sdf::{deform, glass, presence},
    },
    timer::{self, Request},
};
use fend_core::Context;
use isthmus::prelude::*;
use isthmus_2d::prelude::*;
use reqwest::{Client, Response, StatusCode, header::USER_AGENT};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    ops::Range,
    slice::SliceIndex,
    sync::OnceLock,
    time::{Duration, Instant},
};
use tokio::time::sleep;
use unicode_segmentation::UnicodeSegmentation;

const PANEL_WIDTH: f32 = 520.0;
const ROW_HEIGHT: f32 = UNIT * 12.0;
const HEADER_HEIGHT: f32 = ROW_HEIGHT + PADDING;
pub const CORNER_RADIUS: f32 = HEADER_HEIGHT * 0.5;
pub const MAX_VISIBLE: usize = 8;

/// Side of the square icon tile at the left of every row.
const ICON_SIZE: f32 = 32.0;
/// Grey shared by icons, badge outlines and the magnifier.
const ICON_COLOR: Vec3 = Vec3::splat(0.58);
const ACCENT_COLOR: Vec3 = vec3(0.44, 0.40, 0.80);
/// Dimmer grey for badges, placeholders and detail text.
const MUTED_COLOR: Vec3 = Vec3::new(0.52, 0.55, 0.64);
const CALCULATOR_ICON: u32 = 1;
const SEARCH_ICON: u32 = 2;
const TIMER_ICON: u32 = 3;
/// Confidence of a calculation result; an exact app name still wins.
const ANSWER_CONFIDENCE: f32 = 0.9;

/// Coverage of a magnifying glass centered on the origin.
fn magnifier_icon(point: Vec2) -> f32 {
    Shape::circle(Vec2::ZERO, 6.2).stroke(2.1).union(Shape::segment(vec2(4.6, 4.6), vec2(8.8, 8.8), 2.1)).fill_at(point)
}

/// Colour of the calculator badge shown beside a fend answer.
fn calculator_icon(point: Vec2) -> Vec4 {
    let badge = Shape::rounded_rect(Vec2::splat(26.0), 9.0).fill_at(point);
    let equals = Shape::segment(vec2(-4.3, 0.0), vec2(4.3, 0.0), 2.2).fill_at(vec2(point.x, point.y.abs() - 3.1));
    ACCENT_COLOR.lerp(Vec3::splat(0.96), equals).extend(badge)
}

/// Coverage of a clock face centered on the origin.
fn timer_icon(point: Vec2) -> f32 {
    let face = Shape::circle(Vec2::ZERO, 7.0).stroke(1.8);
    let hands = Shape::segment(Vec2::ZERO, vec2(0.0, -4.2), 1.4).union(Shape::segment(Vec2::ZERO, vec2(3.2, 1.6), 1.4));
    face.union(hands).fill_at(point)
}

/// "↵" or "⇧" glyph coverage, drawn around the origin.
fn key_glyph(point: Vec2, shift: bool) -> f32 {
    if shift {
        Shape::segment(vec2(0.0, -4.0), vec2(-3.4, 0.2), 1.6)
            .union(Shape::segment(vec2(0.0, -4.0), vec2(3.4, 0.2), 1.6))
            .union(Shape::segment(vec2(0.0, -0.6), vec2(0.0, 4.0), 1.6))
            .fill_at(point)
    } else {
        Shape::segment(vec2(3.4, -3.6), vec2(3.4, 1.8), 1.6)
            .union(Shape::segment(vec2(3.4, 1.8), vec2(-2.6, 1.8), 1.6))
            .union(Shape::segment(vec2(-2.6, 1.8), vec2(0.2, -0.8), 1.6))
            .union(Shape::segment(vec2(-2.6, 1.8), vec2(0.2, 4.4), 1.6))
            .fill_at(point)
    }
}

fn action_badge(point: Vec2, half_size: f32, shift: bool) -> Vec4 {
    if half_size <= 0.0 {
        return Vec4::ZERO;
    }
    let sample = Shape::rounded_rect(Vec2::splat(half_size * 2.0), 6.0).sample_at(point);
    let (body, edge) = (sample.fill(), sample.band(-0.65..0.65));
    let glyph = if shift {
        key_glyph(point - vec2(5.0, 0.0), true).max(key_glyph(point + vec2(5.0, 0.0), false))
    } else {
        key_glyph(point, false)
    };
    let color = Vec3::splat(0.27).lerp(ICON_COLOR, edge).lerp(TEXT_COLOR, glyph);
    color.extend(body.max(edge).max(glyph))
}

/// Slices text safely; a stale offset gives an empty string.
fn slice(text: &str, range: impl SliceIndex<str, Output = str>) -> &str {
    text.get(range).unwrap_or_default()
}

#[derive(Default)]
struct TextField {
    pub text: String,
    /// Byte offset of the caret, and of the other end of the selection.
    cursor: usize,
    anchor: usize,
    /// Time of the last edit, for the caret blink.
    edited_at: Option<Instant>,
}

impl TextField {
    fn selection(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }

    fn set_cursor(&mut self, index: usize, select: bool) {
        self.cursor = self
            .text
            .grapheme_indices(true)
            .map(|(offset, _)| offset)
            .find(|&offset| offset >= index)
            .unwrap_or(self.text.len());
        if !select {
            self.anchor = self.cursor;
        }
        self.edited_at = Some(Instant::now());
    }

    /// Where the caret lands moving one character in `forward`'s direction.
    fn step(&self, forward: bool) -> usize {
        if forward {
            self.cursor + slice(&self.text, self.cursor..).graphemes(true).next().map_or(0, str::len)
        } else {
            self.cursor - slice(&self.text, ..self.cursor).graphemes(true).next_back().map_or(0, str::len)
        }
    }

    fn insert(&mut self, insertion: &str) {
        let range = self.selection();
        let remaining =
            64usize.saturating_sub(self.text.chars().count() - slice(&self.text, range.clone()).chars().count());
        let insertion =
            slice(insertion, ..insertion.char_indices().nth(remaining).map_or(insertion.len(), |(end, _)| end));
        self.text.replace_range(range.clone(), insertion);
        self.set_cursor(range.start + insertion.len(), false);
    }

    /// Deletes the selection, or one character in `forward`'s direction.
    fn erase(&mut self, forward: bool) {
        if self.selection().is_empty() {
            self.set_cursor(self.step(forward), true);
        }
        self.insert("");
    }

    /// Moves the caret, collapsing the selection unless `select` extends it.
    fn move_cursor(&mut self, forward: bool, select: bool) {
        let range = self.selection();
        let target = if select || range.is_empty() {
            self.step(forward)
        } else if forward {
            range.end
        } else {
            range.start
        };
        self.set_cursor(target, select);
    }
}

#[derive(Default)]
pub struct LauncherState {
    pub open: bool,
    pub session: u64,
    field: TextField,
    entries: Vec<Entry>,
    /// The highlighted entry, which enter acts on.
    pub selected: usize,
    /// Text for the platform layer to copy.
    pub pending_copy: Option<String>,
    /// Timer request for the app to apply.
    pub pending_timer: Option<Request>,
    calc: Context,
    catalog: AppCatalog,
    background: Option<Background>,
    icons: HashMap<String, Option<Image>>,
    icon_requests: HashSet<String>,
    icon_revision: u64,
    providers: Vec<SearchEngine>,
}

struct SearchEngine {
    config: SearchProvider,
    label: String,
    icon: Option<Image>,
}

enum Entry {
    Answer(String),
    App(usize),
    Search { provider: usize, query: String },
    Timer { request: Request, label: String },
}

#[derive(Default)]
struct EntryView<'entry> {
    identity: u64,
    image: Option<&'entry Image>,
    icon_kind: u32 = SEARCH_ICON,
    name: &'entry str,
    detail: &'entry str,
    action: &'static str = "Open",
    alternate: Option<&'entry str>,
}

impl LauncherState {
    pub(crate) fn new(background: &Background, providers: impl IntoIterator<Item = SearchProvider>) -> Self {
        let calc = calculator(&background.http);
        let providers = providers
            .into_iter()
            .map(|config| SearchEngine { label: format!("Search with {}", config.name), config, icon: None })
            .collect::<Vec<_>>();
        platform::start_app_catalog(&background.updater);
        for (index, provider) in providers.iter().enumerate() {
            let config = provider.config.clone();
            let http = background.http.clone();
            background.spawn_update(async move {
                let icon = load_provider_icon(&http, &config, &ICON_RETRY_DELAYS).await?;
                Some(move |app: &mut CantusApp| app.launcher.providers[index].icon = Some(icon))
            });
        }
        Self { calc, providers, background: Some(background.clone()), ..Default::default() }
    }

    pub fn toggle(&mut self) {
        self.session = self.session.wrapping_add(1);
        self.open = !self.open;
        self.edit(|field| *field = TextField::default());
    }

    fn app(&self, entry: &Entry) -> Option<&DesktopApp> {
        if let Entry::App(index) = entry { Some(&self.catalog.apps[*index]) } else { None }
    }

    /// Swaps in new app metadata, keeping the highlighted app.
    pub(crate) fn set_catalog(&mut self, catalog: AppCatalog) {
        let selected = self.entries.get(self.selected).and_then(|entry| self.app(entry)).map(|app| app.id.clone());
        self.catalog = catalog;
        let sources: HashSet<_> = self.catalog.apps.iter().filter_map(|app| app.icon.as_ref()).collect();
        self.icons.retain(|source, _| sources.contains(source));
        self.rebuild_entries();
        self.refresh_icons();
        if let Some(id) = selected {
            self.selected = self
                .entries
                .iter()
                .position(|entry| self.app(entry).is_some_and(|app| app.id == id))
                .unwrap_or_default();
        }
    }

    fn request_visible_icons(&mut self) {
        let Some(background) = self.background.as_ref().filter(|_| self.open) else {
            return;
        };
        let sources: Vec<_> = self
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::App(index) => self.catalog.apps[*index].icon.as_ref(),
                Entry::Answer(_) | Entry::Search { .. } | Entry::Timer { .. } => None,
            })
            .filter(|source| self.icon_requests.insert((*source).clone()))
            .cloned()
            .collect();
        if sources.is_empty() {
            return;
        }
        let revision = self.icon_revision;
        background.spawn_update(async move {
            let icons = platform::load_desktop_icons(sources).await;
            Some(move |app: &mut CantusApp| {
                if app.launcher.icon_revision == revision {
                    app.launcher.icons.extend(icons);
                }
            })
        });
    }

    /// Reloads visible icons in the background.
    pub(crate) fn refresh_icons(&mut self) {
        self.icon_revision = self.icon_revision.wrapping_add(1);
        self.icon_requests.clear();
        self.request_visible_icons();
    }

    /// Runs one edit against the search field, then re-runs the query.
    fn edit(&mut self, edit: impl FnOnce(&mut TextField)) {
        edit(&mut self.field);
        self.refresh_matches();
    }

    pub(crate) fn input(&mut self, key: &str, shift: bool, control: bool) -> bool {
        if !self.open {
            return false;
        }
        match key {
            "Escape" => self.open = false,
            "Enter" => self.activate(self.selected, shift),
            "ArrowUp" | "ArrowDown" => self.move_selection(if key == "ArrowUp" { -1 } else { 1 }),
            "Backspace" | "Delete" => self.edit(|field| field.erase(key == "Delete")),
            "ArrowLeft" | "ArrowRight" => self.field.move_cursor(key == "ArrowRight", shift),
            "Home" => self.field.set_cursor(0, shift),
            "End" => self.field.set_cursor(self.field.text.len(), shift),
            "a" | "A" if control => {
                self.field.anchor = 0;
                self.field.set_cursor(self.field.text.len(), true);
            }
            "c" | "C" | "x" | "X" if control => {
                self.pending_copy = Some(slice(&self.field.text, self.field.selection()).to_owned());
                if key.eq_ignore_ascii_case("x") {
                    self.edit(|field| field.insert(""));
                }
            }
            _ if !control && key.chars().count() == 1 && !key.chars().any(char::is_control) => {
                self.edit(|field| field.insert(key));
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn paste(&mut self, session: u64, text: &str) {
        if self.open && self.session == session {
            self.edit(|field| field.insert(&text.replace(['\n', '\r'], " ")));
        }
    }

    fn refresh_matches(&mut self) {
        self.rebuild_entries();
        self.request_visible_icons();
    }

    fn rebuild_entries(&mut self) {
        let (provider, query) = Self::search_query(&self.providers, &self.field.text);
        let has_search = provider.is_some() || (!self.providers.is_empty() && !query.is_empty());
        let mut scored = Vec::new();
        if provider.is_none() {
            if let Some((request, confidence)) = timer::parse(query) {
                scored.push((confidence, Entry::Timer { request, label: request.label() }));
            }
            if let Some(answer) = Self::evaluate(&mut self.calc, query) {
                scored.push((ANSWER_CONFIDENCE, Entry::Answer(answer)));
            }
            scored.extend(
                self.catalog
                    .search(query, MAX_VISIBLE)
                    .into_iter()
                    .map(|(index, confidence)| (confidence, Entry::App(index))),
            );
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        self.entries = scored.into_iter().take(MAX_VISIBLE - usize::from(has_search)).map(|(_, entry)| entry).collect();
        if has_search {
            self.entries.push(Entry::Search { provider: provider.unwrap_or_default(), query: query.to_owned() });
        }
        self.selected = 0;
    }

    /// Evaluates the query, ignoring answers that just repeat it.
    fn evaluate(calc: &mut Context, query: &str) -> Option<String> {
        if query.len() < 4 {
            return None;
        }
        let answer = fend_core::evaluate(query, calc).ok()?.get_main_result().to_owned();
        (!answer.is_empty() && answer != query).then_some(answer)
    }

    /// Moves the highlight by `delta` rows, stopping at either end.
    pub fn move_selection(&mut self, delta: i32) {
        self.selected = self.selected.saturating_add_signed(delta as isize).min(self.entries.len().saturating_sub(1));
    }

    /// Runs row `index`'s action, or its alternate when set, then dismisses.
    pub fn activate(&mut self, index: usize, alternate: bool) {
        match self.entries.get(index) {
            Some(Entry::App(index)) => {
                let app = &self.catalog.apps[*index];
                platform::spawn(app.action.as_ref().filter(|_| alternate).map_or(&app.exec, |(_, exec)| exec));
            }
            Some(Entry::Answer(answer)) => self.pending_copy = Some(answer.to_owned()),
            Some(Entry::Timer { request, .. }) => self.pending_timer = Some(*request),
            Some(Entry::Search { provider, query }) => {
                let engine = &self.providers[*provider];
                let encoded = form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>();
                platform::open_url(&engine.config.url.replace("{searchTerms}", &encoded));
            }
            None => return,
        }
        self.open = false;
        self.edit(|field| *field = TextField::default());
    }

    fn search_query<'query>(providers: &[SearchEngine], query: &'query str) -> (Option<usize>, &'query str) {
        let query = query.trim();
        providers
            .iter()
            .enumerate()
            .find_map(|(index, provider)| {
                let alias = provider.config.alias.as_str();
                let rest = query.strip_prefix(alias)?;
                (!alias.is_empty() && (rest.is_empty() || rest.starts_with(char::is_whitespace)))
                    .then(|| (Some(index), rest.trim()))
            })
            .unwrap_or((None, query))
    }

    pub(crate) fn bounds(&self, screen_size: Vec2) -> (Vec2, Vec2) {
        let rows = self.entries.len();
        let height = HEADER_HEIGHT
            + if rows == 0 { 0.0 } else { PADDING * 2.0 + rows as f32 * ROW_HEIGHT + (rows - 1) as f32 * GAP };
        let size = vec2(PANEL_WIDTH, height);
        ((screen_size - size) * 0.5, size)
    }
}

impl LauncherState {
    /// Draws the panel, search field and rows.
    pub fn show(&mut self, context: &mut UiContext) {
        if !self.open {
            return;
        }
        let (origin, size) = self.bounds(context.frame.screen_size);
        let rect = Rect::new(origin, origin + size);
        let panel = Shape::rounded_rect(rect, CORNER_RADIUS);
        let screen = Rect::new(Vec2::ZERO, context.frame.screen_size);
        context.interaction.input_region(screen);
        let backdrop = context.interaction.interact("launcher-backdrop", Shape::rectangle(screen).difference(panel));
        if backdrop.clicked {
            self.open = false;
            return;
        }

        self.show_search(context, rect);
        self.show_entries(context, origin);
    }

    fn show_search(&mut self, context: &mut UiContext, rect: Rect) {
        let (left, right) = (PADDING + 34.0, rect.size().x - PADDING);
        let empty = self.field.text.is_empty();
        let query = if empty { "Search anything…" } else { &self.field.text };
        let line = Line::new(query, TEXT_HEADING, 600.0);
        let elapsed = self.field.edited_at.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
        let blink = (elapsed * 1.4).fract();
        let x_at = |offset: usize| {
            (left + Line::new(slice(&self.field.text, ..offset), TEXT_HEADING, 600.0).text.width).min(right)
        };
        let caret: Vec2 = vec2(x_at(self.field.cursor), blink.smoothstep(0.62, 0.5));
        let anchor = x_at(self.field.anchor);
        let selection: Vec2 = vec2(caret.x.min(anchor), caret.x.max(anchor));

        context
            .frame
            .shader("launcher search")
            .with((caret, selection, rect))
            .shape(|frame| deform(Shape::rounded_rect(rect, CORNER_RADIUS), frame))
            .paint(|_, surface| {
                let point = surface.content - rect.min;
                let mut color = Vec3::splat(0.09)
                    .lerp(ICON_COLOR, magnifier_icon(point - vec2(PADDING + 11.0, HEADER_HEIGHT * 0.5)));

                let selection_width = selection.y - selection.x;
                let highlight = Shape::rounded_rect(vec2(selection_width, 26.0), 3.0)
                    .fill_at(point - vec2(f32::midpoint(selection.x, selection.y), HEADER_HEIGHT * 0.5));
                color = color.lerp(vec3(0.24, 0.28, 0.52), highlight * presence(selection_width));

                let caret_mask = Shape::pill(vec2(1.8, 24.0)).fill_at(point - vec2(caret.x, HEADER_HEIGHT * 0.5));
                color = color.lerp(TEXT_COLOR, caret_mask * caret.y);
                glass(surface, color) * vec4(1.0, 1.0, 1.0, 0.82)
            });
        context.paint_text(
            rect,
            CORNER_RADIUS,
            line.at(rect.min + vec2(left, HEADER_HEIGHT * 0.5)),
            (if empty { MUTED_COLOR } else { TEXT_COLOR }).extend(1.0),
        );
    }

    /// Draws every row and handles its input.
    fn show_entries(&mut self, context: &mut UiContext, origin: Vec2) {
        let width = PANEL_WIDTH - PADDING * 2.0;
        let origin = origin + vec2(PADDING, HEADER_HEIGHT + PADDING);
        let text_left = ROW_HEIGHT * 0.5 + ICON_SIZE * 0.5 + GAP + UNIT;

        let mut activated = None;
        for index in 0..self.entries.len() {
            let top = origin + vec2(0.0, index as f32 * (ROW_HEIGHT + GAP));
            let pill: Rect = Rect::new(top, top + vec2(width, ROW_HEIGHT));
            let entry = match &self.entries[index] {
                Entry::App(index) => {
                    let app = &self.catalog.apps[*index];
                    EntryView {
                        image: app.icon.as_ref().and_then(|source| self.icons.get(source)).and_then(Option::as_ref),
                        identity: key(("app", &app.id)),
                        name: &app.name,
                        detail: &app.comment,
                        alternate: app.action.as_ref().map(|(label, _)| label.as_str()),
                        ..Default::default()
                    }
                }
                Entry::Answer(answer) => EntryView {
                    identity: key(("answer", answer)),
                    icon_kind: CALCULATOR_ICON,
                    name: answer,
                    action: "Copy",
                    ..Default::default()
                },
                Entry::Search { provider, query } => {
                    let engine = &self.providers[*provider];
                    EntryView {
                        identity: key(("search", &engine.config.url, query)),
                        image: engine.icon.as_ref(),
                        name: &engine.label,
                        detail: query,
                        action: "Search",
                        ..Default::default()
                    }
                }
                Entry::Timer { request, label } => EntryView {
                    identity: key("timer"),
                    icon_kind: TIMER_ICON,
                    name: label,
                    action: request.into(),
                    ..Default::default()
                },
            };

            let response = context.interaction.interact(entry.identity, Shape::pill(pill));
            if response.hovered {
                self.selected = index;
            }
            if response.clicked {
                activated = Some(index);
            }

            let mut action_lines = smallvec::SmallVec::<[(Line, Vec2); 4]>::new();
            let mut edge = width - ROW_HEIGHT * 0.5;
            let mut badge = |label: Option<&str>| {
                let Some(label) = label.filter(|_| self.selected == index) else {
                    return Vec2::ZERO;
                };
                let badge = vec2(edge - 13.5, 13.5);
                edge -= 27.0 + GAP;
                let line = Line::new(label, TEXT_SMALL, 600.0);
                let width = if let Some((first, last)) = label.rsplit_once(' ').filter(|_| line.text.width > 100.0) {
                    let first = Line::new(first, TEXT_SMALL, 600.0);
                    let last = Line::new(last, TEXT_SMALL, 600.0);
                    let width = first.text.width.max(last.text.width);
                    action_lines.push((first, vec2(edge, ROW_HEIGHT * 0.5 - 7.0)));
                    action_lines.push((last, vec2(edge, ROW_HEIGHT * 0.5 + 7.0)));
                    width
                } else {
                    let width = line.text.width;
                    action_lines.push((line, vec2(edge, ROW_HEIGHT * 0.5)));
                    width
                };
                edge -= width + GAP * 2.0;
                badge
            };
            let enter_badge: Vec2 = badge(Some(entry.action));
            let alternate_badge: Vec2 = badge(entry.alternate);

            let (name_y, detail_y) =
                if entry.detail.is_empty() { (ROW_HEIGHT * 0.5, 0.0) } else { (ROW_HEIGHT * 0.34, ROW_HEIGHT * 0.68) };
            let name = Line::new(entry.name, TEXT_TITLE, 700.0);
            let detail = Line::new(entry.detail, TEXT_SMALL, 600.0);

            let icon_kind: u32 = if entry.image.is_some() { 0 } else { entry.icon_kind };
            context
                .frame
                .shader("launcher entries")
                .with((icon_kind, enter_badge, alternate_badge, pill))
                .shape(|frame| deform(Shape::pill(pill), frame))
                .paint(|_, surface| {
                    let mut color = Vec3::splat(0.15)
                        .lerp(Vec3::splat(0.235), presence(enter_badge.y))
                        .lerp(Vec3::splat(0.3), (surface.bulge / 8.0).min(1.0));

                    let icon_point = pill.local(surface.pixel) + vec2((pill.size().x - pill.size().y) * 0.5, 0.0);
                    if icon_kind == CALCULATOR_ICON {
                        color = source_over(calculator_icon(icon_point), color.extend(1.0)).truncate();
                    } else if icon_kind == SEARCH_ICON {
                        color = color.lerp(ICON_COLOR, magnifier_icon(icon_point));
                    } else if icon_kind == TIMER_ICON {
                        color = color.lerp(ICON_COLOR, timer_icon(icon_point));
                    }

                    // Draw the key hints in the refracted surface coordinates.
                    let point = surface.content - pill.min;
                    let paint_badge = |color: Vec3, badge: Vec2, shift: bool| {
                        let ink = action_badge(point - vec2(badge.x, ROW_HEIGHT * 0.5), badge.y, shift);
                        source_over(ink, color.extend(1.0)).truncate()
                    };
                    color = paint_badge(color, enter_badge, false);
                    color = paint_badge(color, alternate_badge, true);
                    glass(surface, color) * vec4(1.0, 1.0, 1.0, 0.7)
                });
            if let Some(image) = entry.image {
                let rect: Rect = Rect::from_center_size(top + Vec2::splat(ROW_HEIGHT * 0.5), Vec2::splat(ICON_SIZE));
                let image: &Image = image;
                context
                    .frame
                    .shader("glass image")
                    .with(image)
                    .bounds(rect)
                    .paint(|_, fragment| image.sample(fragment.uv));
            }

            let texts =
                [(name.at(vec2(text_left, name_y)), TEXT_COLOR), (detail.at(vec2(text_left, detail_y)), MUTED_COLOR)]
                    .into_iter()
                    .chain(action_lines.iter().map(|(line, edge)| (line.at(Vec2::ZERO).right(*edge), MUTED_COLOR)));
            for (text, color) in texts {
                context.paint_text(pill, ROW_HEIGHT * 0.5, text.translated(top), color.extend(1.0));
            }
        }
        if let Some(index) = activated {
            self.activate(index, false);
        }
    }
}

const ICON_RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(8)];
const ICON_USER_AGENT: &str = concat!("Cantus/", env!("CARGO_PKG_VERSION"), " (https://github.com/CodedNil/isthmus)");
/// Currency rates relative to USD, read by fend for conversions.
static EXCHANGE_RATES: OnceLock<HashMap<String, f64>> = OnceLock::new();

async fn load_provider_icon(http: &Client, config: &SearchProvider, delays: &[Duration]) -> Option<Image> {
    let mut delays = delays.iter();
    loop {
        let response = async {
            http.get(&config.icon).header(USER_AGENT, ICON_USER_AGENT).send().await?.error_for_status()?.bytes().await
        }
        .await;
        let error = match response {
            Ok(bytes) => {
                return platform::decode_icon(&bytes).or_else(|| {
                    tracing::warn!(provider = %config.name, "Could not decode search provider icon");
                    None
                });
            }
            Err(error) => error,
        };
        let transient = error.status().map_or_else(
            || !error.is_builder() && !error.is_redirect(),
            |status| {
                status.is_server_error()
                    || matches!(status, StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS)
            },
        );
        let Some(delay) = delays.next().filter(|_| transient) else {
            tracing::warn!(provider = %config.name, %error, "Could not download search provider icon");
            return None;
        };
        tracing::debug!(provider = %config.name, %error, "Retrying search provider icon");
        sleep(*delay).await;
    }
}

fn calculator(http: &Client) -> Context {
    let mut calc = Context::new();
    let rates_http = http.clone();
    tokio::spawn(async move {
        #[derive(Deserialize)]
        struct Rates {
            usd: HashMap<String, f64>,
        }
        if let Ok(response) = rates_http
            .get("https://cdn.jsdelivr.net/npm/@fawazahmed0/currency-api@latest/v1/currencies/usd.min.json")
            .send()
            .await
            .and_then(Response::error_for_status)
            && let Ok(rates) = response.json::<Rates>().await
        {
            let rates = rates.usd.into_iter().map(|(code, rate)| (code.to_ascii_uppercase(), rate)).collect();
            let _initialized = EXCHANGE_RATES.set(rates);
        }
    });
    calc.set_exchange_rate_handler_v2(ExchangeRates);
    calc
}

struct ExchangeRates;

impl fend_core::ExchangeRateFnV2 for ExchangeRates {
    fn relative_to_base_currency(
        &self,
        currency: &str,
        _options: &fend_core::ExchangeRateFnV2Options,
    ) -> Result<f64, Box<dyn Error + Send + Sync>> {
        EXCHANGE_RATES
            .get()
            .and_then(|rates| rates.get(currency))
            .copied()
            .ok_or_else(|| "exchange rates not loaded yet".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor};
    use tokio::{
        io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader},
        net::TcpListener,
    };

    #[tokio::test]
    async fn provider_icon_retries_and_decodes_svg() {
        const SVG: &[u8] =
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48"><rect width="48" height="48"/></svg>"#;
        let mut png = Cursor::new(Vec::new());
        let mut ico = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(1, 1).write_to(&mut ico, image::ImageFormat::Ico).unwrap();
        image::DynamicImage::new_rgb8(1, 1).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = SearchProvider {
            name: "Test".into(),
            icon: format!("http://{}/icon", listener.local_addr().unwrap()),
            alias: "!test".into(),
            url: String::new(),
        };
        let server = tokio::spawn(async move {
            for (status, body) in [
                ("503 Service Unavailable", &[][..]),
                ("200 OK", SVG),
                ("200 OK", &b"invalid"[..]),
                ("200 OK", png.get_ref().as_slice()),
                ("200 OK", ico.get_ref().as_slice()),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                let mut user_agent = false;
                loop {
                    line.clear();
                    if reader.read_line(&mut line).await? == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        user_agent |= name.eq_ignore_ascii_case("user-agent") && value.trim() == ICON_USER_AGENT;
                    }
                }
                assert!(user_agent);
                let header =
                    format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                socket.write_all(header.as_bytes()).await.unwrap();
                socket.write_all(body).await.unwrap();
            }
            Ok::<_, io::Error>(())
        });
        let http = Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap();
        let svg = load_provider_icon(&http, &config, &[Duration::ZERO]).await.expect("SVG after retry");
        assert_eq!(svg.size(), [48, 48]);
        assert_eq!(svg.pixels().unwrap()[3], 255);
        assert!(load_provider_icon(&http, &config, &[]).await.is_none());
        assert!(load_provider_icon(&http, &config, &[]).await.is_some());
        assert!(load_provider_icon(&http, &config, &[]).await.is_some());
        server.await.unwrap().unwrap();
    }

    #[test]
    fn search_rows_capture_the_query_for_display_and_activation() {
        let mut launcher = LauncherState {
            providers: ["!g", "!gh"]
                .map(|alias| SearchEngine {
                    config: SearchProvider {
                        alias: alias.into(),
                        name: String::new(),
                        icon: String::new(),
                        url: String::new(),
                    },
                    label: String::new(),
                    icon: None,
                })
                .into(),
            ..Default::default()
        };
        for (input, expected_provider, expected_query) in
            [("  !gh  café  ", 1, "café"), ("!gh", 1, ""), ("!github", 0, "!github")]
        {
            launcher.edit(|field| {
                *field = TextField::default();
                field.insert(input);
            });
            assert!(matches!(
                launcher.entries.last(),
                Some(Entry::Search { provider, query })
                    if *provider == expected_provider && query == expected_query
            ));
        }
    }

    #[test]
    fn warm_catalog_survives_reopening_and_updates_preserve_selection() {
        let make_app = |id: &str, name: &str| DesktopApp {
            id: id.into(),
            name: name.into(),
            exec: vec![id.into()],
            ..Default::default()
        };
        let mut launcher = LauncherState::default();
        launcher.set_catalog(AppCatalog::new(vec![make_app("steam", "Steam"), make_app("tools", "Steam Tools")]));
        launcher.toggle();
        launcher.edit(|field| field.insert("stea"));
        assert!(matches!(launcher.entries[0], Entry::App(_)));
        launcher.selected = 1;
        launcher.set_catalog(AppCatalog::new(vec![
            make_app("new", "Stea"),
            make_app("tools", "Steam Tools"),
            make_app("steam", "Steam"),
        ]));
        assert_eq!(launcher.field.text, "stea");
        let Entry::App(index) = launcher.entries[launcher.selected] else {
            panic!("selection lost");
        };
        assert_eq!(launcher.catalog.apps[index].id, "tools");
        launcher.toggle();
        launcher.toggle();
        launcher.edit(|field| field.insert("steam"));
        assert!(matches!(launcher.entries[0], Entry::App(_)));
        launcher.set_catalog(AppCatalog::new(vec![]));
        assert!(!launcher.entries.iter().any(|entry| matches!(entry, Entry::App(_))));
    }
}
