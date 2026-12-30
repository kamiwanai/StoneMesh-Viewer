use crate::i18n::{set_language_pref, LangPref};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub edges: bool,
    pub textures: bool,
    pub language: LangPref,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            edges: false,
            textures: true,
            language: LangPref::System,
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
            _ => {}
        }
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
    format!(
        "language={}\nedges={}\ntextures={}\n",
        settings.language.as_str(),
        settings.edges,
        settings.textures
    )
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

fn save_to(path: &Path, settings: &Settings) {
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    let _ = std::fs::write(path, serialize(settings));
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

pub fn update(change: impl FnOnce(&mut Settings)) -> Settings {
    let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
    change(&mut guard);
    let settings = *guard;
    set_language_pref(settings.language);
    if let Some(path) = path() {
        save_to(&path, &settings);
    }
    settings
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
            }
        );
        assert_eq!(
            parse("language=de\nedges=maybe\ntextures=0\n"),
            Settings {
                edges: false,
                textures: false,
                language: LangPref::System,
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
            }
        );
    }

    #[test]
    fn round_trips_serialized_settings() {
        let settings = Settings {
            edges: true,
            textures: false,
            language: LangPref::En,
        };
        assert_eq!(parse(&serialize(&settings)), settings);
    }
}
