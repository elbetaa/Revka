//! Windows settings shown as switches on the tweak pages (on = the feature is on). They change at
//! once and switching back undoes them, so they don't go through the journal.

use super::reg::{self, Hive, Value};
use serde::Deserialize;

const SETTINGS: &str = include_str!("../../res/tweaks/settings.json");
const ICONS: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\HideDesktopIcons\NewStartPanel";
const CLASSIC_MENU: &str = r"Software\Classes\CLSID\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}";
const SHELL_ICONS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\Shell Icons";

/// Settings a tweak already covers, left out so nothing shows twice.
const COVERED: [&str; 4] = ["game-mode", "background-recording", "hags", "mouse-acceleration"];

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WinSetting {
    pub kind: String,
    pub id: String,
    pub group: String,
    pub title: String,
    pub description: String,
    pub hive: Option<String>,
    pub path: Option<String>,
    pub name: Option<String>,
    pub on: Option<serde_json::Value>,
    pub off: Option<serde_json::Value>,
    #[serde(default)]
    pub default_on: bool,
    #[serde(default)]
    pub explorer: bool,
    pub clsid: Option<String>,
    /// Puts it on another tab than its group's.
    pub place: Option<String>,
    /// A choice of several values (kind "choice"): what the dropdown shows and writes.
    #[serde(default)]
    pub options: Vec<ChoiceOption>,
    #[serde(default)]
    pub default_index: usize,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ChoiceOption {
    pub label: String,
    /// The value written; null removes it (Windows' default).
    pub value: serde_json::Value,
}

pub fn all() -> Vec<WinSetting> {
    let list: Vec<WinSetting> = serde_json::from_str(SETTINGS).expect("settings.json");
    list.into_iter().filter(|s| !COVERED.contains(&s.id.as_str())).collect()
}

impl WinSetting {
    pub fn place(&self) -> String {
        if let Some(p) = &self.place {
            return p.clone();
        }
        match self.id.as_str() {
            "bing-search" => "privacy/search".into(),
            "clipboard-history" => "privacy/sync".into(),
            _ => match self.group.as_str() {
                "desktop" | "taskbar" => "system/desktop".into(),
                "explorer" => "system/explorer".into(),
                "gaming" => "speed/graphics".into(),
                _ => "system/more".into(),
            },
        }
    }

    pub fn needs_explorer(&self) -> bool {
        self.explorer || matches!(self.id.as_str(), "shortcut-arrows" | "classic-menu")
    }

    fn hive(&self) -> Hive {
        Hive::parse(self.hive.as_deref().unwrap_or("cu")).unwrap_or(Hive::CurrentUser)
    }

    fn json_value(v: &serde_json::Value) -> Option<Value> {
        match v {
            serde_json::Value::Number(n) => Some(Value::Dword(n.as_i64()? as u32)),
            serde_json::Value::String(s) => Some(Value::Str(s.clone())),
            _ => None,
        }
    }

    /// On or off; None when it can't be read on this PC.
    pub fn read(&self) -> Option<bool> {
        let cu = Hive::CurrentUser;
        match self.kind.as_str() {
            "choice" => self.choice().map(|_| true),
            // Handled by the app itself (on = Windows' normal behaviour).
            "app" => Some(match self.id.as_str() {
                "snip-key" => !crate::keyblock::blocked(),
                _ => true,
            }),
            "dword" | "string" => {
                let path = self.path.as_deref()?;
                let name = self.name.as_deref()?;
                let on = Self::json_value(self.on.as_ref()?)?;
                Some(match reg::read(self.hive(), path, name) {
                    Some(cur) if self.kind == "dword" => match (cur.as_number(), on.as_number()) {
                        (Some(a), Some(b)) => a == b,
                        _ => self.default_on,
                    },
                    Some(cur) => cur.as_text() == on.as_text(),
                    None => self.default_on,
                })
            }
            "icon" => Some(match reg::read(cu, ICONS, self.clsid.as_deref()?).and_then(|v| v.as_number()) {
                Some(v) => v == 0,
                None => self.default_on,
            }),
            _ => match self.id.as_str() {
                "shortcut-arrows" => Some(reg::read(Hive::LocalMachine, SHELL_ICONS, "29").is_none()),
                "dark-mode" => Some(reg::read(cu, r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "AppsUseLightTheme").and_then(|v| v.as_number()) == Some(0)),
                "classic-menu" => Some(reg::exists(cu, &format!(r"{CLASSIC_MENU}\InprocServer32"))),
                "fullscreen-optimizations" => Some(reg::read(cu, r"System\GameConfigStore", "GameDVR_FSEBehaviorMode").and_then(|v| v.as_number()) != Some(2)),
                _ => None,
            },
        }
    }

    /// Which option is set now (the default when nothing is set).
    pub fn choice(&self) -> Option<usize> {
        let (path, name) = (self.path.as_deref()?, self.name.as_deref()?);
        let cur = reg::read(self.hive(), path, name);
        Some(match cur {
            None => self.options.iter().position(|o| o.value.is_null()).unwrap_or(self.default_index),
            Some(c) => self
                .options
                .iter()
                .position(|o| match Self::json_value(&o.value) {
                    Some(v) => v.as_number().is_some() && v.as_number() == c.as_number() || v.as_text().is_some() && v.as_text() == c.as_text(),
                    None => false,
                })
                .unwrap_or(self.default_index),
        })
    }

    pub fn choose(&self, index: usize) -> Result<(), String> {
        let o = self.options.get(index).ok_or("No such choice.")?;
        let (path, name) = (self.path.as_deref().unwrap_or(""), self.name.as_deref().unwrap_or(""));
        match Self::json_value(&o.value) {
            Some(v) => reg::write(self.hive(), path, name, &v),
            None => {
                reg::delete(self.hive(), path, name);
                Ok(())
            }
        }
    }

    pub fn write(&self, on: bool) -> Result<(), String> {
        let cu = Hive::CurrentUser;
        match self.kind.as_str() {
            "dword" | "string" => {
                let (path, name) = (self.path.as_deref().unwrap_or(""), self.name.as_deref().unwrap_or(""));
                let v = if on { self.on.as_ref() } else { self.off.as_ref() };
                match v.and_then(Self::json_value) {
                    Some(v) => reg::write(self.hive(), path, name, &v),
                    None => {
                        reg::delete(self.hive(), path, name);
                        Ok(())
                    }
                }
            }
            "app" => match self.id.as_str() {
                "snip-key" => {
                    crate::keyblock::set(!on);
                    crate::keyblock::remember();
                    Ok(())
                }
                _ => Err("Can't be changed here.".into()),
            },
            "icon" => reg::write(cu, ICONS, self.clsid.as_deref().unwrap_or(""), &Value::Dword(if on { 0 } else { 1 })),
            _ => match self.id.as_str() {
                "shortcut-arrows" => {
                    if on {
                        reg::delete(Hive::LocalMachine, SHELL_ICONS, "29");
                        Ok(())
                    } else {
                        reg::write(Hive::LocalMachine, SHELL_ICONS, "29", &Value::ExpandStr(r"%windir%\System32\shell32.dll,-50".into()))
                    }
                }
                "dark-mode" => {
                    let p = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
                    reg::write(cu, p, "AppsUseLightTheme", &Value::Dword(if on { 0 } else { 1 }))?;
                    reg::write(cu, p, "SystemUsesLightTheme", &Value::Dword(if on { 0 } else { 1 }))
                }
                "classic-menu" => {
                    if on {
                        reg::write(cu, &format!(r"{CLASSIC_MENU}\InprocServer32"), "", &Value::Str(String::new()))
                    } else {
                        reg::delete_tree(cu, CLASSIC_MENU);
                        Ok(())
                    }
                }
                "fullscreen-optimizations" => {
                    reg::write(cu, r"System\GameConfigStore", "GameDVR_FSEBehaviorMode", &Value::Dword(if on { 0 } else { 2 }))?;
                    reg::write(cu, r"System\GameConfigStore", "GameDVR_DXGIHonorFSEWindowsCompatible", &Value::Dword(if on { 0 } else { 1 }))
                }
                _ => Err("Can't be changed here.".into()),
            },
        }
    }
}
