//! The DNS section of the Network page.

use super::dns::{self, Adapter, PROVIDERS};
use super::{update, Tools};
use crate::{AppWindow, BarRow};
use slint::SharedString;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

pub enum Msg {
    Adapters(Vec<Adapter>),
    Times(HashMap<String, Option<f32>>),
    Done(String),
}

#[derive(Default)]
pub struct State {
    adapters: RefCell<Option<Vec<Adapter>>>,
    times: RefCell<HashMap<String, Option<f32>>>,
    testing: Cell<bool>,
    busy: Cell<bool>,
    message: RefCell<String>,
}

fn ms(t: Option<&Option<f32>>) -> String {
    match t {
        Some(Some(v)) => format!("{v:.0} ms"),
        Some(None) => "No answer".into(),
        None => String::new(),
    }
}

impl Tools {
    pub(super) fn dns_msg(&self, m: Msg) {
        let st = &self.dns;
        match m {
            Msg::Adapters(a) => *st.adapters.borrow_mut() = Some(a),
            Msg::Times(t) => {
                st.times.borrow_mut().extend(t);
                st.testing.set(false);
            }
            Msg::Done(s) => {
                st.busy.set(false);
                *st.message.borrow_mut() = s;
            }
        }
    }

    fn dns_load(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(super::Msg::Dns(Msg::Adapters(dns::adapters())));
        });
    }

    fn dns_test(&self) {
        let st = &self.dns;
        if st.testing.get() {
            return;
        }
        st.testing.set(true);
        let mut servers: Vec<String> = PROVIDERS.iter().map(|p| p.servers[0].to_string()).collect();
        if let Some(a) = st.adapters.borrow().as_ref() {
            servers.extend(a.iter().flat_map(|a| a.servers.first().cloned()));
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let handles: Vec<_> = servers.into_iter().map(|s| std::thread::spawn(move || (s.clone(), dns::lookup_time(&s)))).collect();
            let times = handles.into_iter().filter_map(|h| h.join().ok()).collect();
            let _ = tx.send(super::Msg::Dns(Msg::Times(times)));
        });
    }

    pub(super) fn show_dns(&self, ui: &AppWindow) {
        let st = &self.dns;
        let adapters = st.adapters.borrow().clone();
        let Some(adapters) = adapters else {
            if !st.busy.get() && st.times.borrow().is_empty() && !st.testing.get() {
                // First time on the page: read the adapters, then time the servers.
                st.busy.set(true);
                self.dns_load();
            }
            ui.set_dns_note("Reading your network adapters…".into());
            return;
        };
        if st.busy.get() && st.message.borrow().is_empty() && st.times.borrow().is_empty() {
            st.busy.set(false);
            self.dns_test();
        }
        let current: Vec<String> = adapters.first().map(|a| a.servers.clone()).unwrap_or_default();
        let in_use = dns::provider_of(&current).map(|p| p.id);
        let times = st.times.borrow();
        let busy = st.busy.get();
        let mut rows = Vec::new();
        let router = current.first().cloned().unwrap_or_default();
        rows.push(BarRow {
            key: "auto".into(),
            title: "Automatic".into(),
            detail: if in_use.is_none() && !router.is_empty() { format!("From your router or internet provider: {}", current.join(", ")).into() } else { "Whatever your router or internet provider hands out.".into() },
            value: if in_use.is_none() { format!("{}{}", if router.is_empty() { String::new() } else { ms(times.get(&router)) }, if router.is_empty() { "In use" } else { " · in use" }).into() } else { SharedString::default() },
            action: if in_use.is_some() { "Use".into() } else { SharedString::default() },
            busy,
            ..Default::default()
        });
        let best = PROVIDERS.iter().filter_map(|p| times.get(p.servers[0]).copied().flatten().map(|t| (p.id, t))).min_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
        for p in &PROVIDERS {
            let used = in_use == Some(p.id);
            let t = ms(times.get(p.servers[0]));
            let fastest = best.is_some_and(|(id, _)| id == p.id);
            rows.push(BarRow {
                key: p.id.into(),
                title: if fastest { format!("{} · fastest from here", p.name).into() } else { p.name.into() },
                detail: format!("{}, {} · {}", p.servers[0], p.servers[1], p.note).into(),
                value: if used { format!("{t} · in use").into() } else { t.into() },
                action: if used { SharedString::default() } else { "Use".into() },
                busy,
                ..Default::default()
            });
        }
        let names: Vec<&str> = adapters.iter().map(|a| a.name.as_str()).collect();
        let msg = st.message.borrow().clone();
        let note = if !msg.is_empty() {
            msg
        } else if st.testing.get() {
            "Timing each server…".into()
        } else if names.is_empty() {
            "No connected network adapter found.".into()
        } else {
            format!("Changes apply to {}. Times are how long each server takes to answer from here.", names.join(", "))
        };
        ui.set_dns_note(note.into());
        ui.set_dns_busy(busy || st.testing.get());
        update(&ui.get_dns_rows(), rows, |m| ui.set_dns_rows(m));
    }

    /// "test", "flush", or a row's key ("auto" or a provider).
    pub fn dns_action(&self, ui: &AppWindow, key: &str) {
        let st = &self.dns;
        match key {
            "test" => {
                st.message.borrow_mut().clear();
                self.dns_test();
            }
            "flush" => {
                *st.message.borrow_mut() = match dns::flush() {
                    Ok(()) => "DNS cache emptied.".into(),
                    Err(e) => e,
                };
            }
            _ => {
                if st.busy.get() {
                    return;
                }
                let Some(adapters) = st.adapters.borrow().clone() else { return };
                let provider = PROVIDERS.iter().find(|p| p.id == key);
                let label = provider.map_or("automatic DNS", |p| p.name).to_string();
                st.busy.set(true);
                *st.message.borrow_mut() = format!("Switching to {label}…");
                let (tx, id) = (self.tx.clone(), key.to_string());
                std::thread::spawn(move || {
                    let p = PROVIDERS.iter().find(|p| p.id == id);
                    let r = dns::set(&adapters, p);
                    let _ = tx.send(super::Msg::Dns(Msg::Adapters(if cfg!(windows) { dns::adapters() } else { adapters.iter().map(|a| Adapter { servers: p.map_or(vec!["192.168.1.1".into()], |p| p.servers.iter().map(|s| s.to_string()).collect()), ..a.clone() }).collect() })));
                    let _ = tx.send(super::Msg::Dns(Msg::Done(match r {
                        Ok(()) => format!("Now using {label}."),
                        Err(e) => e,
                    })));
                });
            }
        }
        self.show_dns(ui);
    }
}
