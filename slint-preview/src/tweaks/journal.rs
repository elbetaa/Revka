//! The change journal: every original value a tweak replaces (so it can be undone, even after a
//! restart) and a history of what Gamekit did. Same file and format as the C# Gamekit
//! (%LOCALAPPDATA%\Revka\changes.json), so changes made by either can be undone by the other.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SavedValue {
    pub key: String,
    pub existed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Entry {
    pub time: String,
    pub tweak_id: String,
    pub title: String,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Document {
    originals: BTreeMap<String, Vec<SavedValue>>,
    history: Vec<Entry>,
}

pub struct Journal {
    path: PathBuf,
    doc: Mutex<Document>,
}

impl Journal {
    pub fn path() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| {
            std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(".local").join("share")
        });
        base.join("Revka").join("changes.json")
    }

    pub fn open() -> Journal {
        let path = Self::path();
        let doc = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_else(|_| {
                // A damaged journal never stops the app: keep a copy and start fresh.
                let _ = std::fs::copy(&path, path.with_extension("json.damaged"));
                Document::default()
            }),
            Err(_) => Document::default(),
        };
        Journal { path, doc: Mutex::new(doc) }
    }

    fn save(&self, doc: &Document) {
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.path.with_extension("json.tmp");
        if let Ok(text) = serde_json::to_string_pretty(doc) {
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &self.path);
            }
        }
    }

    pub fn has_originals(&self, id: &str) -> bool {
        self.doc.lock().unwrap().originals.get(id).is_some_and(|l| !l.is_empty())
    }

    /// Records an original value once; later calls for the same key keep the first.
    pub fn save_original(&self, id: &str, key: &str, existed: bool, kind: Option<&str>, value: Option<String>) {
        let mut doc = self.doc.lock().unwrap();
        let list = doc.originals.entry(id.to_string()).or_default();
        if list.iter().any(|v| v.key == key) {
            return;
        }
        list.push(SavedValue { key: key.into(), existed, kind: kind.map(str::to_string), value });
        self.save(&doc);
    }

    pub fn originals(&self, id: &str) -> Vec<SavedValue> {
        self.doc.lock().unwrap().originals.get(id).cloned().unwrap_or_default()
    }

    pub fn original(&self, id: &str, key: &str) -> Option<SavedValue> {
        self.originals(id).into_iter().find(|v| v.key == key)
    }

    pub fn forget(&self, id: &str) {
        let mut doc = self.doc.lock().unwrap();
        if doc.originals.remove(id).is_some() {
            self.save(&doc);
        }
    }

    pub fn record(&self, id: &str, title: &str, action: &str, error: Option<String>) {
        let mut doc = self.doc.lock().unwrap();
        doc.history.push(Entry { time: now(), tweak_id: id.into(), title: title.into(), action: action.into(), error });
        let n = doc.history.len();
        if n > 500 {
            doc.history.drain(..n - 500);
        }
        self.save(&doc);
    }

    pub fn history(&self) -> Vec<Entry> {
        self.doc.lock().unwrap().history.iter().rev().cloned().collect()
    }
}

/// Local time in the ISO form .NET writes.
fn now() -> String {
    #[cfg(windows)]
    unsafe {
        let t = windows::Win32::System::SystemInformation::GetLocalTime();
        return format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    }
    #[cfg(not(windows))]
    {
        let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        format!("@{s}")
    }
}
