//! The tweak pages (Privacy, Debloat, Services, Performance, System): their tabs and cards, and the
//! work behind the switches. Reading what's set and applying changes run on worker threads; their
//! results come back through a channel the window checks while work is going on.

use super::journal::Journal;
use super::settings::{self as winset, WinSetting};
use super::win::{self, Specs};
use super::{catalog, State, Status, Tweak};
use super::apps::{self, AppRisk, StartupApp, StoreApp};
use super::home::{self, Severity};
use crate::{AppWindow, HomeFinding, ListRow, TabItem, TweakCardData};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

pub struct PageDef {
    pub nav: &'static str,
    pub key: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub tabs: &'static [(&'static str, &'static str)],
}

pub const PAGES: [PageDef; 5] = [
    PageDef {
        nav: "privacy",
        key: "privacy",
        title: "Privacy",
        subtitle: "Stop Windows and your browsers collecting and sending data about you.",
        tabs: &[("telemetry", "Telemetry and data"), ("ads", "Ads and suggestions"), ("search", "Search"), ("sync", "Sync and clipboard"), ("ai", "AI features"), ("browsers", "Browsers")],
    },
    PageDef {
        nav: "debloat",
        key: "debloat",
        title: "Debloat",
        subtitle: "Remove what you don't use, stop software installing itself, and add the Windows features you need.",
        tabs: &[("apps", "Apps to remove"), ("installs", "Auto-installs"), ("features", "Windows features"), ("store", "OneDrive and Edge")],
    },
    PageDef {
        nav: "services",
        key: "services",
        title: "Services",
        subtitle: "Windows services that can start only when needed, or not at all. Undo puts back how each one started.",
        tabs: &[("individual", "Services")],
    },
    PageDef {
        nav: "performance",
        key: "speed",
        title: "Performance",
        subtitle: "Windows settings that help games run smoother. Every change can be undone.",
        tabs: &[("power", "Power"), ("cpu", "CPU and memory"), ("graphics", "Graphics and display"), ("input", "Devices and input"), ("network", "Network"), ("policies", "Start-up and storage")],
    },
    PageDef {
        nav: "system",
        key: "system",
        title: "System",
        subtitle: "How Windows looks and behaves, its updates, and boot and security.",
        tabs: &[
            ("desktop", "Desktop and taskbar"),
            ("start", "Start menu"),
            ("explorer", "File Explorer"),
            ("look", "Look and feel"),
            ("update", "Windows Update"),
            ("security", "Security and boot"),
            ("startup", "Start-up apps"),
            ("more", "More"),
        ],
    },
];

enum Msg {
    Specs(Specs),
    Hardware(Vec<home::Finding>),
    Status(usize, Status),
    Setting(usize, Option<bool>),
    Checked,
    /// A tweak finished: its index, whether it was applying, and the result.
    Done(usize, bool, Result<(), String>),
    Startup(Vec<StartupApp>),
    Store(Result<Vec<StoreApp>, String>),
    /// A start-up app turned back on or a Store app removed: its key, what to say, and the result.
    ListDone(String, String, Result<(), String>),
}

enum Card {
    Tweak(usize),
    Setting(usize),
}

pub struct TweakPages {
    tweaks: Vec<Tweak>,
    wins: Vec<WinSetting>,
    status: RefCell<Vec<Option<Status>>>,
    win_on: RefCell<Vec<Option<bool>>>,
    busy: RefCell<HashSet<usize>>,
    specs: RefCell<Option<Specs>>,
    hardware: RefCell<Vec<home::Finding>>,
    startup: RefCell<Option<Vec<StartupApp>>>,
    store: RefCell<Option<Result<Vec<StoreApp>, String>>>,
    loading: RefCell<HashSet<&'static str>>,
    list_busy: RefCell<HashSet<String>>,
    /// A Store app waiting for its second click.
    confirm: RefCell<Option<String>>,
    tabs: RefCell<HashMap<&'static str, String>>,
    started: Cell<bool>,
    checking: Cell<bool>,
    explorer_pending: Cell<bool>,
    message: RefCell<String>,
    journal: Arc<Journal>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    poll: slint::Timer,
    /// What the cards on screen show, to update only what changed.
    shown: RefCell<(String, String)>,
}

fn level(impact: &str) -> i32 {
    match impact {
        "high" => 2,
        "medium" => 1,
        _ => 0,
    }
}

fn risk(r: &str) -> i32 {
    match r {
        "risky" => 2,
        "moderate" => 1,
        _ => 0,
    }
}

impl TweakPages {
    pub fn new() -> Rc<TweakPages> {
        let tweaks = catalog();
        let wins = winset::all();
        let (tx, rx) = channel();
        Rc::new(TweakPages {
            status: RefCell::new(vec![None; tweaks.len()]),
            win_on: RefCell::new(vec![None; wins.len()]),
            tweaks,
            wins,
            busy: RefCell::new(HashSet::new()),
            specs: RefCell::new(None),
            hardware: RefCell::new(Vec::new()),
            startup: RefCell::new(None),
            store: RefCell::new(None),
            loading: RefCell::new(HashSet::new()),
            list_busy: RefCell::new(HashSet::new()),
            confirm: RefCell::new(None),
            tabs: RefCell::new(HashMap::new()),
            started: Cell::new(false),
            checking: Cell::new(false),
            explorer_pending: Cell::new(false),
            message: RefCell::new(String::new()),
            journal: Arc::new(Journal::open()),
            tx,
            rx,
            poll: slint::Timer::default(),
            shown: RefCell::new((String::new(), String::new())),
        })
    }

    pub fn journal(&self) -> Arc<Journal> {
        self.journal.clone()
    }

    fn page_of(nav: &str) -> Option<&'static PageDef> {
        PAGES.iter().find(|p| p.nav == nav)
    }

    /// Reads every card's state on a worker thread: Windows settings and quick registry checks
    /// first, the slow ones (PowerShell, bcdedit) last.
    fn check_all(self: &Rc<Self>, ui: &AppWindow) {
        if self.checking.get() {
            return;
        }
        self.checking.set(true);
        self.started.set(true);
        let tx = self.tx.clone();
        let tweaks = self.tweaks.clone();
        let wins = self.wins.clone();
        std::thread::spawn(move || {
            for (i, w) in wins.iter().enumerate() {
                let _ = tx.send(Msg::Setting(i, w.read()));
            }
            let specs = win::specs();
            let _ = tx.send(Msg::Specs(specs.clone()));
            let _ = tx.send(Msg::Hardware(home::hardware(&specs)));
            let slow = |t: &Tweak| matches!(t.kind.as_str(), "feature" | "tasks" | "boot" | "power-plan");
            let order: Vec<usize> = (0..tweaks.len()).filter(|&i| !slow(&tweaks[i])).chain((0..tweaks.len()).filter(|&i| slow(&tweaks[i]))).collect();
            for i in order {
                let s = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tweaks[i].detect(&specs)))
                    .unwrap_or_else(|_| Status { state: State::NotApplicable, recommended: false, note: Some("Couldn't check.".into()) });
                let _ = tx.send(Msg::Status(i, s));
            }
            let _ = tx.send(Msg::Checked);
        });
        self.start_polling(ui);
    }

    fn start_polling(self: &Rc<Self>, ui: &AppWindow) {
        if self.poll.running() {
            return;
        }
        let (me, weak) = (Rc::downgrade(self), ui.as_weak());
        self.poll.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(150), move || {
            let (Some(me), Some(ui)) = (me.upgrade(), weak.upgrade()) else { return };
            me.drain(&ui);
        });
    }

    fn drain(self: &Rc<Self>, ui: &AppWindow) {
        let mut changed = false;
        while let Ok(m) = self.rx.try_recv() {
            changed = true;
            match m {
                Msg::Specs(s) => *self.specs.borrow_mut() = Some(s),
                Msg::Hardware(h) => *self.hardware.borrow_mut() = h,
                Msg::Startup(l) => {
                    self.loading.borrow_mut().remove("startup");
                    *self.startup.borrow_mut() = Some(l);
                }
                Msg::Store(l) => {
                    self.loading.borrow_mut().remove("store");
                    *self.store.borrow_mut() = Some(l);
                }
                Msg::ListDone(key, what, r) => {
                    self.list_busy.borrow_mut().remove(&key);
                    *self.message.borrow_mut() = match r {
                        Ok(()) => what,
                        Err(e) => e,
                    };
                }
                Msg::Status(i, s) => self.status.borrow_mut()[i] = Some(s),
                Msg::Setting(i, v) => self.win_on.borrow_mut()[i] = v,
                Msg::Checked => self.checking.set(false),
                Msg::Done(i, applying, r) => {
                    self.busy.borrow_mut().remove(&i);
                    let t = &self.tweaks[i];
                    let restart = if t.requires_restart() { " Restart Windows to finish." } else { "" };
                    if r.is_ok() && t.after_change.as_deref() == Some("explorer") {
                        self.explorer_pending.set(true);
                    }
                    *self.message.borrow_mut() = match (&r, applying) {
                        (Ok(()), true) => format!("{}: applied.{restart}", t.title),
                        (Ok(()), false) => format!("{}: undone.{restart}", t.title),
                        (Err(e), _) => format!("{}: {e}", t.title),
                    };
                }
            }
        }
        if !self.checking.get() && self.busy.borrow().is_empty() && self.loading.borrow().is_empty() && self.list_busy.borrow().is_empty() {
            self.poll.stop();
        }
        if changed {
            self.show(ui);
        }
    }

    /// Fills the page on screen, if it's a tweak page.
    pub fn show(self: &Rc<Self>, ui: &AppWindow) {
        let nav = ui.get_page().to_string();
        if nav == "home" || nav == "history" {
            if !self.started.get() {
                self.check_all(ui);
            }
            if *self.shown.borrow() != (nav.clone(), String::new()) {
                self.message.borrow_mut().clear();
                *self.shown.borrow_mut() = (nav.clone(), String::new());
            }
            if nav == "home" {
                self.show_home(ui);
            } else {
                self.show_history(ui);
            }
            return;
        }
        let Some(page) = Self::page_of(&nav) else { return };
        if !self.started.get() {
            self.check_all(ui);
        }
        let tab = self.tabs.borrow().get(page.key).cloned().unwrap_or_else(|| page.tabs[0].0.to_string());
        let expert = ui.get_expert_mode();
        ui.set_tweak_title(page.title.into());
        ui.set_tweak_subtitle(page.subtitle.into());
        ui.set_tweak_tab(tab.as_str().into());
        ui.set_tweaks_checking(self.checking.get());
        ui.set_explorer_pending(self.explorer_pending.get());
        // Searching: every tweak and Windows setting of every tweak page, each tagged with where it lives.
        let query = ui.get_tweak_search().trim().to_lowercase();
        if !query.is_empty() {
            let key = (format!("search:{query}"), String::new());
            let fresh = *self.shown.borrow() != key;
            *self.shown.borrow_mut() = key;
            ui.set_tweak_list_mode(false);
            let words: Vec<&str> = query.split_whitespace().collect();
            let hit = |text: String| words.iter().all(|w| text.contains(w));
            let mut found: Vec<(Card, String)> = Vec::new();
            for (i, t) in self.tweaks.iter().enumerate() {
                if hit(format!("{} {} {}", t.title, t.summary, t.full_details()).to_lowercase()) {
                    found.push((Card::Tweak(i), t.place.clone()));
                }
            }
            for (i, w) in self.wins.iter().enumerate() {
                if hit(format!("{} {}", w.title, w.description).to_lowercase()) {
                    found.push((Card::Setting(i), w.place().to_string()));
                }
            }
            let data: Vec<TweakCardData> = found
                .iter()
                .map(|(c, place)| {
                    let mut d = self.card_data(c, expert);
                    // "Privacy, Search" in front of the card's own tags.
                    let (pk, tk) = place.split_once('/').unwrap_or((place.as_str(), ""));
                    let where_ = PAGES.iter().find(|p| p.key == pk).map(|p| {
                        let tab = p.tabs.iter().find(|(k, _)| *k == tk).map(|(_, t)| *t).unwrap_or("");
                        if p.tabs.len() > 1 && !tab.is_empty() { format!("{}, {}", p.title, tab) } else { p.title.to_string() }
                    });
                    if let Some(w) = where_ {
                        d.tags = if d.tags.is_empty() { w.into() } else { format!("{w} · {}", d.tags).into() };
                    }
                    d
                })
                .collect();
            let model = ui.get_tweak_cards();
            if !fresh && model.row_count() == data.len() {
                for (i, d) in data.into_iter().enumerate() {
                    if model.row_data(i).as_ref() != Some(&d) {
                        model.set_row_data(i, d);
                    }
                }
            } else {
                ui.set_tweak_cards(ModelRc::new(VecModel::from(data)));
            }
            ui.set_tweak_empty(format!("No tweak matches “{}”.", ui.get_tweak_search().trim()).into());
            ui.set_tweak_message(match found.len() {
                0 => SharedString::new(),
                1 => "1 found on the tweak pages".into(),
                n => format!("{n} found on the tweak pages").into(),
            });
            ui.set_suggested_count(0);
            return;
        }
        if self.shown.borrow().0.starts_with("search:") {
            // Back from a search: the tab's own cards again.
            *self.shown.borrow_mut() = (String::new(), String::new());
            ui.set_tweak_tabs(ModelRc::new(VecModel::from(page.tabs.iter().map(|(k, t)| TabItem { key: (*k).into(), title: (*t).into() }).collect::<Vec<_>>())));
            return self.show(ui);
        }

        // A message belongs to the tab it was made on.
        if *self.shown.borrow() != (nav.clone(), tab.clone()) {
            self.message.borrow_mut().clear();
            *self.confirm.borrow_mut() = None;
        }
        ui.set_tweak_message(self.message.borrow().as_str().into());
        let tabs: Vec<TabItem> = page.tabs.iter().map(|(k, t)| TabItem { key: (*k).into(), title: (*t).into() }).collect();
        let place = format!("{}/{}", page.key, tab);
        let new_page = *self.shown.borrow() != (nav.clone(), tab.clone());
        if new_page {
            ui.set_tweak_tabs(ModelRc::new(VecModel::from(tabs)));
            *self.shown.borrow_mut() = (nav.clone(), tab.clone());
        }

        let list = self.list_rows(ui, &place);
        ui.set_tweak_list_mode(list.is_some());
        if let Some((note, rows)) = list {
            ui.set_tweak_list_note(note.into());
            let model = ui.get_tweak_list();
            if !new_page && model.row_count() == rows.len() {
                for (i, r) in rows.into_iter().enumerate() {
                    if model.row_data(i).as_ref() != Some(&r) {
                        model.set_row_data(i, r);
                    }
                }
            } else {
                ui.set_tweak_list(ModelRc::new(VecModel::from(rows)));
            }
        }
        let cards = self.cards(&place);
        let data: Vec<TweakCardData> = cards.iter().map(|c| self.card_data(c, expert)).collect();
        let model = ui.get_tweak_cards();
        if !new_page && model.row_count() == data.len() {
            for (i, d) in data.into_iter().enumerate() {
                if model.row_data(i).as_ref() != Some(&d) {
                    model.set_row_data(i, d);
                }
            }
        } else {
            ui.set_tweak_cards(ModelRc::new(VecModel::from(data)));
        }
        ui.set_tweak_empty("Nothing here for this PC.".into());

        // "Apply the N suggested" counts this tab only (hidden when it has none).
        let count = self.suggested(page.key, &tab, expert).len();
        ui.set_suggested_count(count as i32);
    }

    fn cards(&self, place: &str) -> Vec<Card> {
        let mut out: Vec<Card> = self.tweaks.iter().enumerate().filter(|(_, t)| t.place == place).map(|(i, _)| Card::Tweak(i)).collect();
        out.extend(self.wins.iter().enumerate().filter(|(_, w)| w.place() == place).map(|(i, _)| Card::Setting(i)));
        out
    }

    fn card_data(&self, c: &Card, expert: bool) -> TweakCardData {
        match c {
            Card::Tweak(i) => {
                let t = &self.tweaks[*i];
                let st = self.status.borrow()[*i].clone();
                let busy = self.busy.borrow().contains(i);
                let available = st.as_ref().is_some_and(|s| s.state != State::NotApplicable);
                let locked = t.risk == "risky" && !expert;
                let mut tags = Vec::new();
                if t.requires_restart() {
                    tags.push("Restart");
                }
                if locked {
                    tags.push("Expert mode");
                }
                if t.after_change.as_deref() == Some("explorer") {
                    tags.push("Restarts File Explorer");
                }
                TweakCardData {
                    id: t.id.as_str().into(),
                    title: t.title.as_str().into(),
                    summary: t.summary.as_str().into(),
                    details: t.full_details().into(),
                    on: st.as_ref().is_some_and(|s| s.state == State::Applied),
                    can_switch: available && !locked && !busy,
                    busy,
                    available: st.is_none() || available,
                    level: level(&t.impact),
                    risk: risk(&t.risk),
                    suggested: st.as_ref().is_some_and(|s| s.recommended && s.state == State::NotApplied) && t.risk == "safe",
                    tags: tags.join(" · ").into(),
                    note: match &st {
                        None => "Checking…".into(),
                        Some(s) => s.note.clone().unwrap_or_default().into(),
                    },
                    choices: ModelRc::default(),
                    choice: 0,
                }
            }
            Card::Setting(i) => {
                let w = &self.wins[*i];
                let on = self.win_on.borrow()[*i];
                TweakCardData {
                    id: format!("set-{}", w.id).into(),
                    title: w.title.as_str().into(),
                    summary: w.description.as_str().into(),
                    details: "A Windows setting: switch it back to undo.".into(),
                    on: on.unwrap_or(false),
                    can_switch: on.is_some(),
                    busy: false,
                    available: on.is_some() || !self.started.get() || self.checking.get(),
                    level: -1,
                    risk: 0,
                    suggested: false,
                    tags: if w.needs_explorer() { "Restarts File Explorer".into() } else { SharedString::new() },
                    note: if on.is_none() && !self.checking.get() { "Can't be read on this PC.".into() } else { SharedString::new() },
                    choices: if w.kind == "choice" { ModelRc::new(VecModel::from(w.options.iter().map(|o| SharedString::from(o.label.as_str())).collect::<Vec<_>>())) } else { ModelRc::default() },
                    choice: if w.kind == "choice" { w.choice().unwrap_or(w.default_index) as i32 } else { 0 },
                }
            }
        }
    }

    fn suggested(&self, page_key: &str, tab: &str, expert: bool) -> Vec<usize> {
        let st = self.status.borrow();
        self.tweaks
            .iter()
            .enumerate()
            .filter(|(i, t)| {
                t.page() == page_key
                    && t.tab() == tab
                    && t.risk == "safe"
                    && (expert || t.risk != "risky")
                    && st[*i].as_ref().is_some_and(|s| s.recommended && s.state == State::NotApplied)
                    && !self.busy.borrow().contains(i)
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn run(self: &Rc<Self>, ui: &AppWindow, i: usize, apply: bool) {
        let Some(specs) = self.specs.borrow().clone() else { return };
        if !self.busy.borrow_mut().insert(i) {
            return;
        }
        let (t, j, tx) = (self.tweaks[i].clone(), self.journal.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if apply {
                    let r = t.apply(&j, &specs);
                    if r.is_err() {
                        // Put back anything already changed before reporting.
                        let _ = t.revert(&j, &specs);
                    }
                    r
                } else {
                    t.revert(&j, &specs)
                }
            }))
            .unwrap_or_else(|_| Err("Something went wrong.".into()));
            let action = match (&r, apply) {
                (Ok(()), true) => "Applied",
                (Ok(()), false) => "Undone",
                (Err(_), true) => "Apply failed",
                (Err(_), false) => "Undo failed",
            };
            j.record(&t.id, &t.title, action, r.as_ref().err().cloned());
            // Read it again before saying it's done.
            let _ = tx.send(Msg::Status(i, t.detect(&specs)));
            let _ = tx.send(Msg::Done(i, apply, r));
        });
        self.start_polling(ui);
        self.show(ui);
    }

    pub fn toggled(self: &Rc<Self>, ui: &AppWindow, id: &str, on: bool) {
        if let Some(sid) = id.strip_prefix("set-") {
            if let Some(i) = self.wins.iter().position(|w| w.id == sid) {
                let w = &self.wins[i];
                *self.message.borrow_mut() = match w.write(on) {
                    Ok(()) => {
                        if w.needs_explorer() {
                            self.explorer_pending.set(true);
                        }
                        format!("{}: {}.", w.title, if on { "on" } else { "off" })
                    }
                    Err(e) => format!("{}: {e}", w.title),
                };
                self.win_on.borrow_mut()[i] = w.read();
            }
        } else if let Some(i) = self.tweaks.iter().position(|t| t.id == id) {
            self.run(ui, i, on);
            return;
        }
        self.show(ui);
    }

    /// A Windows setting with several options: the one picked.
    pub fn chosen(self: &Rc<Self>, ui: &AppWindow, id: &str, index: i32) {
        if let Some(i) = self.wins.iter().position(|w| Some(w.id.as_str()) == id.strip_prefix("set-")) {
            let w = &self.wins[i];
            *self.message.borrow_mut() = match w.choose(index.max(0) as usize) {
                Ok(()) => {
                    if w.needs_explorer() {
                        self.explorer_pending.set(true);
                    }
                    format!("{}: {}.", w.title, w.options.get(index as usize).map_or("", |o| o.label.as_str()))
                }
                Err(e) => format!("{}: {e}", w.title),
            };
            self.win_on.borrow_mut()[i] = w.read();
        }
        self.show(ui);
    }

    pub fn apply_suggested(self: &Rc<Self>, ui: &AppWindow) {
        let Some(page) = Self::page_of(&ui.get_page()) else { return };
        let tab = ui.get_tweak_tab().to_string();
        for i in self.suggested(page.key, &tab, ui.get_expert_mode()) {
            self.run(ui, i, true);
        }
    }

    pub fn pick_tab(self: &Rc<Self>, ui: &AppWindow, tab: &str) {
        if let Some(page) = Self::page_of(&ui.get_page()) {
            self.tabs.borrow_mut().insert(page.key, tab.to_string());
        }
        self.show(ui);
    }

    pub fn restart_explorer(self: &Rc<Self>, ui: &AppWindow) {
        win::restart_explorer();
        self.explorer_pending.set(false);
        self.show(ui);
    }

    /// The readiness score on Home.
    fn show_home(&self, ui: &AppWindow) {
        let (score, verdict, findings) = home::report(&self.tweaks, &self.status.borrow(), &self.hardware.borrow());
        let checking = self.checking.get();
        let busy = self.busy.borrow();
        let rows: Vec<HomeFinding> = findings
            .iter()
            .map(|f| {
                let running = f.action.strip_prefix("apply:").and_then(|id| self.tweaks.iter().position(|t| t.id == id)).is_some_and(|i| busy.contains(&i));
                HomeFinding {
                    severity: match f.severity {
                        Severity::Good => 0,
                        Severity::Info => 1,
                        Severity::Suggestion => 2,
                        Severity::Warning => 3,
                    },
                    title: f.title.as_str().into(),
                    detail: f.detail.as_str().into(),
                    action: f.action.as_str().into(),
                    action_label: if running { "Applying…".into() } else { f.action_label.as_str().into() },
                    busy: running,
                }
            })
            .collect();
        let fixable = findings.iter().filter(|f| f.action.starts_with("apply:")).count();
        ui.set_home_total(rows.len() as i32);
        let mut rows = rows;
        if !ui.get_home_show_all() {
            rows.truncate(4);
        }
        ui.set_home_score(score);
        ui.set_home_verdict(if checking && self.specs.borrow().is_none() { "Checking…".into() } else { verdict.into() });
        ui.set_home_checking(checking);
        ui.set_home_fixable(fixable as i32);
        ui.set_home_message(self.message.borrow().as_str().into());
        let model = ui.get_home_findings();
        if model.row_count() == rows.len() {
            for (i, r) in rows.into_iter().enumerate() {
                if model.row_data(i).as_ref() != Some(&r) {
                    model.set_row_data(i, r);
                }
            }
        } else {
            ui.set_home_findings(ModelRc::new(VecModel::from(rows)));
        }
    }

    /// A finding's button on Home.
    pub fn home_action(self: &Rc<Self>, ui: &AppWindow, action: &str) {
        if let Some(id) = action.strip_prefix("apply:") {
            if let Some(i) = self.tweaks.iter().position(|t| t.id == id) {
                self.run(ui, i, true);
            }
        } else if let Some(page) = action.strip_prefix("nav:") {
            ui.invoke_nav_clicked(page.into());
        } else {
            self.show_home(ui);
        }
    }

    /// "Apply the N fixes" on Home.
    pub fn home_apply_all(self: &Rc<Self>, ui: &AppWindow) {
        let (_, _, findings) = home::report(&self.tweaks, &self.status.borrow(), &self.hardware.borrow());
        for f in findings {
            if let Some(id) = f.action.strip_prefix("apply:") {
                if let Some(i) = self.tweaks.iter().position(|t| t.id == id) {
                    self.run(ui, i, true);
                }
            }
        }
    }

    fn load(self: &Rc<Self>, ui: &AppWindow, what: &'static str) {
        if !self.loading.borrow_mut().insert(what) {
            return;
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(match what {
                "startup" => Msg::Startup(apps::startup_apps()),
                _ => Msg::Store(apps::store_apps()),
            });
        });
        self.start_polling(ui);
    }

    /// The tabs that are lists rather than switches: their note and rows.
    fn list_rows(self: &Rc<Self>, ui: &AppWindow, place: &str) -> Option<(String, Vec<ListRow>)> {
        let busy = self.list_busy.borrow().clone();
        match place {
            "system/startup" => {
                if self.startup.borrow().is_none() {
                    self.load(ui, "startup");
                    return Some(("Looking for apps that start with Windows…".into(), Vec::new()));
                }
                let list = self.startup.borrow().clone().unwrap_or_default();
                let off = list.iter().filter(|a| !a.on).count();
                let note = format!(
                    "{} {} with Windows{}. Turning one off stops it starting with Windows; it stays installed and can be turned back on here or in Task Manager.",
                    plural(list.len() - off, "app", "apps"),
                    if list.len() - off == 1 { "starts" } else { "start" },
                    match off {
                        0 => String::new(),
                        1 => ", 1 is turned off".into(),
                        n => format!(", {n} are turned off"),
                    }
                );
                let rows = list
                    .iter()
                    .map(|a| {
                        let key = format!("startup:{}", a.id);
                        let running = busy.contains(&key);
                        ListRow {
                            title: a.name.as_str().into(),
                            detail: format!("{} · {}", a.location, a.command).into(),
                            badge: if a.on { "On".into() } else { "Off".into() },
                            badge_kind: if a.on { 1 } else { 0 },
                            action: match (a.on, running) {
                                (true, true) => "Turning off…".into(),
                                (true, false) => "Turn off".into(),
                                (false, true) => "Turning on…".into(),
                                (false, false) => "Turn back on".into(),
                            },
                            busy: running,
                            key: key.into(),
                        }
                    })
                    .collect();
                Some((note, rows))
            }
            "debloat/apps" => {
                let loaded = self.store.borrow().clone();
                let Some(result) = loaded else {
                    self.load(ui, "store");
                    return Some(("Looking for installed apps (this takes a few seconds)…".into(), Vec::new()));
                };
                let list = match result {
                    Ok(l) => l,
                    Err(e) => return Some((e, Vec::new())),
                };
                let confirm = self.confirm.borrow().clone();
                let rows = list
                    .iter()
                    .map(|a| {
                        let key = format!("store:{}", a.full_name);
                        let running = busy.contains(&key);
                        ListRow {
                            title: a.name.as_str().into(),
                            detail: a.note.as_str().into(),
                            badge: match a.risk {
                                AppRisk::Safe => "Safe to remove".into(),
                                AppRisk::Caution => "Think first".into(),
                                AppRisk::Unknown => "Not known".into(),
                            },
                            badge_kind: match a.risk {
                                AppRisk::Safe => 1,
                                AppRisk::Caution => 2,
                                AppRisk::Unknown => 0,
                            },
                            action: if running {
                                "Removing…".into()
                            } else if confirm.as_deref() == Some(key.as_str()) {
                                "Click to confirm".into()
                            } else {
                                "Remove".into()
                            },
                            busy: running,
                            key: key.into(),
                        }
                    })
                    .collect();
                Some((
                    format!("{} can be removed. Removing one takes it off for your account; most can be installed again from the Microsoft Store.", plural(list.len(), "app", "apps")),
                    rows,
                ))
            }
            _ => None,
        }
    }

    /// A button on a list tab.
    pub fn list_action(self: &Rc<Self>, ui: &AppWindow, key: &str) {
        if self.list_busy.borrow().contains(key) {
            return;
        }
        if let Some(id) = key.strip_prefix("startup:") {
            let Some(app) = self.startup.borrow().as_ref().and_then(|l| l.iter().find(|a| a.id == id).cloned()) else { return };
            self.list_busy.borrow_mut().insert(key.to_string());
            let (tx, j, key) = (self.tx.clone(), self.journal.clone(), key.to_string());
            std::thread::spawn(move || {
                let on = !app.on;
                let r = apps::set_startup(&app.id, on);
                let what = match (on, r.is_ok()) {
                    (true, true) => "Turned back on",
                    (true, false) => "Turn on failed",
                    (false, true) => "Turned off",
                    (false, false) => "Turn off failed",
                };
                j.record(&format!("startup-{}", app.name), &format!("Start-up app: {}", app.name), what, r.as_ref().err().cloned());
                let _ = tx.send(Msg::Startup(apps::startup_apps()));
                let done = if on { format!("{} starts with Windows again.", app.name) } else { format!("{} no longer starts with Windows.", app.name) };
                let _ = tx.send(Msg::ListDone(key, done, r));
            });
        } else if let Some(full) = key.strip_prefix("store:") {
            // Removing asks for a second click.
            if self.confirm.borrow().as_deref() != Some(key) {
                *self.confirm.borrow_mut() = Some(key.to_string());
                self.show(ui);
                return;
            }
            *self.confirm.borrow_mut() = None;
            let Some(app) = self.store.borrow().as_ref().and_then(|r| r.as_ref().ok()).and_then(|l| l.iter().find(|a| a.full_name == full).cloned()) else { return };
            self.list_busy.borrow_mut().insert(key.to_string());
            let (tx, j, key) = (self.tx.clone(), self.journal.clone(), key.to_string());
            std::thread::spawn(move || {
                let r = apps::remove_store_app(&app.full_name);
                j.record(&format!("app-{}", app.package), &format!("App: {}", app.name), if r.is_ok() { "Removed" } else { "Remove failed" }, r.as_ref().err().cloned());
                if r.is_ok() {
                    #[cfg(not(windows))]
                    {
                        let _ = tx.send(Msg::Store(apps::store_apps().map(|l| l.into_iter().filter(|a| a.full_name != app.full_name).collect())));
                    }
                    #[cfg(windows)]
                    {
                        let _ = tx.send(Msg::Store(apps::store_apps()));
                    }
                }
                let _ = tx.send(Msg::ListDone(key, format!("{} removed.", app.name), r));
            });
        }
        self.start_polling(ui);
        self.show(ui);
    }

    /// Tweaks Revka applied that are still in place.
    fn changed(&self) -> Vec<usize> {
        let history = self.journal.history();
        let st = self.status.borrow();
        (0..self.tweaks.len())
            .filter(|&i| {
                let id = &self.tweaks[i].id;
                let applied = st[i].as_ref().is_some_and(|s| s.state == State::Applied);
                let by_gamekit = self.journal.has_originals(id) || history.iter().find(|e| &e.tweak_id == id).is_some_and(|e| e.action == "Applied");
                applied && by_gamekit
            })
            .collect()
    }

    /// The History page: what Revka changed that's still in place, and everything it did.
    fn show_history(&self, ui: &AppWindow) {
        let busy = self.busy.borrow();
        let changed: Vec<ListRow> = self
            .changed()
            .into_iter()
            .map(|i| {
                let t = &self.tweaks[i];
                let running = busy.contains(&i);
                ListRow {
                    key: format!("undo:{}", t.id).into(),
                    title: t.title.as_str().into(),
                    detail: t.summary.as_str().into(),
                    badge: SharedString::default(),
                    badge_kind: 0,
                    action: if running { "Undoing…".into() } else { "Undo".into() },
                    busy: running,
                }
            })
            .collect();
        let log: Vec<ListRow> = self
            .journal
            .history()
            .into_iter()
            .take(200)
            .map(|e| ListRow {
                key: SharedString::default(),
                title: e.title.as_str().into(),
                detail: match &e.error {
                    Some(err) => format!("{} · {err}", when(&e.time)).into(),
                    None => when(&e.time).into(),
                },
                badge: e.action.as_str().into(),
                badge_kind: if e.error.is_some() { 2 } else { 0 },
                action: SharedString::default(),
                busy: false,
            })
            .collect();
        ui.set_history_checking(self.checking.get());
        ui.set_history_message(self.message.borrow().as_str().into());
        set_rows(&ui.get_history_changed(), changed, |m| ui.set_history_changed(m));
        set_rows(&ui.get_history_log(), log, |m| ui.set_history_log(m));
    }

    /// "Undo" on the History page, or "Undo everything".
    pub fn history_action(self: &Rc<Self>, ui: &AppWindow, key: &str) {
        let targets: Vec<usize> = if key == "undo-all" {
            self.changed()
        } else if let Some(id) = key.strip_prefix("undo:") {
            self.tweaks.iter().position(|t| t.id == id).into_iter().collect()
        } else {
            Vec::new()
        };
        for i in targets {
            self.run(ui, i, false);
        }
        self.show(ui);
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Updates a list in place when only rows changed, so the page doesn't jump.
fn set_rows(model: &ModelRc<ListRow>, rows: Vec<ListRow>, replace: impl FnOnce(ModelRc<ListRow>)) {
    if model.row_count() == rows.len() {
        for (i, r) in rows.into_iter().enumerate() {
            if model.row_data(i).as_ref() != Some(&r) {
                model.set_row_data(i, r);
            }
        }
    } else {
        replace(ModelRc::new(VecModel::from(rows)));
    }
}

/// "2026-12-19T17:51:03…" → "19 Dec 2026, 17:51".
fn when(time: &str) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let num = |a: usize, b: usize| time.get(a..b).and_then(|v| v.parse::<usize>().ok());
    match (num(0, 4), num(5, 7), num(8, 10), time.get(11..16)) {
        (Some(y), Some(m), Some(d), Some(hm)) if (1..=12).contains(&m) => format!("{d} {} {y}, {hm}", MONTHS[m - 1]),
        _ => time.to_string(),
    }
}
