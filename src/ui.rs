//! The launcher window: your code, your friend's code, Play.
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use eframe::egui::{self, Align, Button, Color32, Layout, RichText, TextEdit, Ui, ViewportCommand};

use crate::codes;
use crate::engine::{self, Plan};
use crate::events::{Event, Log, Tail};
use crate::setup::{self, Settings};

const GOLD: Color32 = Color32::from_rgb(214, 178, 94);
const MUTED: Color32 = Color32::from_rgb(168, 162, 150);
const GOOD: Color32 = Color32::from_rgb(134, 190, 120);
const BAD: Color32 = Color32::from_rgb(232, 128, 108);

enum Work {
    Say(String),
    Ready(Result<Plan>),
    /// Windows: rules for this co-op copy are missing.
    #[cfg_attr(unix, allow(dead_code))]
    AskFirewall(PathBuf),
    #[cfg_attr(unix, allow(dead_code))]
    Firewall(Option<PathBuf>, Result<()>),
}

struct Session {
    plan: Plan,
    child: Option<Child>,
    tail: Tail,
    checked: Instant,
    slot: Option<u8>,
    players: [Option<Option<bool>>; 3],
    status: String,
    warning: Option<String>,
    game: bool,
    ended: bool,
}

enum State {
    Idle,
    Working { text: String, from: Receiver<Work>, cancel: Arc<AtomicBool> },
    Firewall { profile: PathBuf },
    Session(Box<Session>),
}

struct App {
    data: PathBuf,
    settings: Settings,
    game: Option<PathBuf>,
    folder: String,
    state: State,
    error: Option<String>,
    note: Option<String>,
    copied: Option<Instant>,
    confirm_new_code: bool,
}

pub fn run() -> Result<()> {
    let data = setup::data_dir()?;
    let mut settings = Settings::load(&data);
    let game = setup::find_game(settings.game.as_deref());
    settings.game = game.clone();
    settings.complete();
    let error = settings.save(&data).err().map(|e| format!("{e:#}"));
    let state = match engine::running_plan(&data) {
        Some(plan) => State::Session(Box::new(Session::new(plan, None))),
        None => State::Idle,
    };
    let app = App {
        data, settings, game, state, error,
        folder: String::new(), note: None, copied: None, confirm_new_code: false,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Steamless Co-op")
            .with_app_id("steamless-coop")
            .with_inner_size([460.0, 520.0])
            .with_min_inner_size([400.0, 440.0]),
        ..Default::default()
    };
    eframe::run_native("Steamless Co-op", options, Box::new(|cc| {
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        cc.egui_ctx.all_styles_mut(|s| {
            s.visuals.panel_fill = Color32::from_rgb(24, 22, 19);
            s.visuals.extreme_bg_color = Color32::from_rgb(14, 13, 11);
            s.visuals.override_text_color = Some(Color32::from_rgb(236, 230, 216));
            s.visuals.selection.bg_fill = Color32::from_rgb(110, 88, 40);
            s.spacing.item_spacing = egui::vec2(8.0, 8.0);
            s.spacing.button_padding = egui::vec2(12.0, 7.0);
            for font in s.text_styles.values_mut() {
                font.size *= 1.12;
            }
        });
        Ok(Box::new(app))
    }))
    .map_err(|e| anyhow!("Can't open a window. {e}"))
}

fn player(slot: u8, mine: Option<u8>) -> String {
    match slot {
        s if Some(s) == mine => "You".into(),
        0 => "Host".into(),
        _ if mine == Some(0) => format!("Friend {slot}"),
        _ => "Friend".into(),
    }
}

impl Session {
    fn new(plan: Plan, child: Option<Child>) -> Self {
        Self {
            tail: Tail::new(plan.log.clone()), plan, child, checked: Instant::now() - Duration::from_secs(1),
            slot: None, players: [None; 3], status: "Connecting …".into(), warning: None, game: false, ended: false,
        }
    }

    /// Returns a message once the session is over. An empty one means all went well.
    fn update(&mut self) -> Option<String> {
        if self.checked.elapsed() < Duration::from_millis(300) {
            return None;
        }
        self.checked = Instant::now();
        let mut failure = None;
        let gone = match &mut self.child {
            Some(child) => child.try_wait().ok().flatten().is_some(),
            None => engine::running_plan(&self.plan.data).is_none(),
        };
        for event in self.tail.read() {
            match event {
                Event::Searching => self.status = "Waiting for your friend to press Play …".into(),
                Event::Reconnecting => self.status = "Connection lost. Reconnecting, keep playing …".into(),
                Event::Ready { slot } => {
                    self.slot = Some(slot);
                    self.players[slot as usize] = Some(None);
                }
                Event::Joined { slot } => {
                    self.players[slot as usize] = Some(None);
                    if self.game {
                        self.status = "The game is running.".into();
                    }
                }
                Event::Left { slot } => {
                    self.players[slot as usize] = None;
                    self.warning = None;
                }
                Event::Route { slot, direct } => self.players[slot as usize] = Some(Some(direct)),
                Event::Mismatch { slot, dlc, game } => {
                    let who = player(slot, self.slot);
                    self.warning = Some(match (game, dlc) {
                        (true, _) => format!("{who} has a different game version. Update Elden Ring on both PCs."),
                        (_, true) => format!("Only one of you has Shadow of the Erdtree ({who} differs). If the host has it, the mod may ask everyone to own it."),
                        _ => continue,
                    });
                }
                Event::Hint { text } => self.status = text,
                Event::GameStarting => self.status = "Starting Elden Ring …".into(),
                Event::GameRunning => {
                    self.game = true;
                    self.status = "The game is running.".into();
                }
                // Windows error statuses, such as an access violation.
                Event::GameExit { code } if (0xC000_0000..=0xFFFF_FFFF).contains(&code) => {
                    failure = Some(format!("Elden Ring closed unexpectedly (0x{code:08X}). Press Play to try again."));
                }
                Event::Error { text } => failure = Some(text),
                Event::End => self.ended = true,
                _ => {}
            }
        }
        if failure.is_some() || self.ended {
            return Some(failure.unwrap_or_default());
        }
        gone.then(|| "The session stopped unexpectedly. Open the logs under More for details.".into())
    }
}

impl App {
    fn work(&mut self, ctx: &egui::Context, text: &str, job: impl FnOnce(&Sender<Work>, &AtomicBool) + Send + 'static) {
        let (to, from) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (flag, ctx) = (cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            job(&to, &flag);
            ctx.request_repaint();
        });
        self.state = State::Working { text: text.into(), from, cancel };
    }

    fn play(&mut self, ctx: &egui::Context) {
        self.error = None;
        self.note = None;
        let friend = self.settings.friend_code.trim().to_string();
        if !friend.is_empty() {
            match codes::check(&friend) {
                Ok(code) if code == self.settings.my_code => {
                    self.error = Some("That's your own code. Paste your friend's, or leave it empty to host.".into());
                    return;
                }
                Ok(code) => self.settings.friend_code = code,
                Err(e) => {
                    self.error = Some(e.to_string());
                    return;
                }
            }
        }
        if let Err(e) = self.settings.save(&self.data) {
            self.error = Some(format!("{e:#}"));
            return;
        }
        let Some(game) = self.game.clone() else { return };
        let (data, settings) = (self.data.clone(), self.settings.clone());
        self.work(ctx, "Getting ready …", move |to, cancel| prepare(&game, &data, &settings, to, cancel));
    }

    fn update_state(&mut self, ctx: &egui::Context) {
        let mut next = None;
        match &mut self.state {
            State::Working { text, from, .. } => {
                while let Ok(message) = from.try_recv() {
                    match message {
                        Work::Say(t) => *text = t,
                        Work::Ready(Ok(plan)) => {
                            #[cfg(unix)]
                            let child = crate::linux::start_session(&plan);
                            #[cfg(windows)]
                            let child = crate::windows::start_session(&plan);
                            next = Some(match child {
                                Ok(child) => State::Session(Box::new(Session::new(plan, Some(child)))),
                                Err(e) => {
                                    self.error = Some(format!("{e:#}"));
                                    State::Idle
                                }
                            });
                        }
                        Work::Ready(Err(e)) => {
                            let text = format!("{e:#}");
                            self.error = (!text.is_empty()).then_some(text);
                            next = Some(State::Idle);
                        }
                        Work::AskFirewall(profile) => next = Some(State::Firewall { profile }),
                        Work::Firewall(profile, result) => {
                            next = Some(State::Idle);
                            match result {
                                Ok(()) => {
                                    self.settings.skip_firewall = false;
                                    self.settings.firewall_for = profile.clone();
                                    let _ = self.settings.save(&self.data);
                                    if profile.is_none() {
                                        self.note = Some("Firewall rules removed.".into());
                                    }
                                }
                                Err(e) => {
                                    self.error = Some(format!("{e:#}"));
                                    if let Some(profile) = profile {
                                        next = Some(State::Firewall { profile });
                                    }
                                }
                            }
                        }
                    }
                }
            }
            State::Session(session) => {
                if let Some(message) = session.update() {
                    if message.is_empty() {
                        self.note = Some("Session ended. Press Play to continue another time.".into());
                    } else {
                        self.error = Some(message);
                    }
                    next = Some(State::Idle);
                }
            }
            _ => {}
        }
        if let Some(state) = next {
            let resume = matches!(state, State::Idle) && self.error.is_none()
                && matches!(self.state, State::Working { .. }) && self.settings.firewall_for.is_some() && self.note.is_none();
            self.state = state;
            if resume {
                self.play(ctx);
            }
        }
        if !matches!(self.state, State::Idle) {
            ctx.request_repaint_after(Duration::from_millis(300));
        }
    }

    fn codes(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Your code").color(MUTED));
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let copied = self.copied.is_some_and(|t| t.elapsed() < Duration::from_secs(2));
                if ui.add_sized([78.0, 34.0], Button::new(if copied { "Copied" } else { "Copy" })).clicked() {
                    ui.ctx().copy_text(self.settings.my_code.clone());
                    self.copied = Some(Instant::now());
                    ui.ctx().request_repaint_after(Duration::from_secs(2));
                }
                let mut shown = self.settings.my_code.as_str();
                ui.add(TextEdit::singleline(&mut shown).font(egui::TextStyle::Monospace)
                    .margin(egui::vec2(8.0, 8.0)).desired_width(ui.available_width()));
            });
        });
        ui.add_space(6.0);
        ui.label(RichText::new("Friend's code").color(MUTED));
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let paste = ui.add_sized([78.0, 34.0], Button::new("Paste")).clicked();
                let edit = ui.add(TextEdit::singleline(&mut self.settings.friend_code)
                    .hint_text("Leave empty to host").font(egui::TextStyle::Monospace)
                    .margin(egui::vec2(8.0, 8.0)).desired_width(ui.available_width()));
                if paste {
                    self.settings.friend_code.clear();
                    edit.request_focus();
                    ui.ctx().send_viewport_cmd(ViewportCommand::RequestPaste);
                }
                if edit.changed() {
                    self.error = None;
                }
            });
        });
        ui.label(RichText::new(if self.settings.friend_code.trim().is_empty() {
            "You host. Send your code to up to two friends. Once is enough."
        } else {
            "You join this friend. The code is remembered."
        }).small().color(MUTED));
    }

    fn find_folder(&mut self, ui: &mut Ui) {
        ui.label("Elden Ring wasn't found.");
        ui.label(RichText::new("Move the launcher into the game's Game folder, next to eldenring.exe, and open it again. \
            Or paste the folder here:").color(MUTED));
        ui.add(TextEdit::singleline(&mut self.folder).desired_width(f32::INFINITY));
        if ui.button("Use this folder").clicked() {
            match setup::game_at(Path::new(self.folder.trim().trim_matches('"'))) {
                Some(game) => {
                    self.settings.game = Some(game.clone());
                    self.game = Some(game);
                    self.error = self.settings.save(&self.data).err().map(|e| format!("{e:#}"));
                }
                None => self.error = Some("There's no eldenring.exe in that folder.".into()),
            }
        }
    }

    fn more(&mut self, ui: &mut Ui) {
        ui.collapsing("More", |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Session logs").clicked() {
                    let folder = self.data.join("logs");
                    let _ = std::fs::create_dir_all(&folder);
                    open(&folder);
                }
                if let Some(ini) = self.game.as_ref().map(|g| setup::profile(g).join(setup::INI)).filter(|p| p.is_file()) {
                    if ui.button("Mod settings").clicked() {
                        open(&ini);
                    }
                }
                if matches!(self.state, State::Idle) {
                    if ui.button(if self.confirm_new_code { "Really replace it?" } else { "New code" })
                        .on_hover_text("Friends with your current code can no longer join").clicked()
                    {
                        if self.confirm_new_code {
                            self.settings.my_code = codes::generate();
                            self.error = self.settings.save(&self.data).err().map(|e| format!("{e:#}"));
                        }
                        self.confirm_new_code = !self.confirm_new_code;
                    }
                    #[cfg(unix)]
                    if ui.button("Add to app menu").clicked() {
                        match crate::linux::add_to_menu() {
                            Ok(()) => self.note = Some("Added to your application menu.".into()),
                            Err(e) => self.error = Some(format!("{e:#}")),
                        }
                    }
                    #[cfg(windows)]
                    if self.settings.firewall_for.is_some() && ui.button("Remove firewall rules").clicked() {
                        self.work(ui.ctx(), "Waiting for Windows …", |to, _| {
                            let _ = to.send(Work::Firewall(None, crate::windows::change_firewall(None)));
                        });
                    }
                }
            });
            ui.label(RichText::new(format!("Version {}", engine::RELEASE)).small().color(MUTED));
        });
    }

    fn main_button(ui: &mut Ui, text: &str) -> bool {
        let text = RichText::new(text).size(20.0).strong().color(Color32::from_rgb(24, 20, 10));
        ui.add_sized([ui.available_width(), 52.0], Button::new(text).fill(GOLD)).clicked()
    }

    fn session_view(session: &Session, ui: &mut Ui) {
        for (slot, state) in session.players.iter().enumerate() {
            let slot = slot as u8;
            let Some(route) = state else { continue };
            ui.horizontal(|ui| {
                let (dot, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter().circle_filled(dot.center(), 5.0, GOOD);
                ui.label(player(slot, session.slot));
                match route {
                    Some(true) => ui.label(RichText::new("direct connection").small().color(MUTED)),
                    Some(false) => ui.label(RichText::new("relayed, may lag a little").small().color(MUTED)),
                    None => ui.label(""),
                };
            });
        }
        ui.add_space(4.0);
        ui.label(&session.status);
        if let Some(warning) = &session.warning {
            ui.label(RichText::new(warning).color(GOLD));
        }
        if session.game {
            ui.add_space(4.0);
            ui.label(RichText::new(if session.slot == Some(0) {
                "In the game, use the Tiny Great Pot to open your world. Friends can join, leave and rejoin."
            } else {
                "In the game, use the Effigy of Malenia to join the open world."
            }).color(MUTED));
            ui.label(RichText::new("You can close this window. Co-op ends when you quit the game.").small().color(MUTED));
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.update_state(&ctx);
        let frame = egui::Frame::central_panel(ui.style()).inner_margin(20.0);
        egui::CentralPanel::default().frame(frame).show(ui, |ui| egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(6.0);
            ui.label(RichText::new("Steamless Co-op").size(26.0).color(GOLD));
            ui.label(RichText::new("Elden Ring with up to two friends").color(MUTED));
            ui.add_space(12.0);
            let idle = matches!(self.state, State::Idle);
            if self.game.is_none() {
                self.find_folder(ui);
            } else {
                ui.add_enabled_ui(idle, |ui| self.codes(ui));
                ui.add_space(10.0);
                let mut stop = false;
                let mut start = false;
                let mut skip = false;
                let mut allow = None;
                match &self.state {
                    State::Idle => start = Self::main_button(ui, "Play"),
                    State::Working { text, cancel, .. } => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(text);
                        });
                        if ui.button("Cancel").clicked() {
                            cancel.store(true, Ordering::Relaxed);
                        }
                    }
                    State::Firewall { profile } => {
                        ui.label("One question from Windows comes next.");
                        ui.label(RichText::new("The co-op copy of the game should only talk to this launcher, never to the \
                            internet. Windows Firewall can make sure of that and needs your permission once.").color(MUTED));
                        if Self::main_button(ui, "Continue") {
                            allow = Some(profile.clone());
                        }
                        skip = ui.button("Play without the rules").clicked();
                    }
                    State::Session(session) => {
                        Self::session_view(session, ui);
                        if session.slot.is_none() {
                            stop = ui.button("Cancel").clicked();
                        }
                    }
                }
                if start || skip {
                    self.settings.skip_firewall |= skip;
                    self.play(&ctx);
                }
                if let Some(profile) = allow {
                    self.error = None;
                    self.firewall(&ctx, profile);
                }
                if stop {
                    self.stop_session();
                }
            }
            if let Some(error) = &self.error {
                ui.label(RichText::new(error).color(BAD));
            }
            if let Some(note) = &self.note {
                ui.label(RichText::new(note).color(MUTED));
            }
            ui.add_space(10.0);
            self.more(ui);
        }));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // A running game keeps its session. Waiting for a friend does not outlive the window.
        if matches!(&self.state, State::Session(s) if s.slot.is_none()) {
            self.stop_session();
        }
        let _ = self.settings.save(&self.data);
    }
}

impl App {
    fn stop_session(&self) {
        if let State::Session(session) = &self.state {
            let _ = std::fs::write(session.plan.stop_file(), b"");
        }
    }

    #[cfg(windows)]
    fn firewall(&mut self, ctx: &egui::Context, profile: PathBuf) {
        self.work(ctx, "Waiting for Windows …", move |to, _| {
            let result = crate::windows::change_firewall(Some(&profile));
            let _ = to.send(Work::Firewall(Some(profile), result));
        });
    }
    #[cfg(unix)]
    fn firewall(&mut self, _: &egui::Context, _: PathBuf) {}
}

#[cfg(windows)]
use crate::windows::{open, steam_running};
#[cfg(unix)]
use crate::linux::steam_running;
#[cfg(unix)]
fn open(path: &Path) {
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

/// Everything between pressing Play and the session itself.
fn prepare(game: &Path, data: &Path, settings: &Settings, to: &Sender<Work>, cancel: &AtomicBool) {
    let say = |text: &str| {
        let _ = to.send(Work::Say(text.into()));
    };
    let result = (|| {
        #[cfg(unix)]
        let runner = crate::linux::find_runner(game, &say, cancel)?;
        #[cfg(unix)]
        let identity = crate::linux::old_identity(&runner);
        #[cfg(windows)]
        let identity: Option<PathBuf> = None;
        let profile = setup::prepare(game, identity.as_deref(), &say)?;
        #[cfg(windows)]
        if !settings.skip_firewall && settings.firewall_for.as_ref() != Some(&profile) {
            let _ = to.send(Work::AskFirewall(profile));
            return Ok(None);
        }
        let _ = settings;
        while steam_running() {
            say("Close Steam to continue. Co-op starts by itself afterwards.");
            std::thread::sleep(Duration::from_millis(500));
            if cancel.load(Ordering::Relaxed) {
                return Err(anyhow!(""));
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(anyhow!(""));
        }
        let log = Log::create(&data.join("logs"))?;
        Ok(Some(Plan {
            data: data.into(), game: game.into(), profile, log,
            #[cfg(unix)]
            runner,
        }))
    })();
    if let Some(result) = result.transpose() {
        let _ = to.send(Work::Ready(result));
    }
}
