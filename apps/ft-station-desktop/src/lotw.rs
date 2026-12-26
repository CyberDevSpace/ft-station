// SPDX-License-Identifier: GPL-3.0-only
//! LoTW in the window: the settings tab "LoTW" and the question before an upload. All that is
//! shown is the engine's data (`LotwStatus`) put into words; the window decides nothing of it.

use eframe::egui::{self, Color32, Key, Modifiers, RichText, TextEdit};
use fts_engine::api::lotw::page::{Stage, Status};
use fts_engine::api::lotw::report::{self, Network};
use fts_engine::api::lotw::run::{
    Answer, Compared, Ending, Note, QUIET_BATCH, Question, Reply, Seen, Summary,
};
use fts_engine::api::lotw::tqsl::{self, Choice, Exit, Location};
use fts_engine::api::{Kept, LoginCheck, LotwStatus, UtcTime};
use fts_engine::settings;
use fts_engine::{EngineCommand, Settings};

use super::text::{Text, fill};
use super::{FIELD_WIDTH, Palette, Station, close_button, form, group, loose, palette};

/// The tab's name, the same in every language.
pub(super) const TAB: &str = "LoTW";
/// What a callsign is signed with, as TQSL writes it in every language.
const LOCATION: &str = "Station Location:";
/// The question's window: its longest sentence in a few lines.
const QUESTION_WIDTH: f32 = 480.0;

impl Station {
    /// The question before an upload, over everything else while the engine's view holds one:
    /// whichever tab or window is open, and in a window opened after it was asked. It was asked
    /// from a browser, which the window is most likely behind: a new question asks the system
    /// for attention and for the focus, once. Esc and the cross are "Cancel"; a click beside
    /// the question answers nothing, since the click that brings the window forward may land
    /// there. The question comes by itself, over whatever the station does: while it transmits
    /// or may, Esc is "Halt Tx" too.
    pub(super) fn lotw_window(&mut self, ctx: &egui::Context, t: &Text) {
        let Some(question) = self.view.lotw.question.clone() else {
            self.lotw_asked = None;
            return;
        };
        let fresh = self.lotw_asked.as_deref() != Some(question.request.as_str());
        if fresh {
            self.lotw_asked = Some(question.request.clone());
            self.lotw_quiet = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        let quiet = &mut self.lotw_quiet;
        let modal = egui::Modal::new(egui::Id::unique("lotw-question")).show(ctx, |ui| {
            ui.set_width(QUESTION_WIDTH);
            ask(ui, &question, quiet, fresh, t)
        });
        let escaped = || {
            modal.is_top_modal
                && !modal.any_popup_open
                && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        };
        let escaped = modal.inner.is_none() && escaped();
        let Some(answer) = modal.inner.or(escaped.then_some(Answer::Cancel)) else {
            return;
        };
        let view = &self.view;
        let on_air = view.transmitting.is_some() || view.tuning.is_some();
        if escaped && (on_air || view.qso.as_ref().is_some_and(|q| q.tx_enabled)) {
            self.outbox.push(EngineCommand::HaltTx);
        }
        self.outbox.push(EngineCommand::LotwAnswer(Reply {
            request: question.request,
            answer,
        }));
    }

    /// The engine has settings anew, `now`, and the view holds the ones before. "Do not ask
    /// again" is set by an answer to the question, on whichever interface: the settings window,
    /// open since before that, would save its older list over it, so its list is told.
    pub(super) fn lotw_quiet_kept(&mut self, now: &Settings) {
        let Some(draft) = &mut self.draft else { return };
        let quiet = |s: &Settings, callsign: &str| {
            let mut stations = s.lotw.stations.iter();
            stations.any(|s| s.quiet && is(&s.callsign, callsign))
        };
        for station in &mut draft.settings.lotw.stations {
            if quiet(now, &station.callsign) && !quiet(&self.view.settings, &station.callsign) {
                station.quiet = true;
            }
        }
    }
}

/// Whether two callsigns are one, as the engine compares them.
fn is(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// A line of several, in a colour.
fn wrapped(ui: &mut egui::Ui, text: impl Into<String>, colour: Color32) {
    ui.add(egui::Label::new(RichText::new(text).color(colour)).wrap());
}

/// `2026-12-19`.
fn day(at: UtcTime) -> String {
    format!("{:04}-{:02}-{:02}", at.year, at.month, at.day)
}

/// A contact as the question shows it: `20m FT8 2026-12-19 10:15`.
fn seen(s: &Seen) -> String {
    let at = s.at;
    let time = format!("{:02}:{:02}", at.hour, at.minute);
    format!("{} {} {} {time}", s.band, s.mode, day(at))
}

/// The question as the engine put it, and the answer once a button is pressed. The keyboard
/// starts on "Cancel".
fn ask(ui: &mut egui::Ui, q: &Question, quiet: &mut bool, fresh: bool, t: &Text) -> Option<Answer> {
    let pal = palette(ui);
    let w = &t.lotw;
    let mut answer = None;
    let heading = if q.test_only {
        w.ask_title_test
    } else {
        w.ask_title
    };
    let title = |ui: &mut egui::Ui| ui.heading(heading);
    let (_, closed) = egui::Sides::new().show(ui, title, |ui| close_button(ui, t.close).clicked());
    if closed {
        answer = Some(Answer::Cancel);
    }
    ui.add_space(4.0);
    let dim = |text: &str| RichText::new(text).color(pal.dim);
    egui::Grid::new("lotw-question")
        .num_columns(2)
        .spacing([14.0, 4.0])
        .show(ui, |ui| {
            ui.label(dim(t.callsign));
            ui.label(RichText::new(&q.station).strong().monospace());
            ui.end_row();
            ui.label(dim(LOCATION));
            ui.label(&q.location);
            ui.end_row();
            ui.label(dim(w.ask_count));
            ui.label(RichText::new(q.count.to_string()).strong().size(18.0));
            ui.end_row();
            ui.label(dim(w.ask_days));
            let (first, last) = (day(q.first), day(q.last));
            ui.label(if first == last {
                first
            } else {
                format!("{first} — {last}")
            });
            ui.end_row();
            ui.label(dim(w.ask_modes));
            let modes: Vec<String> = q.modes.iter().map(|(m, n)| format!("{m} {n}")).collect();
            ui.label(modes.join(" · "));
            ui.end_row();
        });
    ui.add_space(6.0);

    let mut left_out = Vec::new();
    if q.in_lotw > 0 {
        let mut line = fill(w.sum_in_lotw, &[&q.in_lotw]);
        if q.other_time > 0 {
            line = format!("{line} ({})", fill(w.ask_other_time, &[&q.other_time]));
        }
        left_out.push(line);
    }
    if q.signed_before > 0 {
        left_out.push(fill(w.sum_signed_before, &[&q.signed_before]));
    }
    if q.refused > 0 {
        let refused = fill(w.sum_rejected, &[&q.refused]);
        left_out.push(format!("{refused} ({})", w.ask_refused_why));
    }
    if !left_out.is_empty() {
        ui.label(dim(w.ask_not_sent));
        for line in left_out {
            ui.label(format!("· {line}"));
        }
        ui.add_space(6.0);
    }

    let rest = w.compared_rest;
    let (compared, colour) = match &q.compared {
        Compared::Yes => (w.compared_yes.to_string(), pal.accent),
        Compared::NoLogin => (format!("{} {rest}", w.compared_no_login), pal.warning),
        Compared::NothingHeld => {
            let nothing = fill(w.compared_nothing, &[&q.station]);
            (format!("{nothing} {rest}"), pal.warning)
        }
        Compared::Failed(why) => {
            let failed = fill(w.not_compared, &[&failure_text(why, t)]);
            (format!("{failed} {rest}"), pal.error)
        }
    };
    wrapped(ui, compared, colour);
    if q.near > 0 {
        ui.add_space(4.0);
        wrapped(ui, fill(w.near, &[&q.near]), pal.warning);
        for near in &q.near_shown {
            let pair = fill(
                w.near_pair,
                &[&near.call, &seen(&near.logged), &seen(&near.held)],
            );
            wrapped(ui, format!("· {pair}"), pal.warning);
        }
        let more = q.near.saturating_sub(q.near_shown.len());
        if more > 0 {
            wrapped(
                ui,
                format!("· {}", fill(w.near_more, &[&more])),
                pal.warning,
            );
        }
        wrapped(ui, w.near_note, pal.warning);
    }
    ui.add_space(6.0);
    if q.test_only {
        ui.label(RichText::new(w.test_sends_nothing).strong());
    } else {
        ui.label(RichText::new(w.cannot_delete).strong());
        ui.add_space(2.0);
        ui.checkbox(quiet, fill(w.ask_quiet, &[&q.station, &QUIET_BATCH]));
    }
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        let cancel = ui.button(t.cancel);
        if fresh {
            cancel.request_focus();
        }
        if cancel.clicked() {
            answer = Some(Answer::Cancel);
        }
        let send = if q.test_only {
            w.go_on_test.to_string()
        } else {
            fill(w.send, &[&q.count])
        };
        if ui.button(send).clicked() {
            answer = Some(Answer::Send {
                quiet: *quiet && !q.test_only,
            });
        }
    });
    answer
}

/// Why LoTW brought no answer.
fn network_text(network: Network, t: &Text) -> String {
    let w = &t.lotw;
    match network {
        Network::TimedOut => w.net_timed_out.to_string(),
        Network::NoConnection => w.net_no_connection.to_string(),
        Network::Status(status) => fill(w.net_status, &[&status]),
        Network::TooLong => w.net_too_long.to_string(),
        Network::Other => w.net_other.to_string(),
    }
}

/// Why a request could not be compared with what LoTW holds. LoTW's own words are as it wrote
/// them.
fn failure_text(failure: &report::Failure, t: &Text) -> String {
    let w = &t.lotw;
    match failure {
        report::Failure::Network(network) => network_text(*network, t),
        report::Failure::Refused(said) => fill(w.fail_refused, &[said]),
        report::Failure::CutShort => w.fail_cut_short.to_string(),
        report::Failure::NoPassword => w.fail_no_password.to_string(),
    }
}

/// What an exit code of TQSL that is no success means.
fn exit_text(exit: Exit, t: &Text) -> String {
    let w = &t.lotw;
    match exit {
        Exit::Cancelled => w.exit_cancelled.to_string(),
        Exit::Rejected => w.exit_rejected.to_string(),
        Exit::UnexpectedAnswer => w.exit_unexpected.to_string(),
        Exit::Error => w.exit_error.to_string(),
        Exit::LogUnreadable => w.exit_log.to_string(),
        Exit::FileUnwritable => w.exit_file.to_string(),
        Exit::NotBegun => w.exit_not_begun.to_string(),
        Exit::Command => w.exit_command.to_string(),
        Exit::NoConnection => w.exit_connection.to_string(),
        Exit::Busy => w.exit_busy.to_string(),
        Exit::Other(code) => fill(w.exit_other, &[&code]),
        Exit::Abnormal => w.exit_abnormal.to_string(),
    }
}

/// How a request ended, as a sentence; and TQSL's own last words, where it failed with any.
fn ending_text<'a>(s: &'a Summary, t: &Text) -> (String, Option<&'a str>) {
    let w = &t.lotw;
    let station = s.station.as_deref().unwrap_or_default();
    let noted = |sentence: &str, note: &Option<Note>| match note {
        None => sentence.to_string(),
        Some(Note::Failed(why)) => {
            let failed = fill(w.not_compared, &[&failure_text(why, t)]);
            format!("{sentence} {failed}")
        }
        Some(Note::NothingHeld) => {
            format!("{sentence} {}", fill(w.compared_nothing, &[&station]))
        }
    };
    let sentence = match &s.ending {
        Ending::Done { note } => noted(w.ended_done, note),
        Ending::Tested { note } => noted(w.ended_tested, note),
        Ending::Stopped => w.ended_stopped.to_string(),
        Ending::Declined => w.ended_declined.to_string(),
        Ending::StoppedSending => w.ended_stopped_sending.to_string(),
        Ending::Unreadable(_) => w.ended_unreadable.to_string(),
        Ending::NotOffered => w.ended_not_offered.to_string(),
        Ending::Updating => w.ended_updating.to_string(),
        Ending::Busy => w.ended_busy.to_string(),
        Ending::Fault => w.ended_fault.to_string(),
        Ending::NotChosen => w.ended_not_chosen.to_string(),
        Ending::NoTqsl => fill(w.tqsl_missing, &[&min_version()]),
        Ending::NoLocation { name } => fill(w.ended_no_location, &[name]),
        Ending::NotCompared(why) => fill(w.not_compared, &[&failure_text(why, t)]),
        Ending::NoLogin => w.compared_no_login.to_string(),
        Ending::Tqsl(tqsl::Failure::TimedOut) => {
            fill(w.tqsl_timed_out, &[&(tqsl::RUN_LIMIT_SECONDS / 60)])
        }
        Ending::Tqsl(tqsl::Failure::NotStarted(why)) => fill(w.tqsl_not_started, &[why]),
        Ending::Tqsl(tqsl::Failure::Mismatch) => w.tqsl_mismatch.to_string(),
        Ending::Tqsl(tqsl::Failure::Ended { code, said }) => {
            let said = Some(said.trim()).filter(|said| !said.is_empty());
            return (exit_text(Exit::of(*code), t), said);
        }
    };
    (sentence, None)
}

/// The oldest TQSL that will do: `2.8`.
fn min_version() -> String {
    let (major, minor) = tqsl::MIN_VERSION;
    format!("{major}.{minor}")
}

/// A request in numbers: those that are not zero, in a line.
fn counts(s: &Summary, t: &Text) -> String {
    let w = &t.lotw;
    let all = [
        (w.sum_uploaded, s.uploaded),
        (w.sum_held_back, s.held_back),
        (w.sum_signed_before, s.signed_before),
        (w.sum_in_lotw, s.in_lotw),
        (w.sum_confirmed, s.confirmed),
        (w.sum_absent, s.absent),
        (w.sum_rejected, s.rejected),
    ];
    let said: Vec<String> = all
        .iter()
        .filter(|(_, n)| *n > 0)
        .map(|(name, n)| fill(name, &[n]))
        .collect();
    said.join(", ")
}

fn stage_text(stage: Option<Stage>, t: &Text) -> &'static str {
    let w = &t.lotw;
    match stage {
        None => "…",
        Some(Stage::Report) => w.stage_report,
        Some(Stage::Sign) => w.stage_sign,
        Some(Stage::Confirm) => w.stage_confirm,
        Some(Stage::Upload) => w.stage_upload,
    }
}

/// The request in work with "Stop", or what the last one came to.
fn activity(ui: &mut egui::Ui, status: &LotwStatus, commands: &mut Vec<EngineCommand>, t: &Text) {
    let pal = palette(ui);
    let w = &t.lotw;
    if let Some(run) = &status.run {
        group(ui, RichText::new(w.request_running).strong(), |ui| {
            ui.horizontal(|ui| {
                if let Some(station) = &run.station {
                    ui.label(RichText::new(station).strong().monospace());
                }
                ui.label(stage_text(run.stage, t));
                if run.total > 0 {
                    ui.label(fill(w.of, &[&run.done, &run.total]));
                }
                if ui.button(t.stop).clicked() {
                    commands.push(EngineCommand::LotwStop);
                }
            });
        });
    } else if let Some(last) = &status.last {
        group(ui, RichText::new(w.request_last).strong(), |ui| {
            let (sentence, said) = ending_text(last, t);
            let colour = match last.ending.status() {
                Status::Done if last.rejected == 0 => pal.accent,
                Status::Done | Status::Cancelled => pal.warning,
                Status::Failed => pal.error,
            };
            let station = last.station.as_deref().map(|s| format!("{s}: "));
            let line = format!("{}{sentence}", station.unwrap_or_default());
            wrapped(ui, line, colour);
            // TQSL's own last words, as it wrote them.
            if let Some(said) = said {
                wrapped(ui, said, pal.text);
            }
            let counts = counts(last, t);
            if !counts.is_empty() {
                wrapped(ui, counts, pal.text);
            }
        });
    }
}

/// TQSL as it was found, the field for its path and "Look again".
fn program(
    ui: &mut egui::Ui,
    s: &mut settings::Lotw,
    status: &LotwStatus,
    saved: &settings::Lotw,
    commands: &mut Vec<EngineCommand>,
    t: &Text,
) {
    let pal = palette(ui);
    let w = &t.lotw;
    group(ui, RichText::new("TQSL").strong(), |ui| {
        let install = &status.tqsl;
        match &install.version {
            Some(version) if install.usable() => {
                ui.label(RichText::new(format!("TQSL {version}")).color(pal.accent));
            }
            Some(version) => {
                wrapped(
                    ui,
                    fill(w.tqsl_old, &[version, &min_version()]),
                    pal.warning,
                );
            }
            None => wrapped(ui, fill(w.tqsl_missing, &[&min_version()]), pal.warning),
        }
        if let Some(path) = &status.tqsl_path {
            ui.label(
                RichText::new(path.display().to_string())
                    .color(pal.dim)
                    .small(),
            );
        }
        form(ui, "lotw-tqsl", |ui| {
            let label = ui.label(w.tqsl_path);
            ui.horizontal(|ui| {
                let edit = TextEdit::singleline(&mut s.tqsl_path)
                    .hint_text(w.tqsl_path_hint)
                    .desired_width(FIELD_WIDTH * 1.5);
                ui.add(edit).labelled_by(label.id);
                // The engine looks where the saved settings say.
                let same = s.tqsl_path.trim() == saved.tqsl_path;
                let look = ui.add_enabled(same, egui::Button::new(w.look_again));
                if look.on_disabled_hover_text(w.save_first).clicked() {
                    commands.push(EngineCommand::LotwFindTqsl);
                }
            });
            ui.end_row();
        });
    });
}

/// TQSL's Station Locations by callsign, in TQSL's order.
fn by_callsign(locations: &[Location]) -> Vec<(&str, Vec<&Location>)> {
    let mut calls: Vec<(&str, Vec<&Location>)> = Vec::new();
    for location in locations {
        match calls.iter_mut().find(|(call, _)| *call == location.call) {
            Some((_, of_call)) => of_call.push(location),
            None => calls.push((&location.call, vec![location])),
        }
    }
    calls
}

/// The callsigns TQSL has Station Locations for, each with its box: nothing is signed for one
/// that is not ticked. A callsign ticked before that TQSL has nothing for now stays, said so.
fn callsigns(ui: &mut egui::Ui, s: &mut settings::Lotw, status: &LotwStatus, t: &Text) {
    let pal = palette(ui);
    let w = &t.lotw;
    group(ui, RichText::new(w.callsigns).strong(), |ui| {
        let calls = by_callsign(&status.tqsl.locations);
        if calls.is_empty() && s.stations.is_empty() {
            wrapped(ui, w.no_locations, pal.warning);
        }
        for (call, locations) in &calls {
            callsign(ui, s, call, locations, t);
        }
        let known = |call: &str| calls.iter().any(|(c, _)| is(c, call));
        let gone = s.stations.iter().map(|station| station.callsign.clone());
        let gone: Vec<String> = gone.filter(|call| !known(call)).collect();
        for call in gone {
            let mut on = true;
            ui.horizontal(|ui| {
                ui.checkbox(&mut on, RichText::new(&call).strong().monospace());
                ui.label(RichText::new(w.callsign_gone).color(pal.warning));
            });
            if !on {
                s.stations.retain(|station| station.callsign != call);
            }
        }
    });
}

/// One callsign of TQSL's: its box, the Station Location it is signed with, and whether a small
/// batch goes unasked. Ticked, it is kept with the name of its Station Location, the only one
/// too: a request is looked up by the callsign and that name.
fn callsign(
    ui: &mut egui::Ui,
    s: &mut settings::Lotw,
    call: &str,
    locations: &[&Location],
    t: &Text,
) {
    let pal = palette(ui);
    let w = &t.lotw;
    let nameable: Vec<&Location> = locations
        .iter()
        .copied()
        .filter(|l| l.choice != Choice::Unnameable)
        .collect();
    let was_on = s.stations.iter().any(|station| is(&station.callsign, call));
    let mut on = was_on;
    ui.horizontal(|ui| {
        let name = RichText::new(call).strong().monospace();
        ui.add_enabled(
            was_on || !nameable.is_empty(),
            egui::Checkbox::new(&mut on, name),
        );
        if !was_on {
            let names: Vec<&str> = locations.iter().map(|l| l.name.as_str()).collect();
            ui.label(RichText::new(names.join(", ")).color(pal.dim));
        }
    });
    if on
        && !was_on
        && let Some(first) = nameable.first()
    {
        s.stations.push(settings::Station {
            callsign: call.to_string(),
            location: first.name.clone(),
            quiet: false,
        });
    }
    if !on {
        s.stations.retain(|station| !is(&station.callsign, call));
    }
    if let Some(station) = s
        .stations
        .iter_mut()
        .find(|station| is(&station.callsign, call))
    {
        // The saved Station Location that TQSL has no more is shown as it was saved, with the
        // others to choose from: it is not moved to another by itself.
        let known = nameable.iter().any(|l| l.name == station.location);
        ui.indent(("lotw-callsign", call), |ui| {
            ui.horizontal(|ui| {
                let label = ui.label(LOCATION);
                if nameable.len() > 1 || !known {
                    let combo = egui::ComboBox::from_id_salt(("lotw-location", call))
                        .selected_text(station.location.as_str())
                        .show_ui(ui, |ui| {
                            for location in &nameable {
                                let name = &location.name;
                                ui.selectable_value(&mut station.location, name.clone(), name);
                            }
                        });
                    combo.response.labelled_by(label.id);
                } else {
                    ui.label(RichText::new(station.location.as_str()).strong());
                }
            });
            if !known {
                wrapped(ui, w.location_gone, pal.warning);
            }
            ui.checkbox(&mut station.quiet, fill(w.quiet, &[&QUIET_BATCH]));
        });
    }
    for location in locations.iter().filter(|l| l.choice == Choice::Unnameable) {
        wrapped(ui, fill(w.unnameable, &[&location.name]), pal.warning);
    }
}

/// The LoTW login and its password. The password's field is empty when one is kept, and a line
/// says where; the kept one is never shown.
fn login(
    ui: &mut egui::Ui,
    s: &mut settings::Lotw,
    password: &mut String,
    status: &LotwStatus,
    saved: &settings::Lotw,
    commands: &mut Vec<EngineCommand>,
    t: &Text,
) {
    let pal = palette(ui);
    let w = &t.lotw;
    group(ui, RichText::new(w.login_group).strong(), |ui| {
        wrapped(ui, w.login_hint, pal.dim);
        // The password that is kept is the saved login's.
        let same = is(&s.login, &saved.login);
        let kept = status.password.filter(|_| same && !saved.login.is_empty());
        form(ui, "lotw-login", |ui| {
            let label = ui.label(w.login);
            let edit = TextEdit::singleline(&mut s.login).desired_width(FIELD_WIDTH);
            ui.add(edit).labelled_by(label.id);
            ui.end_row();
            let label = ui.label(t.password);
            let hint = if kept.is_some() { w.password_saved } else { "" };
            let edit = TextEdit::singleline(password)
                .password(true)
                .hint_text(hint)
                .desired_width(FIELD_WIDTH);
            ui.add(edit).labelled_by(label.id);
            ui.end_row();
        });
        if !password.is_empty() && s.login.trim().is_empty() {
            wrapped(ui, w.password_needs_login, pal.warning);
        }
        match kept {
            Some(Kept::System) => wrapped(ui, w.kept_system, pal.dim),
            Some(Kept::Memory) => wrapped(ui, w.kept_memory, pal.warning),
            None if same && !saved.login.is_empty() => wrapped(ui, w.no_password, pal.warning),
            None => {}
        }
        ui.horizontal(|ui| {
            // The engine checks the saved login with the password it keeps.
            let checking = status.login_check == Some(LoginCheck::Checking);
            let can = kept.is_some() && password.is_empty() && !checking;
            let check = ui.add_enabled(can, egui::Button::new(w.check_login));
            if check.on_disabled_hover_text(w.save_first).clicked() {
                commands.push(EngineCommand::LotwCheckLogin);
            }
            match &status.login_check {
                None => {}
                Some(LoginCheck::Checking) => {
                    ui.label(w.login_checking);
                }
                Some(LoginCheck::Accepted) => {
                    ui.label(RichText::new(w.login_accepted).color(pal.accent));
                }
                Some(LoginCheck::Refused(said)) => {
                    wrapped(ui, fill(w.fail_refused, &[said]), pal.error);
                }
                Some(LoginCheck::Failed(network)) => {
                    wrapped(ui, network_text(*network, t), pal.error);
                }
                Some(LoginCheck::NoPassword) => wrapped(ui, w.no_password, pal.error),
            }
        });
    });
}

/// "LoTW": the request in work or the last one, TQSL as found, the callsigns to sign for, and
/// the login. `s` and `password` are the settings window's, kept until "OK"; `status` is the
/// engine's LoTW as it is now and `saved` the settings as they are saved, which "Look again"
/// and "Check the login" go by.
pub(super) fn tab(
    ui: &mut egui::Ui,
    s: &mut settings::Lotw,
    password: &mut String,
    status: &LotwStatus,
    saved: &settings::Lotw,
    commands: &mut Vec<EngineCommand>,
    t: &Text,
) {
    let pal: &Palette = palette(ui);
    if status.test_only {
        loose(ui, |ui| {
            let mark = RichText::new(t.lotw.test_mode).strong().color(pal.warning);
            ui.add(egui::Label::new(mark).wrap());
        });
    }
    activity(ui, status, commands, t);
    program(ui, s, status, saved, commands, t);
    callsigns(ui, s, status, t);
    login(ui, s, password, status, saved, commands, t);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::text::{Lang, Words};

    /// Every exit code of TQSL that is no success has a sentence of its own in every language,
    /// and a code the table does not know is named by its number.
    #[test]
    fn every_exit_of_tqsl_has_its_sentence() {
        let codes = [1, 2, 3, 5, 6, 7, 8, 10, 11, 13, 42];
        for lang in Lang::ALL {
            let t = lang.text();
            let mut said: BTreeSet<String> = BTreeSet::new();
            said.extend(codes.map(|code| exit_text(Exit::of(Some(code)), t)));
            said.insert(exit_text(Exit::of(None), t));
            assert_eq!(said.len(), codes.len() + 1, "{lang:?}: {said:?}");
            assert!(said.iter().all(|sentence| !sentence.contains('%')));
            assert!(exit_text(Exit::of(Some(42)), t).contains("42"), "{lang:?}");
        }
    }

    /// A request that TQSL failed is named by what its exit code means, with TQSL's own last
    /// words apart and as they are; one that ended otherwise has a sentence and no such words.
    #[test]
    fn a_failure_of_tqsl_keeps_its_own_words() {
        let t = Lang::En.text();
        let ended = |ending| Summary {
            request: "r1".into(),
            station: Some("UR3PKI".into()),
            ending,
            uploaded: 2,
            signed_before: 0,
            in_lotw: 3,
            confirmed: 1,
            absent: 0,
            rejected: 0,
            held_back: 0,
        };
        let failed = ended(Ending::Tqsl(tqsl::Failure::Ended {
            code: Some(11),
            said: " Unable to connect\n".into(),
        }));
        let (sentence, said) = ending_text(&failed, t);
        assert_eq!(sentence, "TQSL has no connection to LoTW.");
        assert_eq!(said, Some("Unable to connect"));
        let note = Some(Note::Failed(report::Failure::CutShort));
        let done = ended(Ending::Done { note });
        let (sentence, said) = ending_text(&done, t);
        assert_eq!(
            sentence,
            "Done. Comparing with LoTW failed: LoTW's list came cut short."
        );
        assert_eq!(said, None);
        assert_eq!(
            counts(&done, t),
            "uploaded: 2, already in LoTW: 3, confirmed: 1"
        );
    }
}
