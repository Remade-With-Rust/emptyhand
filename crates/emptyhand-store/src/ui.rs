//! The page's own state, kept apart from any model's context: drafts, folded blocks, the sidebar's width, the theme.
//! Freehand keeps it in `workbench.sqlite3`; here each key is an entry of its own, sealed, in
//! `$EMPTYHAND_HOME/workbench.redb` (plan §2: no SQLite build, per-entry records). Opened for the moment of a read or
//! a write, like the index, so a terminal and a server can both use it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use emptyhand_api::{Obj, Value, json};
use spacedb_store::{Bytes, Collection, KeyProvider, KvEngine, RedbEngine, WriteTx};

use crate::{DURABILITY, Result, SCHEMA, err, key, open_engine};

pub const UI_FILE: &str = "workbench.redb";
/// The page's keys besides the ones under `emptyhand.`.
pub const KEYS: &[&str] = &["folded", "next", "theme", "sidebar", "drawer", "codeWrap", "wide", "noside"];
pub const LIMIT: usize = 48_000_000;
pub const TOTAL: usize = 96_000_000;

pub struct UiState {
    path: PathBuf,
    key: Arc<dyn KeyProvider>,
}

type Cols = (Collection<String, Bytes>, Collection<String, Bytes>);

impl UiState {
    pub fn open(home: &Path) -> Result<Self> {
        Ok(Self { path: home.join(UI_FILE), key: key(home)? })
    }

    fn with<T>(&self, f: impl FnOnce(&RedbEngine, &Cols) -> Result<T>) -> Result<T> {
        let engine = open_engine(&self.path, Duration::from_secs(10))?;
        spacedb_store::open_meta(&engine).map_err(err)?;
        let ui = Collection::open_or_create(&engine, self.key.clone(), "ui", SCHEMA).map_err(err)?;
        let revisions = Collection::open_or_create(&engine, self.key.clone(), "revisions", SCHEMA).map_err(err)?;
        f(&engine, &(ui, revisions))
    }

    /// Every key and its text.
    pub fn read(&self) -> Result<Obj> {
        self.with(|engine, (ui, _)| {
            let r = engine.begin_read().map_err(err)?;
            Ok(ui
                .range(&r, &String::new(), &"\u{10ffff}".to_string())
                .map_err(err)?
                .into_iter()
                .map(|(k, b)| (k, json!(String::from_utf8_lossy(&b.0).into_owned())))
                .collect())
        })
    }

    /// Change some keys. An object value patches the drafts it holds one by one (two tabs can save different
    /// sessions safely); `client` and `seq` keep an older revision of a draft from overwriting a newer one.
    pub fn patch(&self, changes: &Obj, client: &str, seq: u64) -> Result<()> {
        if changes.len() > 100 {
            return Err("Invalid UI state patch.".into());
        }
        if client.chars().count() > 80 {
            return Err("Invalid draft revision.".into());
        }
        self.with(|engine, (ui, revisions)| {
            let r = engine.begin_read().map_err(err)?;
            let mut w = engine.begin_write(DURABILITY).map_err(err)?;
            let mut seen: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
            let mut newer = |w: &mut _, name: &str| -> Result<bool> {
                if client.is_empty() {
                    return Ok(true);
                }
                let rk = format!("{name}\u{1f}{client}");
                let old = match seen.get(&rk) {
                    Some(v) => Some(*v),
                    None => revisions
                        .get(&r, &rk)
                        .map_err(err)?
                        .and_then(|b| std::str::from_utf8(&b.0).ok().and_then(|s| s.parse::<u64>().ok())),
                };
                if old.is_some_and(|o| o >= seq) {
                    return Ok(false);
                }
                revisions.put(w, &rk, &Bytes(seq.to_string().into_bytes())).map_err(err)?;
                seen.insert(rk, seq);
                Ok(true)
            };
            for (k, value) in changes {
                if k.chars().count() > 200 || !(k.starts_with("emptyhand.") || KEYS.contains(&k.as_str())) {
                    return Err("Unknown UI state key.".into());
                }
                let text: Option<String> = match value {
                    Value::Object(drafts) => {
                        let old = ui
                            .get(&r, k)
                            .map_err(err)?
                            .and_then(|b| serde_json::from_slice::<Value>(&b.0).ok())
                            .and_then(|v| v.as_object().cloned());
                        let mut merged = old.unwrap_or_default();
                        for (name, item) in drafts {
                            if !newer(&mut w, &format!("{k}\u{1f}{name}"))? {
                                continue;
                            }
                            if item.is_null() {
                                merged.remove(name);
                            } else {
                                merged.insert(name.clone(), item.clone());
                            }
                        }
                        Some(emptyhand_api::py::dumps(&Value::Object(merged), false))
                    }
                    _ if !newer(&mut w, k)? => continue,
                    Value::Null => None,
                    Value::String(s) if s.len() <= LIMIT => Some(s.clone()),
                    _ => return Err("UI state is too large or invalid.".into()),
                };
                match text {
                    Some(t) => ui.put(&mut w, k, &Bytes(t.into_bytes())).map_err(err)?,
                    None => {
                        ui.delete(&mut w, k).map_err(err)?;
                    }
                }
            }
            drop(r);
            w.commit().map_err(err)?;
            let r = engine.begin_read().map_err(err)?;
            let size: usize = ui
                .range(&r, &String::new(), &"\u{10ffff}".to_string())
                .map_err(err)?
                .iter()
                .map(|(_, b)| b.0.len())
                .sum();
            if size > TOTAL {
                return Err("Saved drafts exceed 96 MB. Remove some attachments before saving more.".into());
            }
            Ok(())
        })
    }

    pub fn size(home: &Path) -> u64 {
        std::fs::metadata(home.join(UI_FILE)).map(|m| m.len()).unwrap_or(0)
    }
}
