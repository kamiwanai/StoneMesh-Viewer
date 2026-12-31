use std::sync::{
    atomic::{AtomicU8, Ordering},
    OnceLock,
};
use windows::{
    core::{w, PCWSTR},
    Win32::Globalization::GetUserDefaultUILanguage,
};

const LANG_RUSSIAN: u16 = 0x19;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    En,
    Ru,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LangPref {
    #[default]
    System,
    En,
    Ru,
}

impl LangPref {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::En => "en",
            Self::Ru => "ru",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "system" => Some(Self::System),
            "en" => Some(Self::En),
            "ru" => Some(Self::Ru),
            _ => None,
        }
    }

    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            Self::System => lang.pick("System", "Система"),
            Self::En => "English",
            Self::Ru => "Русский",
        }
    }
}

static LANGUAGE_PREF: AtomicU8 = AtomicU8::new(0);

pub fn language_pref() -> LangPref {
    match LANGUAGE_PREF.load(Ordering::Relaxed) {
        1 => LangPref::En,
        2 => LangPref::Ru,
        _ => LangPref::System,
    }
}

pub fn set_language_pref(pref: LangPref) {
    let value = match pref {
        LangPref::System => 0,
        LangPref::En => 1,
        LangPref::Ru => 2,
    };
    LANGUAGE_PREF.store(value, Ordering::Relaxed);
}

impl Lang {
    pub fn from_lang_id(lang_id: u16) -> Self {
        if lang_id & 0x3ff == LANG_RUSSIAN {
            Self::Ru
        } else {
            Self::En
        }
    }

    pub fn system() -> Self {
        static SYSTEM: OnceLock<Lang> = OnceLock::new();
        *SYSTEM.get_or_init(|| Self::from_lang_id(unsafe { GetUserDefaultUILanguage() }))
    }

    pub fn current() -> Self {
        match language_pref() {
            LangPref::System => Self::system(),
            LangPref::En => Self::En,
            LangPref::Ru => Self::Ru,
        }
    }

    pub fn pick(self, en: &'static str, ru: &'static str) -> &'static str {
        match self {
            Self::En => en,
            Self::Ru => ru,
        }
    }

    pub fn filter(self) -> PCWSTR {
        match self {
            Self::En => w!("Models  (*.fbx, *.obj, *.glb, *.gltf)\0*.fbx;*.obj;*.glb;*.gltf\0"),
            Self::Ru => w!("Модели  (*.fbx, *.obj, *.glb, *.gltf)\0*.fbx;*.obj;*.glb;*.gltf\0"),
        }
    }

    pub fn failed_to_open(self, file: &str, error: &str) -> String {
        match self {
            Self::En => format!("{file}    /    Could not open model    ·    {error}"),
            Self::Ru => format!("{file}    /    Не удалось открыть модель    ·    {error}"),
        }
    }

    pub fn no_models(self) -> &'static str {
        self.pick(
            "No models in this folder. Open a file — Ctrl+O",
            "Нет моделей в папке. Открыть файл — Ctrl+O",
        )
    }

    pub fn loading(self, file: &str) -> String {
        match self {
            Self::En => format!("Loading     {file}"),
            Self::Ru => format!("Загрузка     {file}"),
        }
    }

    pub fn delete_title(self) -> &'static str {
        self.pick("Move to Recycle Bin", "Переместить в корзину")
    }

    pub fn confirm_delete(self, file: &str) -> String {
        match self {
            Self::En => format!("Move \"{file}\" to the Recycle Bin?"),
            Self::Ru => format!("Переместить «{file}» в корзину?"),
        }
    }

    pub fn delete_failed(self, file: &str, error: &str) -> String {
        match self {
            Self::En => format!("Could not move {file} to the Recycle Bin: {error}"),
            Self::Ru => format!("Не удалось переместить {file} в корзину: {error}"),
        }
    }

    pub fn deleted_to_recycle_bin(self, file: &str) -> String {
        match self {
            Self::En => format!("Moved to Recycle Bin: {file}"),
            Self::Ru => format!("Перемещено в корзину: {file}"),
        }
    }

    pub fn cancel(self) -> &'static str {
        self.pick("Cancel", "Отменить")
    }

    pub fn restore_failed(self, file: &str, error: &str) -> String {
        match self {
            Self::En => format!("Could not restore {file}: {error}"),
            Self::Ru => format!("Не удалось вернуть {file}: {error}"),
        }
    }

    pub fn up(self) -> &'static str {
        self.pick("↑  Up", "↑  Вверх")
    }

    pub fn open(self) -> &'static str {
        self.pick("Open…", "Открыть…")
    }

    pub fn no_subfolders(self) -> &'static str {
        self.pick("No subfolders", "Нет вложенных папок")
    }

    pub fn settings_title(self) -> &'static str {
        self.pick("Settings", "Настройки")
    }

    pub fn polygon_edges(self) -> &'static str {
        self.pick("Polygon edges", "Рёбра полигонов")
    }

    pub fn textures(self) -> &'static str {
        self.pick("Textures", "Текстуры")
    }

    pub fn language_label(self) -> &'static str {
        self.pick("Language", "Язык")
    }

    pub fn settings_saved(self) -> &'static str {
        self.pick(
            "Changes are saved automatically",
            "Изменения сохраняются автоматически",
        )
    }

    pub fn stats(self, faces: usize, quads: Option<usize>, triangles: usize) -> String {
        let quads = match quads {
            Some(0) if faces == triangles => self
                .pick("0 (triangles only)", "0 (только треугольники)")
                .to_owned(),
            Some(n) => n.to_string(),
            None => self
                .pick("n/a (triangulated)", "н/д (триангуляция)")
                .to_owned(),
        };
        match self {
            Self::En => format!("Faces  {faces}      Quads  {quads}      Triangles  {triangles}"),
            Self::Ru => format!(
                "Грани  {faces}      Четырёхугольники  {quads}      Треугольники  {triangles}"
            ),
        }
    }
}

pub fn tr(en: &'static str, ru: &'static str) -> &'static str {
    Lang::current().pick(en, ru)
}

pub fn tr_owned(en: String, ru: String) -> String {
    match Lang::current() {
        Lang::En => en,
        Lang::Ru => ru,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_russian_only_for_russian_primary_language() {
        assert_eq!(Lang::from_lang_id(0x0419), Lang::Ru);
        assert_eq!(Lang::from_lang_id(0x0819), Lang::Ru);
        assert_eq!(Lang::from_lang_id(0x0409), Lang::En);
        assert_eq!(Lang::from_lang_id(0x0407), Lang::En);
        assert_eq!(Lang::from_lang_id(0x0422), Lang::En);
    }

    #[test]
    fn stats_are_localized() {
        assert_eq!(
            Lang::En.stats(12, Some(3), 6),
            "Faces  12      Quads  3      Triangles  6"
        );
        assert_eq!(
            Lang::Ru.stats(12, Some(3), 6),
            "Грани  12      Четырёхугольники  3      Треугольники  6"
        );
        assert_eq!(
            Lang::En.stats(8, Some(0), 8),
            "Faces  8      Quads  0 (triangles only)      Triangles  8"
        );
        assert_eq!(
            Lang::Ru.stats(8, Some(0), 8),
            "Грани  8      Четырёхугольники  0 (только треугольники)      Треугольники  8"
        );
        assert_eq!(
            Lang::En.stats(8, None, 8),
            "Faces  8      Quads  n/a (triangulated)      Triangles  8"
        );
        assert_eq!(
            Lang::Ru.stats(8, None, 8),
            "Грани  8      Четырёхугольники  н/д (триангуляция)      Треугольники  8"
        );
    }

    #[test]
    fn language_preferences_parse_and_display() {
        assert_eq!(LangPref::parse("system"), Some(LangPref::System));
        assert_eq!(LangPref::parse(" EN "), Some(LangPref::En));
        assert_eq!(LangPref::parse("ru"), Some(LangPref::Ru));
        assert_eq!(LangPref::parse("de"), None);
        assert_eq!(LangPref::En.as_str(), "en");
        assert_eq!(LangPref::Ru.as_str(), "ru");
        assert_eq!(LangPref::System.as_str(), "system");
        assert_eq!(LangPref::System.label(Lang::En), "System");
        assert_eq!(LangPref::System.label(Lang::Ru), "Система");
        assert_eq!(LangPref::En.label(Lang::Ru), "English");
        assert_eq!(LangPref::Ru.label(Lang::En), "Русский");
    }

    #[test]
    fn interface_labels_are_localized() {
        assert_eq!(Lang::En.up(), "↑  Up");
        assert_eq!(Lang::Ru.up(), "↑  Вверх");
        assert_eq!(Lang::En.open(), "Open…");
        assert_eq!(Lang::Ru.open(), "Открыть…");
        assert_eq!(Lang::En.no_subfolders(), "No subfolders");
        assert_eq!(Lang::Ru.no_subfolders(), "Нет вложенных папок");
        assert_eq!(
            Lang::En.failed_to_open("a.glb", "bad"),
            "a.glb    /    Could not open model    ·    bad"
        );
        assert_eq!(
            Lang::Ru.failed_to_open("a.glb", "bad"),
            "a.glb    /    Не удалось открыть модель    ·    bad"
        );
        assert_eq!(Lang::En.loading("a.glb"), "Loading     a.glb");
        assert_eq!(Lang::Ru.loading("a.glb"), "Загрузка     a.glb");
        assert_eq!(Lang::En.delete_title(), "Move to Recycle Bin");
        assert_eq!(Lang::Ru.delete_title(), "Переместить в корзину");
        assert_eq!(
            Lang::En.confirm_delete("a.glb"),
            "Move \"a.glb\" to the Recycle Bin?"
        );
        assert_eq!(
            Lang::Ru.confirm_delete("a.glb"),
            "Переместить «a.glb» в корзину?"
        );
        assert_eq!(
            Lang::En.delete_failed("a.glb", "bad"),
            "Could not move a.glb to the Recycle Bin: bad"
        );
        assert_eq!(
            Lang::Ru.delete_failed("a.glb", "bad"),
            "Не удалось переместить a.glb в корзину: bad"
        );
        assert_eq!(
            Lang::En.deleted_to_recycle_bin("a.glb"),
            "Moved to Recycle Bin: a.glb"
        );
        assert_eq!(
            Lang::Ru.deleted_to_recycle_bin("a.glb"),
            "Перемещено в корзину: a.glb"
        );
        assert_eq!(Lang::En.cancel(), "Cancel");
        assert_eq!(Lang::Ru.cancel(), "Отменить");
        assert_eq!(
            Lang::En.restore_failed("a.glb", "bad"),
            "Could not restore a.glb: bad"
        );
        assert_eq!(
            Lang::Ru.restore_failed("a.glb", "bad"),
            "Не удалось вернуть a.glb: bad"
        );
        assert_eq!(Lang::En.settings_title(), "Settings");
        assert_eq!(Lang::Ru.settings_title(), "Настройки");
        assert_eq!(Lang::En.polygon_edges(), "Polygon edges");
        assert_eq!(Lang::Ru.polygon_edges(), "Рёбра полигонов");
        assert_eq!(Lang::En.textures(), "Textures");
        assert_eq!(Lang::Ru.textures(), "Текстуры");
        assert_eq!(Lang::En.language_label(), "Language");
        assert_eq!(Lang::Ru.language_label(), "Язык");
    }
}
