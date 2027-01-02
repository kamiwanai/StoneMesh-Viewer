//! One command registry for dispatch, settings help and editable defaults.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub vk: u16,
    mods: u8,
}
const CTRL: u8 = 1;
const SHIFT: u8 = 2;
const ALT: u8 = 4;

impl Key {
    pub const fn new(vk: u16, ctrl: bool, shift: bool, alt: bool) -> Self {
        Self {
            vk,
            mods: (ctrl as u8) * CTRL | (shift as u8) * SHIFT | (alt as u8) * ALT,
        }
    }

    pub fn label(self, ru: bool) -> String {
        let mut s = String::new();
        for (flag, name) in [(CTRL, "Ctrl+"), (SHIFT, "Shift+"), (ALT, "Alt+")] {
            if self.mods & flag != 0 {
                s.push_str(name);
            }
        }
        s.push_str(&match self.vk {
            8 => "Backspace".into(),
            38 => "Up".into(),
            40 => "Down".into(),
            13 => "Enter".into(),
            27 => "Esc".into(),
            32 => if ru { "Пробел" } else { "Space" }.into(),
            37 => "←".into(),
            39 => "→".into(),
            46 => "Delete".into(),
            48..=57 | 65..=90 => char::from(self.vk as u8).to_string(),
            112..=123 => format!("F{}", self.vk - 111),
            219 => "[".into(),
            221 => "]".into(),
            _ => format!("VK {}", self.vk),
        });
        s
    }

    fn editable(self) -> bool {
        // Alt, Windows navigation and familiar file shortcuts remain reserved.
        self.mods & !(CTRL | SHIFT) == 0
            && matches!(self.vk, 32 | 48..=57 | 65..=90 | 112..=123 | 219 | 221)
            && !matches!(self.vk, 113 | 116)
            && !(self.mods & CTRL != 0
                && matches!(
                    self.vk,
                    65 | 67 | 70 | 78 | 79 | 80 | 83 | 84 | 86 | 87 | 88 | 89 | 90
                ))
    }

    pub fn encode(self) -> String {
        format!("{},{}", self.vk, self.mods)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let (vk, mods) = text.split_once(',')?;
        let key = Self {
            vk: vk.trim().parse().ok()?,
            mods: mods.trim().parse().ok()?,
        };
        key.editable().then_some(key)
    }
}

const fn plain(vk: u16) -> Key {
    Key::new(vk, false, false, false)
}
const fn ctrl(vk: u16) -> Key {
    Key::new(vk, true, false, false)
}

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Settings,
    Rig,
    Play,
    PrevClip,
    NextClip,
    Pair,
    Flip,
    Worst,
    Edges,
    Textures,
    Escape,
    Prev,
    Next,
    Delete,
    Copy,
    Cut,
    Paste,
    Open,
    Undo,
    Rename,
    Refresh,
    Properties,
    Browser,
    BrowserUp,
    BrowserDown,
    BrowserParent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Viewer,
    Rig,
    Pair,
    Browser,
}
impl Mode {
    const fn mask(self) -> u8 {
        match self {
            Self::Viewer => 1,
            Self::Rig => 2,
            Self::Pair => 4,
            Self::Browser => 8,
        }
    }
}
const MODEL: u8 = 1 | 2;
const BROWSER: u8 = 8;
const VIEWER: u8 = MODEL | BROWSER;
const RIG: u8 = 2;
const PAIR: u8 = 4;
const ALL: u8 = VIEWER | PAIR;

pub struct Spec {
    pub command: Command,
    pub id: &'static str,
    pub en: &'static str,
    pub ru: &'static str,
    default: Key,
    pub rebindable: bool,
    modes: u8,
    repeat: bool,
}

impl Spec {
    pub fn label(&self, ru: bool) -> &'static str {
        if ru {
            self.ru
        } else {
            self.en
        }
    }
}

// Command order is its binding array index (verified by tests).
const COUNT: usize = 26;
use Command::*;
pub const SPECS: [Spec; COUNT] = [
    spec(
        Settings,
        "settings",
        "Settings / shortcuts",
        "Настройки / клавиши",
        plain(112),
        true,
        ALL,
        false,
    ),
    spec(
        Rig,
        "rig",
        "Rig and animations",
        "Риг и анимации",
        plain(82),
        true,
        MODEL,
        false,
    ),
    spec(
        Play,
        "play",
        "Play / pause (rig)",
        "Пуск / пауза (риг)",
        plain(32),
        true,
        RIG,
        false,
    ),
    spec(
        PrevClip,
        "prev_clip",
        "Previous clip (rig)",
        "Предыдущий клип (риг)",
        plain(219),
        true,
        RIG,
        false,
    ),
    spec(
        NextClip,
        "next_clip",
        "Next clip (rig)",
        "Следующий клип (риг)",
        plain(221),
        true,
        RIG,
        false,
    ),
    spec(
        Pair,
        "pair",
        "Compare a pair",
        "Сравнить пару",
        plain(80),
        true,
        MODEL,
        false,
    ),
    spec(
        Flip,
        "flip",
        "Before / after (pair)",
        "До / после (пара)",
        plain(66),
        true,
        PAIR,
        false,
    ),
    spec(
        Worst,
        "worst",
        "Worst tile (pair)",
        "К худшему тайлу (пара)",
        plain(74),
        true,
        PAIR,
        false,
    ),
    spec(
        Edges,
        "edges",
        "Polygon edges",
        "Рёбра полигонов",
        plain(67),
        true,
        ALL,
        false,
    ),
    spec(
        Textures,
        "textures",
        "Textures / grey view",
        "Текстуры / серый вид",
        plain(86),
        true,
        ALL,
        false,
    ),
    spec(
        Escape,
        "escape",
        "Back / exit rig / close",
        "Назад / выйти из рига / закрыть",
        plain(27),
        false,
        ALL,
        false,
    ),
    spec(
        Prev,
        "prev",
        "Previous model",
        "Предыдущая модель",
        plain(37),
        false,
        VIEWER,
        true,
    ),
    spec(
        Next,
        "next",
        "Next model",
        "Следующая модель",
        plain(39),
        false,
        VIEWER,
        true,
    ),
    spec(
        Delete,
        "delete",
        "Move to Recycle Bin",
        "Переместить в корзину",
        plain(46),
        false,
        VIEWER,
        false,
    ),
    spec(
        Copy,
        "copy",
        "Copy file",
        "Копировать файл",
        ctrl(67),
        false,
        VIEWER,
        false,
    ),
    spec(
        Cut,
        "cut",
        "Cut file",
        "Вырезать файл",
        ctrl(88),
        false,
        VIEWER,
        false,
    ),
    spec(
        Paste,
        "paste",
        "Paste files",
        "Вставить файлы",
        ctrl(86),
        false,
        VIEWER,
        false,
    ),
    spec(
        Open,
        "open",
        "Open file",
        "Открыть файл",
        ctrl(79),
        false,
        VIEWER,
        false,
    ),
    spec(
        Undo,
        "undo",
        "Undo deletion",
        "Отменить удаление",
        ctrl(90),
        false,
        VIEWER,
        false,
    ),
    spec(
        Rename,
        "rename",
        "Rename file",
        "Переименовать файл",
        plain(113),
        false,
        VIEWER,
        false,
    ),
    spec(
        Refresh,
        "refresh",
        "Refresh folder",
        "Обновить папку",
        plain(116),
        false,
        VIEWER,
        false,
    ),
    spec(
        Properties,
        "properties",
        "File properties",
        "Свойства файла",
        Key::new(13, false, false, true),
        false,
        VIEWER,
        false,
    ),
    spec(
        Browser,
        "browser",
        "File browser / view",
        "\u{0424}\u{0430}\u{0439}\u{043b}\u{044b} / \u{0432}\u{0438}\u{0434}",
        plain(13),
        false,
        VIEWER,
        false,
    ),
    spec(
        BrowserUp,
        "browser_up",
        "Browser: row up",
        "\u{0421}\u{0442}\u{0440}\u{043e}\u{043a}\u{0430} \u{0432}\u{0432}\u{0435}\u{0440}\u{0445}",
        plain(38),
        false,
        BROWSER,
        true,
    ),
    spec(
        BrowserDown,
        "browser_down",
        "Browser: row down",
        "\u{0421}\u{0442}\u{0440}\u{043e}\u{043a}\u{0430} \u{0432}\u{043d}\u{0438}\u{0437}",
        plain(40),
        false,
        BROWSER,
        true,
    ),
    spec(
        BrowserParent,
        "browser_parent",
        "Browser: parent folder",
        "\u{041f}\u{0430}\u{043f}\u{043a}\u{0430} \u{0432}\u{044b}\u{0448}\u{0435}",
        plain(8),
        false,
        BROWSER,
        false,
    ),
];

const fn spec(
    command: Command,
    id: &'static str,
    en: &'static str,
    ru: &'static str,
    default: Key,
    rebindable: bool,
    modes: u8,
    repeat: bool,
) -> Spec {
    Spec {
        command,
        id,
        en,
        ru,
        default,
        rebindable,
        modes,
        repeat,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignError {
    Fixed,
    Invalid,
    Conflict(Command),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bindings([Key; COUNT]);
impl Default for Bindings {
    fn default() -> Self {
        Self(std::array::from_fn(|i| SPECS[i].default))
    }
}
impl Bindings {
    pub fn get(&self, command: Command) -> Key {
        self.0[command as usize]
    }

    pub fn assign(&mut self, command: Command, key: Key) -> Result<(), AssignError> {
        if !SPECS[command as usize].rebindable {
            return Err(AssignError::Fixed);
        }
        if let Some(other) = SPECS
            .iter()
            .find(|s| s.command != command && self.get(s.command) == key)
        {
            return Err(AssignError::Conflict(other.command));
        }
        if !key.editable() {
            return Err(AssignError::Invalid);
        }
        self.0[command as usize] = key;
        Ok(())
    }

    // INI may contain overrides in any order, including a valid swap. Validate
    // the complete binding set after reading rather than blocking intermediate keys.
    pub fn read_entry(&mut self, id: &str, value: &str) {
        if let Some(s) = SPECS.iter().find(|s| s.rebindable && s.id == id) {
            if let Some(key) = Key::parse(value) {
                self.0[s.command as usize] = key;
            }
        }
    }

    pub fn valid(&self) -> bool {
        self.0
            .iter()
            .enumerate()
            .all(|(i, k)| !self.0[..i].contains(k))
    }

    pub fn resolve(&self, key: Key, mode: Mode, first: bool) -> Option<Command> {
        SPECS
            .iter()
            .find(|s| {
                s.modes & mode.mask() != 0 && (first || s.repeat) && self.get(s.command) == key
            })
            .map(|s| s.command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_indexed_unique_and_roundtrippable() {
        let defaults = Bindings::default();
        assert!(defaults.valid());
        for (i, s) in SPECS.iter().enumerate() {
            assert_eq!(s.command as usize, i);
            assert!(!SPECS[..i].iter().any(|other| other.id == s.id));
            if s.rebindable {
                assert_eq!(Key::parse(&s.default.encode()), Some(s.default));
            }
        }
    }

    #[test]
    fn remap_respects_context_and_fixed_windows_keys() {
        let mut b = Bindings::default();
        assert_eq!(b.assign(Rig, plain(67)), Err(AssignError::Conflict(Edges)));
        assert_eq!(b.assign(Rig, ctrl(67)), Err(AssignError::Conflict(Copy)));
        assert_eq!(
            b.assign(Rig, plain(113)),
            Err(AssignError::Conflict(Rename))
        );
        assert_eq!(b.assign(Rig, ctrl(65)), Err(AssignError::Invalid));
        assert_eq!(b.assign(Rename, plain(81)), Err(AssignError::Fixed));
        assert_eq!(b.assign(Rig, plain(81)), Ok(()));
        assert_eq!(b.resolve(plain(82), Mode::Viewer, true), None);
        assert_eq!(b.resolve(plain(81), Mode::Viewer, true), Some(Rig));
        assert_eq!(b.resolve(plain(81), Mode::Pair, true), None);
        assert_eq!(b.resolve(plain(32), Mode::Viewer, true), None);
        assert_eq!(b.resolve(plain(32), Mode::Rig, true), Some(Play));
        assert_eq!(b.resolve(plain(32), Mode::Rig, false), None);
        assert_eq!(b.resolve(plain(37), Mode::Viewer, false), Some(Prev));
        assert_eq!(b.resolve(ctrl(67), Mode::Viewer, true), Some(Copy));
        assert_eq!(b.resolve(ctrl(67), Mode::Pair, true), None);
        assert_eq!(
            b.resolve(Key::new(13, false, false, true), Mode::Viewer, true),
            Some(Properties)
        );
    }

    #[test]
    fn read_allows_swaps_and_detects_conflicting_entries() {
        let mut b = Bindings::default();
        b.read_entry("rig", "67,0");
        assert!(!b.valid());
        b.read_entry("edges", "82,0");
        assert!(b.valid());
        b.read_entry("copy", "81,0");
        assert_eq!(b.get(Copy), ctrl(67));
        b.read_entry("rig", "0,0");
        assert_eq!(b.get(Rig), plain(67));
    }
}
