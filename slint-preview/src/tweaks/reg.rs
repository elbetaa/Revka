//! The registry, as the tweaks need it. On Windows the real one; elsewhere an in-memory stand-in so
//! the tweak pages can be tried while developing.

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Dword(u32),
    Qword(u64),
    Str(String),
    ExpandStr(String),
    Multi(Vec<String>),
    Binary(Vec<u8>),
}

impl Value {
    /// The value-kind name .NET uses, so the change journal stays readable by the C# Gamekit.
    pub fn kind_name(&self) -> &'static str {
        match self {
            Value::Dword(_) => "DWord",
            Value::Qword(_) => "QWord",
            Value::Str(_) => "String",
            Value::ExpandStr(_) => "ExpandString",
            Value::Multi(_) => "MultiString",
            Value::Binary(_) => "Binary",
        }
    }

    /// As the C# Gamekit writes it in the journal.
    pub fn serialize(&self) -> String {
        use base64_lite::encode;
        match self {
            Value::Dword(v) => (*v as i32).to_string(),
            Value::Qword(v) => (*v as i64).to_string(),
            Value::Str(s) | Value::ExpandStr(s) => s.clone(),
            Value::Multi(l) => l.join("\0"),
            Value::Binary(b) => encode(b),
        }
    }

    pub fn deserialize(kind: Option<&str>, value: Option<&str>) -> Value {
        let v = value.unwrap_or("");
        match kind.unwrap_or("String") {
            "DWord" => Value::Dword(v.parse::<i64>().unwrap_or(0) as u32),
            "QWord" => Value::Qword(v.parse::<i64>().unwrap_or(0) as u64),
            "Binary" => Value::Binary(base64_lite::decode(v)),
            "MultiString" => Value::Multi(v.split('\0').map(str::to_string).collect()),
            "ExpandString" => Value::ExpandStr(v.to_string()),
            _ => Value::Str(v.to_string()),
        }
    }

    pub fn as_number(&self) -> Option<i64> {
        match self {
            Value::Dword(v) => Some(*v as i32 as i64),
            Value::Qword(v) => Some(*v as i64),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Value::Str(s) | Value::ExpandStr(s) => Some(s),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hive {
    CurrentUser,
    LocalMachine,
}

impl Hive {
    pub fn name(self) -> &'static str {
        match self {
            Hive::CurrentUser => "CurrentUser",
            Hive::LocalMachine => "LocalMachine",
        }
    }
    pub fn parse(s: &str) -> Option<Hive> {
        match s {
            "CurrentUser" | "cu" => Some(Hive::CurrentUser),
            "LocalMachine" | "lm" => Some(Hive::LocalMachine),
            _ => None,
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::{Hive, Value};
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::*;

    fn root(h: Hive) -> HKEY {
        match h {
            Hive::CurrentUser => HKEY_CURRENT_USER,
            Hive::LocalMachine => HKEY_LOCAL_MACHINE,
        }
    }

    fn open(h: Hive, path: &str, write: bool) -> Option<HKEY> {
        let mut key = HKEY::default();
        let access = if write { KEY_READ | KEY_WRITE } else { KEY_READ };
        let ok = unsafe { RegOpenKeyExW(root(h), &HSTRING::from(path), Some(0), access | KEY_WOW64_64KEY, &mut key) } == ERROR_SUCCESS;
        ok.then_some(key)
    }

    pub fn exists(h: Hive, path: &str) -> bool {
        open(h, path, false).map(|k| unsafe { RegCloseKey(k) }).is_some()
    }

    pub fn read(h: Hive, path: &str, name: &str) -> Option<Value> {
        let key = open(h, path, false)?;
        let wname = HSTRING::from(name);
        let mut kind = REG_VALUE_TYPE::default();
        let mut size = 0u32;
        unsafe {
            if RegQueryValueExW(key, &wname, None, Some(&mut kind), None, Some(&mut size)) != ERROR_SUCCESS {
                RegCloseKey(key);
                return None;
            }
            let mut buf = vec![0u8; size as usize + 2];
            let r = RegQueryValueExW(key, &wname, None, Some(&mut kind), Some(buf.as_mut_ptr()), Some(&mut size));
            RegCloseKey(key);
            if r != ERROR_SUCCESS {
                return None;
            }
            buf.truncate(size as usize);
            let wide = || -> Vec<u16> { buf.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect() };
            let text = |w: &[u16]| String::from_utf16_lossy(w.split(|c| *c == 0).next().unwrap_or(&[]));
            Some(match kind {
                REG_DWORD => Value::Dword(u32::from_le_bytes(buf.get(..4)?.try_into().ok()?)),
                REG_QWORD => Value::Qword(u64::from_le_bytes(buf.get(..8)?.try_into().ok()?)),
                REG_SZ => Value::Str(text(&wide())),
                REG_EXPAND_SZ => Value::ExpandStr(text(&wide())),
                REG_MULTI_SZ => {
                    let w = wide();
                    Value::Multi(w.split(|c| *c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect())
                }
                _ => Value::Binary(buf),
            })
        }
    }

    pub fn write(h: Hive, path: &str, name: &str, v: &Value) -> Result<(), String> {
        let mut key = HKEY::default();
        let r = unsafe { RegCreateKeyExW(root(h), &HSTRING::from(path), Some(0), None, REG_OPTION_NON_VOLATILE, KEY_WRITE | KEY_WOW64_64KEY, None, &mut key, None) };
        if r != ERROR_SUCCESS {
            return Err(format!("Couldn't open {}\\{path} ({}).", h.name(), r.0));
        }
        let wide = |s: &str| -> Vec<u8> { s.encode_utf16().chain([0]).flat_map(|u| u.to_le_bytes()).collect() };
        let (kind, data): (REG_VALUE_TYPE, Vec<u8>) = match v {
            Value::Dword(d) => (REG_DWORD, d.to_le_bytes().to_vec()),
            Value::Qword(d) => (REG_QWORD, d.to_le_bytes().to_vec()),
            Value::Str(s) => (REG_SZ, wide(s)),
            Value::ExpandStr(s) => (REG_EXPAND_SZ, wide(s)),
            Value::Multi(l) => {
                let mut d: Vec<u8> = l.iter().flat_map(|s| wide(s)).collect();
                d.extend([0, 0]);
                (REG_MULTI_SZ, d)
            }
            Value::Binary(b) => (REG_BINARY, b.clone()),
        };
        let r = unsafe { RegSetValueExW(key, &HSTRING::from(name), Some(0), kind, Some(&data)) };
        unsafe {
            let _ = RegCloseKey(key);
        }
        if r == ERROR_SUCCESS {
            Ok(())
        } else if r.0 == 5 {
            Err("Windows doesn't let programs change this one (access denied).".into())
        } else {
            Err(format!("Couldn't write {name} ({}).", r.0))
        }
    }

    pub fn delete(h: Hive, path: &str, name: &str) {
        if let Some(key) = open(h, path, true) {
            unsafe {
                let _ = RegDeleteValueW(key, &HSTRING::from(name));
                let _ = RegCloseKey(key);
            }
        }
    }

    pub fn delete_tree(h: Hive, path: &str) {
        unsafe {
            let _ = RegDeleteTreeW(root(h), &HSTRING::from(path));
        }
    }

    pub fn subkeys(h: Hive, path: &str) -> Vec<String> {
        let Some(key) = open(h, path, false) else { return Vec::new() };
        let mut out = Vec::new();
        let mut i = 0;
        loop {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            let r = unsafe { RegEnumKeyExW(key, i, Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) };
            if r != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
            i += 1;
        }
        unsafe {
            let _ = RegCloseKey(key);
        }
        let _ = PCWSTR::null();
        out
    }

    /// The names of a key's values.
    pub fn value_names(h: Hive, path: &str) -> Vec<String> {
        let Some(key) = open(h, path, false) else { return Vec::new() };
        let mut out = Vec::new();
        let mut i = 0;
        loop {
            let mut buf = [0u16; 16384];
            let mut len = buf.len() as u32;
            let r = unsafe { RegEnumValueW(key, i, Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) };
            if r != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
            i += 1;
        }
        unsafe {
            let _ = RegCloseKey(key);
        }
        out
    }
}

#[cfg(not(windows))]
mod imp {
    //! A pretend registry for trying the pages off Windows.
    use super::{Hive, Value};
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    static REG: Mutex<BTreeMap<(String, String), Value>> = Mutex::new(BTreeMap::new());

    fn k(h: Hive, path: &str) -> String {
        format!("{}\\{}", h.name(), path.to_ascii_lowercase())
    }
    pub fn exists(h: Hive, path: &str) -> bool {
        let p = k(h, path);
        // Pretend services and common keys exist.
        p.contains("services\\") || REG.lock().unwrap().keys().any(|(kp, _)| kp.starts_with(&p))
    }
    pub fn read(h: Hive, path: &str, name: &str) -> Option<Value> {
        REG.lock().unwrap().get(&(k(h, path), name.to_ascii_lowercase())).cloned()
    }
    pub fn write(h: Hive, path: &str, name: &str, v: &Value) -> Result<(), String> {
        REG.lock().unwrap().insert((k(h, path), name.to_ascii_lowercase()), v.clone());
        Ok(())
    }
    pub fn delete(h: Hive, path: &str, name: &str) {
        REG.lock().unwrap().remove(&(k(h, path), name.to_ascii_lowercase()));
    }
    pub fn delete_tree(h: Hive, path: &str) {
        let p = k(h, path);
        REG.lock().unwrap().retain(|(kp, _), _| !kp.starts_with(&p));
    }
    pub fn subkeys(_h: Hive, _path: &str) -> Vec<String> {
        Vec::new()
    }
    pub fn value_names(h: Hive, path: &str) -> Vec<String> {
        let p = k(h, path);
        REG.lock().unwrap().keys().filter(|(kp, _)| *kp == p).map(|(_, n)| n.clone()).collect()
    }
}

pub use imp::{delete, delete_tree, exists, read, subkeys, value_names, write};

/// Tiny base64 for binary values in the journal (the C# app writes them as base64).
mod base64_lite {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    pub fn encode(b: &[u8]) -> String {
        let mut s = String::new();
        for c in b.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                if i <= c.len() {
                    s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    s.push('=');
                }
            }
        }
        s
    }
    pub fn decode(s: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let vals: Vec<u32> = s.bytes().filter_map(|c| T.iter().position(|t| *t == c).map(|p| p as u32)).collect();
        for c in vals.chunks(4) {
            let n = c.iter().enumerate().fold(0u32, |n, (i, v)| n | v << (18 - 6 * i));
            for i in 0..c.len().saturating_sub(1) {
                out.push((n >> (16 - 8 * i)) as u8);
            }
        }
        out
    }
}
