use crate::{
    hotkeys::{Bindings, SPECS},
    i18n::{set_language_pref, LangPref},
};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub edges: bool,
    pub textures: bool,
    pub language: LangPref,
    pub hotkeys: Bindings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            edges: false,
            textures: true,
            language: LangPref::System,
            hotkeys: Bindings::default(),
        }
    }
}

pub fn parse(text: &str) -> Settings {
    let mut settings = Settings::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';', '[']) {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "language" => {
                if let Some(language) = LangPref::parse(value) {
                    settings.language = language;
                }
            }
            "edges" => {
                if let Some(edges) = parse_bool(value) {
                    settings.edges = edges;
                }
            }
            "textures" => {
                if let Some(textures) = parse_bool(value) {
                    settings.textures = textures;
                }
            }
            key if key.starts_with("hotkey.") => settings.hotkeys.read_entry(&key[7..], value),
            _ => {}
        }
    }
    if !settings.hotkeys.valid() {
        settings.hotkeys = Bindings::default();
    }
    settings
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub fn serialize(settings: &Settings) -> String {
    let mut text = format!(
        "language={}\nedges={}\ntextures={}\n",
        settings.language.as_str(),
        settings.edges,
        settings.textures
    );
    for spec in SPECS.iter().filter(|spec| spec.rebindable) {
        text.push_str(&format!(
            "hotkey.{}={}\n",
            spec.id,
            settings.hotkeys.get(spec.command).encode()
        ));
    }
    text
}

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").filter(|value| !value.is_empty())?;
    Some(
        PathBuf::from(base)
            .join("StoneMeshViewer")
            .join("settings.ini"),
    )
}

fn load() -> Settings {
    path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|text| parse(&text))
        .unwrap_or_default()
}

fn save_to(path: &Path, settings: &Settings) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("ini.{}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)?;
    let written = file
        .write_all(serialize(settings).as_bytes())
        .and_then(|_| file.sync_all());
    drop(file);
    let result = written.and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}
static CURRENT: OnceLock<Mutex<Settings>> = OnceLock::new();

fn store() -> &'static Mutex<Settings> {
    CURRENT.get_or_init(|| {
        let settings = load();
        set_language_pref(settings.language);
        Mutex::new(settings)
    })
}

pub fn init() {
    let _ = store();
}

pub fn get() -> Settings {
    *store().lock().unwrap_or_else(|e| e.into_inner())
}

pub fn update(change: impl FnOnce(&mut Settings)) -> bool {
    let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
    change(&mut guard);
    if !guard.hotkeys.valid() {
        guard.hotkeys = Bindings::default();
    }
    let settings = *guard;
    set_language_pref(settings.language);
    path().is_some_and(|path| save_to(&path, &settings).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_partial_files_and_ignores_bad_values() {
        let settings = parse(
            "# comment\n[viewer]\nlanguage = RU\nedges=yes\ntextures=off\nunknown=1\nbad\ntextures=maybe\n",
        );
        assert_eq!(
            settings,
            Settings {
                edges: true,
                textures: false,
                language: LangPref::Ru,
                hotkeys: Bindings::default(),
            }
        );
        assert_eq!(
            parse("language=de\nedges=maybe\ntextures=0\n"),
            Settings {
                edges: false,
                textures: false,
                language: LangPref::System,
                hotkeys: Bindings::default(),
            }
        );
    }

    #[test]
    fn defaults_match_the_original_viewer() {
        assert_eq!(
            Settings::default(),
            Settings {
                edges: false,
                textures: true,
                language: LangPref::System,
                hotkeys: Bindings::default(),
            }
        );
    }

    #[test]
    fn atomically_persists_rebound_settings() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("stonemesh-settings-{}-{nanos}", std::process::id()));
        let path = dir.join("settings.ini");
        let mut settings = Settings::default();
        save_to(&path, &settings).unwrap();
        settings
            .hotkeys
            .assign(
                crate::hotkeys::Command::Rig,
                crate::hotkeys::Key::new(81, false, false, false),
            )
            .unwrap();
        save_to(&path, &settings).unwrap();
        let loaded = parse(&std::fs::read_to_string(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        assert_eq!(loaded, settings);
    }

    #[test]
    fn round_trips_serialized_settings() {
        let settings = Settings {
            edges: true,
            textures: false,
            language: LangPref::En,
            hotkeys: Bindings::default(),
        };
        assert_eq!(parse(&serialize(&settings)), settings);
        let mut settings = settings;
        use crate::hotkeys::{Command, Key};
        settings
            .hotkeys
            .assign(Command::Rig, Key::new(81, false, false, false))
            .unwrap();
        assert_eq!(parse(&serialize(&settings)), settings);
        assert_eq!(
            parse("hotkey.rig=67,0\nhotkey.edges=82,0\n")
                .hotkeys
                .get(Command::Rig),
            Key::new(67, false, false, false)
        );
        assert_eq!(parse("hotkey.rig=67,0\n").hotkeys, Bindings::default());
    }
}
