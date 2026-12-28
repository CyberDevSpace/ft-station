// SPDX-License-Identifier: GPL-3.0-only
//! The window "QSO log": the QSOs of the log, in a window of the system's own. It goes to
//! another screen and stays open there while the main window works on: it is drawn only when
//! something in it changes, and the main window waits for it at no time. The engine finds, orders
//! and counts ([`Query`]), and it changes the log file where the operator puts a QSO right or
//! deletes it.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use eframe::egui::{
    self, Align, FontId, Key, Label, Layout, Rect, RichText, Sense, TextEdit, UiBuilder,
    ViewportBuilder, ViewportClass, ViewportCommand, ViewportId, pos2, vec2,
};
use fts_engine::EngineCommand;
use fts_engine::api::logbook::{Column, Edit, Entry, Found, Query, ROWS, Span};
use fts_engine::api::{Grid, Mode, UtcTime, band_of, is_callsign};

use crate::text::{Lang, Text, Words, fill};
use crate::{dial_from_text, flag_place, palette, pressed};

/// The window as it first opens, and the least it is: every column but the comments fits.
const SIZE: [f32; 2] = [1040.0, 620.0];
const MIN_SIZE: [f32; 2] = [900.0, 260.0];
/// Between the columns.
const GAP: f32 = 8.0;
/// The columns, what a click on each puts the list in the order of, and their widths. The
/// comments, the last, have what is left.
const COLUMNS: [(Column, f32); 9] = [
    (Column::Time, 128.0),
    (Column::Call, 100.0),
    (Column::Country, 150.0),
    (Column::Band, 74.0),
    (Column::Mode, 58.0),
    (Column::Sent, 82.0),
    (Column::Received, 82.0),
    (Column::Grid, 76.0),
    (Column::Distance, 58.0),
];
const SPANS: [Span; 5] = [Span::All, Span::Today, Span::Week, Span::Month, Span::Year];

/// The main window's side of it.
#[derive(Default)]
pub(crate) struct Logbook {
    open: bool,
    /// Where it was when it was last closed: it opens there again.
    place: Option<Rect>,
    page: Arc<Mutex<Page>>,
}

/// What is over the list: nothing else in the window is to be touched meanwhile.
enum Dialog {
    Edit(Box<Draft>),
    Delete(Box<Entry>),
}

/// A QSO being changed: its fields as typed.
struct Draft {
    was: Entry,
    call: String,
    start: String,
    mode: String,
    freq: String,
    rst_sent: String,
    rst_rcvd: String,
    grid: String,
    comment: String,
}

impl Draft {
    fn new(e: &Entry) -> Self {
        Draft {
            call: e.call.clone(),
            start: start_text(e),
            mode: e.mode.clone(),
            freq: e.freq.clone(),
            rst_sent: e.rst_sent.clone(),
            rst_rcvd: e.rst_rcvd.clone(),
            grid: e.grid.clone(),
            comment: e.comment.clone(),
            was: e.clone(),
        }
    }

    /// What "OK" sends, or what is wrong with a field that was changed: another program may have
    /// logged what this one would not.
    fn edit(&self, t: &Text) -> Result<Edit, String> {
        let was = &self.was;
        let call = self.call.trim().to_ascii_uppercase();
        if call != was.call && !is_callsign(&call) {
            return Err(fill(t.log_not_call, &[&call]));
        }
        let time_s = if self.start.trim() == start_text(was) {
            was.time_s
        } else {
            let at = UtcTime::parse_text(&self.start);
            Some(
                at.ok_or_else(|| fill(t.log_bad_time, &[&t.log_start]))?
                    .to_unix(),
            )
        };
        let freq = if self.freq.trim() == was.freq {
            was.freq.clone()
        } else {
            let hz = dial_from_text(&self.freq).filter(|hz| band_of(*hz).is_some());
            format!("{:.6}", hz.ok_or(t.log_bad_freq)? as f64 / 1e6)
        };
        let grid = self.grid.trim();
        if grid != was.grid && !grid.is_empty() && Grid::parse(grid).is_none() {
            return Err(t.log_bad_grid.into());
        }
        Ok(Edit {
            id: was.id,
            call,
            time_s,
            mode: self.mode.clone(),
            freq,
            rst_sent: self.rst_sent.trim().into(),
            rst_rcvd: self.rst_rcvd.trim().into(),
            grid: grid.into(),
            comment: self.comment.trim().into(),
        })
    }
}

/// The start as the "Log QSO" window writes it; empty where the record has none.
fn start_text(e: &Entry) -> String {
    let at = e.time_s.map(UtcTime::from_unix);
    at.map(|at| at.text()).unwrap_or_default()
}

/// What is in the window: it is drawn at times of its own.
struct Page {
    query: Query,
    found: Option<Found>,
    /// The QSO clicked on, by its number.
    picked: Option<u64>,
    dialog: Option<Dialog>,
    /// Asked, and not answered yet.
    asked: bool,
    /// What it has for the engine; the main window sends it.
    out: Vec<EngineCommand>,
    /// It has something new to show.
    fresh: bool,
    closed: bool,
    place: Option<Rect>,
    /// When the engine was last told of the operator's activity in it, egui's time.
    active_at: f64,
    t: &'static Text,
    flags: Option<egui::TextureId>,
    theme: egui::Theme,
}

impl Default for Page {
    fn default() -> Self {
        Page {
            query: Query {
                asker: "window".into(),
                ..Query::default()
            },
            found: None,
            picked: None,
            dialog: None,
            asked: false,
            out: Vec::new(),
            fresh: false,
            closed: false,
            place: None,
            active_at: f64::NEG_INFINITY,
            t: Lang::En.text(),
            flags: None,
            theme: egui::Theme::Dark,
        }
    }
}

fn id() -> ViewportId {
    ViewportId::from_hash_of("logbook")
}

fn lock(page: &Mutex<Page>) -> MutexGuard<'_, Page> {
    page.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Logbook {
    /// "QSO log" in the menu: the window opens, or comes to the front if it is open.
    pub(crate) fn open(&mut self, ctx: &egui::Context) {
        if self.open {
            ctx.send_viewport_cmd_to(id(), ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd_to(id(), ViewportCommand::Focus);
            return;
        }
        self.open = true;
        lock(&self.page).ask();
    }

    /// The log is not what it was.
    pub(crate) fn changed(&self) {
        if self.open {
            lock(&self.page).ask();
        }
    }

    /// An answer of the engine: taken if it is to what the window asks now.
    pub(crate) fn answer(&self, found: &Found) {
        let mut page = lock(&self.page);
        if found.query == page.query {
            page.found = Some(found.clone());
            page.asked = false;
            page.fresh = true;
        }
    }

    /// Keeps the window there while it is open, and takes what it has for the engine.
    pub(crate) fn show(
        &mut self,
        ctx: &egui::Context,
        t: &'static Text,
        flags: Option<egui::TextureId>,
        out: &mut Vec<EngineCommand>,
    ) {
        if !self.open {
            return;
        }
        {
            let mut page = lock(&self.page);
            if std::mem::take(&mut page.closed) {
                self.open = false;
                self.place = page.place;
                page.dialog = None;
                out.append(&mut page.out);
                return;
            }
            let theme = ctx.theme();
            if std::mem::take(&mut page.fresh) || !std::ptr::eq(page.t, t) || page.theme != theme {
                ctx.request_repaint_of(id());
            }
            (page.t, page.flags, page.theme) = (t, flags, theme);
        }
        let mut window = ViewportBuilder::default()
            .with_title(t.logbook)
            .with_app_id("ft-station")
            .with_inner_size(self.place.map_or(SIZE.into(), |p| p.size()))
            .with_min_inner_size(MIN_SIZE);
        if let Some(place) = self.place {
            window = window.with_position(place.min);
        }
        let page = self.page.clone();
        ctx.show_viewport_deferred(id(), window, move |ui, class| lock(&page).show(ui, class));
        let mut page = lock(&self.page);
        out.append(&mut page.out);
        if page.asked {
            // The answer comes to the main window: it looks for it soon.
            ctx.request_repaint_after(Duration::from_millis(20));
        }
    }
}

impl Page {
    fn ask(&mut self) {
        self.asked = true;
        self.out.push(EngineCommand::Logbook(self.query.clone()));
    }

    fn show(&mut self, ui: &mut egui::Ui, class: ViewportClass) {
        if class == ViewportClass::EmbeddedWindow {
            // A system with no windows but one: inside the main window, which has its own keys.
            if ui.button(self.t.close).clicked() {
                self.closed = true;
            }
            self.content(ui);
        } else {
            let ctx = ui.ctx().clone();
            let (close, esc, outer, inner) = ctx.input(|i| {
                let v = i.viewport();
                (
                    v.close_requested(),
                    i.key_pressed(Key::Escape),
                    v.outer_rect,
                    v.inner_rect,
                )
            });
            self.closed |= close;
            if let (Some(outer), Some(inner)) = (outer, inner) {
                self.place = Some(Rect::from_min_size(outer.min, inner.size()));
            }
            // Esc halts Tx here as in the main window, but for what is over the list, which takes
            // it for itself; and the operator is at the station.
            if esc && self.dialog.is_none() {
                self.out.push(EngineCommand::HaltTx);
            }
            let (pressed, now) = pressed(&ctx);
            if pressed && now - self.active_at >= 1.0 {
                self.active_at = now;
                self.out.push(EngineCommand::Activity);
            }
            egui::CentralPanel::default().show(ui, |ui| self.content(ui));
        }
        if self.closed || !self.out.is_empty() {
            ui.ctx().request_repaint_of(ViewportId::ROOT);
        }
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        let before = self.query.clone();
        ui.horizontal(|ui| {
            self.filters(ui);
            ui.separator();
            self.buttons(ui);
        });
        ui.add_space(4.0);
        self.heading(ui);
        self.list(ui);
        self.foot(ui);
        if self.query != before {
            self.ask();
        }
        self.dialog(ui.ctx());
    }

    /// What to look for, how far back, on which band and in which mode.
    fn filters(&mut self, ui: &mut egui::Ui) {
        let t = self.t;
        let q = &mut self.query;
        let before = q.clone();
        ui.horizontal(|ui| {
            let find = TextEdit::singleline(&mut q.find)
                .hint_text(t.logbook_find)
                .desired_width(230.0);
            let find = ui.add(find);
            find.widget_info(|| {
                let mut info = egui::WidgetInfo::text_edit(true, "", &q.find, t.logbook_find);
                info.label = Some(t.logbook_find.into());
                info
            });
            let names = SPANS.iter().zip(t.logbook_spans);
            let now = names.clone().find(|(s, _)| **s == q.span);
            let span = now.map_or("", |(_, name)| name);
            let combo = egui::ComboBox::from_id_salt("logbook-span")
                .selected_text(span)
                .show_ui(ui, |ui| {
                    for (span, name) in names {
                        ui.selectable_value(&mut q.span, *span, name);
                    }
                });
            named(&combo.response, t.log_start, span);
            let none = Vec::new();
            let (bands, modes) = match &self.found {
                Some(f) => (&f.bands, &f.modes),
                None => (&none, &none),
            };
            for (name, all, list, chosen) in [
                (t.band, t.logbook_bands, bands, &mut q.band),
                (t.mode, t.logbook_modes, modes, &mut q.mode),
            ] {
                let shown = chosen.clone().unwrap_or_else(|| all.into());
                let combo = egui::ComboBox::from_id_salt(("logbook", all))
                    .selected_text(&shown)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(chosen, None, all);
                        for one in list {
                            ui.selectable_value(chosen, Some(one.clone()), one);
                        }
                    });
                named(&combo.response, name, &shown);
            }
        });
        if *q != before {
            q.rows = ROWS;
        }
    }

    /// "Edit…" and "Delete…", for the QSO clicked on.
    fn buttons(&mut self, ui: &mut egui::Ui) {
        let t = self.t;
        let entries = self.found.as_ref().map_or(&[][..], |f| &f.entries);
        let picked = entries.iter().find(|e| Some(e.id) == self.picked);
        for (name, delete) in [(t.logbook_edit, false), (t.logbook_delete, true)] {
            let button = ui.add_enabled(picked.is_some(), egui::Button::new(name));
            if let Some(e) = picked.filter(|_| button.clicked()) {
                self.dialog = Some(if delete {
                    Dialog::Delete(Box::new(e.clone()))
                } else {
                    Dialog::Edit(Box::new(Draft::new(e)))
                });
            }
        }
    }

    /// The QSO being changed, or the question whether to delete one.
    fn dialog(&mut self, ctx: &egui::Context) {
        let t = self.t;
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let mut send = None;
        let modal = egui::Modal::new(egui::Id::unique("logbook-dialog")).show(ctx, |ui| {
            let pal = palette(ui);
            ui.set_max_width(460.0);
            let (ready, yes, waiting) = match dialog {
                Dialog::Edit(d) => {
                    ui.heading(t.logbook_edit_title);
                    fields(ui, d, t);
                    let edit = d.edit(t);
                    if let Err(why) = &edit {
                        ui.label(RichText::new(why).color(pal.warning));
                    }
                    let ready = edit.ok().map(|e| EngineCommand::EditQso(Box::new(e)));
                    (ready, t.ok, d.was.waiting)
                }
                Dialog::Delete(e) => {
                    ui.heading(fill(t.logbook_delete_ask, &[&e.call]));
                    let time = e.time_s.map(moment).unwrap_or_default();
                    ui.label(format!("{time}  {}  {}", e.band, e.mode));
                    (Some(EngineCommand::DeleteQso(e.id)), t.delete, e.waiting)
                }
            };
            ui.add_space(4.0);
            ui.label(RichText::new(t.logbook_local).color(pal.dim));
            if waiting {
                ui.label(RichText::new(t.logbook_still_waits).color(pal.warning));
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let button = ui.add_enabled(ready.is_some(), egui::Button::new(yes));
                if button.clicked() {
                    send = ready;
                }
                if ui.button(t.cancel).clicked() {
                    ui.close();
                }
            });
        });
        if send.is_some() || modal.should_close() {
            self.dialog = None;
        }
        self.out.extend(send);
    }

    /// The names of the columns: a click puts the list in the order of one, another the other
    /// way round.
    fn heading(&mut self, ui: &mut egui::Ui) {
        let pal = palette(ui);
        let names = self.t.logbook_columns;
        let height = ui.spacing().interact_size.y;
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        for (n, name) in names.into_iter().enumerate() {
            let mut ui = cell(ui, row, n);
            let Some((column, _)) = COLUMNS.get(n) else {
                ui.label(RichText::new(name).color(pal.dim));
                continue;
            };
            let sorted = self.query.sort == *column;
            let text = match (sorted, self.query.ascending) {
                (false, _) => RichText::new(name).color(pal.dim),
                (true, true) => RichText::new(format!("{name} ▲")).color(pal.strong),
                (true, false) => RichText::new(format!("{name} ▼")).color(pal.strong),
            };
            if ui.add(egui::Button::new(text).frame(false)).clicked() {
                // Words from A, numbers and times from the greatest.
                let words = matches!(
                    column,
                    Column::Call | Column::Country | Column::Band | Column::Mode | Column::Grid
                );
                self.query.ascending = if sorted { !self.query.ascending } else { words };
                self.query.sort = *column;
            }
        }
    }

    fn list(&mut self, ui: &mut egui::Ui) {
        let pal = palette(ui);
        let entries = self.found.as_ref().map_or(&[][..], |f| &f.entries);
        // What was clicked on, and whether twice.
        let mut clicked = None;
        let font = FontId::monospace(13.0);
        let height = ui.ctx().fonts_mut(|f| f.row_height(&font)) + 6.0;
        // The line under the list stays in sight.
        let foot = ui.spacing().interact_size.y + ui.spacing().item_spacing.y * 2.0;
        let room = (ui.available_height() - foot).max(height);
        egui::Frame::NONE.fill(pal.bg).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .id_salt("logbook")
                .auto_shrink(false)
                .max_height(room)
                .show_rows(ui, height, entries.len(), |ui, range| {
                    for n in range {
                        if let Some(e) = entries.get(n) {
                            let line = self.line(ui, e, n, height);
                            if line.clicked() {
                                clicked = Some((e, line.double_clicked()));
                            }
                        }
                    }
                });
        });
        if let Some((e, twice)) = clicked {
            self.picked = Some(e.id);
            if twice {
                self.dialog = Some(Dialog::Edit(Box::new(Draft::new(e))));
            }
        }
    }

    fn line(&self, ui: &mut egui::Ui, e: &Entry, n: usize, height: f32) -> egui::Response {
        let pal = palette(ui);
        let size = vec2(ui.available_width(), height);
        let (row, response) = ui.allocate_exact_size(size, Sense::click());
        let picked = self.picked == Some(e.id);
        if picked {
            let colour = ui.visuals().selection.bg_fill;
            ui.painter().rect_filled(row, 0.0, colour);
        } else if n % 2 == 1 {
            ui.painter().rect_filled(row, 0.0, pal.panel);
        }
        let name = format!("{} {}", e.call, e.band);
        response
            .widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, picked, &name));
        let km = e.km.map(|km| format!("{km:>5}")).unwrap_or_default();
        let time = e.time_s.map(moment).unwrap_or_default();
        let country = e.country.as_deref().unwrap_or_default();
        let texts = [
            &time,
            &e.call,
            country,
            &e.band,
            &e.mode,
            &e.rst_sent,
            &e.rst_rcvd,
            &e.grid,
            &km,
        ];
        for (column, text) in texts.into_iter().enumerate() {
            let mut ui = cell(ui, row, column);
            let text = match COLUMNS[column].0 {
                Column::Country => {
                    flag_place(&mut ui, self.flags, e.flag.as_deref());
                    RichText::new(text)
                }
                Column::Call => RichText::new(text).monospace().color(pal.strong),
                _ => RichText::new(text).monospace(),
            };
            // A click is the line's.
            ui.add(Label::new(text).selectable(false).truncate());
        }
        let mut ui = cell(ui, row, COLUMNS.len());
        if e.waiting {
            let text = RichText::new(self.t.logbook_waiting).color(pal.warning);
            ui.add(Label::new(text).selectable(false));
        }
        if !e.comment.is_empty() {
            ui.add(Label::new(&e.comment).selectable(false).truncate());
        }
        response
    }

    /// What was found, counted, and the way to the rest of a long list.
    fn foot(&mut self, ui: &mut egui::Ui) {
        let t = self.t;
        let Some(f) = &self.found else {
            return;
        };
        ui.horizontal(|ui| {
            if f.qsos == 0 {
                ui.label(RichText::new(t.logbook_none).color(palette(ui).dim));
                return;
            }
            let counted = [&f.qsos, &f.calls, &f.countries, &f.squares];
            let [qsos, calls, countries, squares] = counted;
            ui.label(fill(t.logbook_summary, &[qsos, calls, countries, squares]));
            let shown = f.entries.len();
            if shown < f.qsos
                && ui
                    .button(fill(t.logbook_more, &[&shown, &f.qsos]))
                    .clicked()
            {
                self.query.rows = shown + ROWS;
            }
        });
    }
}

/// What a list to choose from is, for a screen reader: on the screen what is chosen says it.
fn named(combo: &egui::Response, name: &str, chosen: &str) {
    combo.widget_info(|| {
        let mut info = egui::WidgetInfo::labeled(egui::Role::ComboBox, true, name);
        info.current_text_value = Some(chosen.into());
        info
    });
}

/// The fields of a QSO being changed, as the "Log QSO" window has them.
fn fields(ui: &mut egui::Ui, d: &mut Draft, t: &Text) {
    egui::Grid::new("logbook-edit")
        .num_columns(2)
        .spacing([10.0, 4.0])
        .show(ui, |ui| {
            let field = |ui: &mut egui::Ui, name: &str, value: &mut String, width: f32| {
                let label = ui.label(name).id;
                let edit = ui.add(TextEdit::singleline(value).desired_width(width));
                ui.end_row();
                edit.labelled_by(label)
            };
            field(ui, t.log_call, &mut d.call, 110.0);
            field(ui, t.log_start, &mut d.start, 160.0).on_hover_text(t.log_time_tip);
            let label = ui.label(t.mode).id;
            let combo = egui::ComboBox::from_id_salt("logbook-edit-mode")
                .selected_text(&d.mode)
                .show_ui(ui, |ui| {
                    for mode in [Mode::Ft8, Mode::Ft4] {
                        ui.selectable_value(&mut d.mode, mode.name().into(), mode.name());
                    }
                });
            combo.response.labelled_by(label);
            ui.end_row();
            let mhz = format!("{}, {}", t.band, t.mhz);
            field(ui, &mhz, &mut d.freq, 110.0).on_hover_text(t.log_freq_tip);
            field(ui, t.rpt_sent, &mut d.rst_sent, 50.0);
            field(ui, t.rpt_rcvd, &mut d.rst_rcvd, 50.0);
            field(ui, t.log_grid, &mut d.grid, 70.0);
            field(ui, t.comments, &mut d.comment, 290.0);
        });
}

/// The cell of a column, in the row `row`: the last has what the others leave.
fn cell(ui: &mut egui::Ui, row: Rect, column: usize) -> egui::Ui {
    let before = COLUMNS.iter().take(column);
    let left = row.left() + GAP + before.map(|(_, width)| width + GAP).sum::<f32>();
    let right = COLUMNS
        .get(column)
        .map_or(row.right(), |(_, width)| left + width);
    let place = Rect::from_min_max(pos2(left, row.top()), pos2(right.max(left), row.bottom()));
    ui.new_child(
        UiBuilder::new()
            .id_salt((row.top().to_bits(), column))
            .max_rect(place)
            .layout(Layout::left_to_right(Align::Center)),
    )
}

/// `2026-12-28 18:42`, UTC.
fn moment(time_s: i64) -> String {
    let t = UtcTime::from_unix(time_s);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        t.year, t.month, t.day, t.hour, t.minute
    )
}
