use crate::{compare::TileReason, report::Verdict};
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

    pub fn open_in_blender(self) -> &'static str {
        self.pick("Open in Blender", "Открыть в Blender")
    }

    pub fn blender_not_found(self) -> &'static str {
        self.pick(
            "Blender was not found. Install Blender or add blender.exe to PATH.",
            "Blender не найден. Установите Blender или добавьте blender.exe в PATH.",
        )
    }

    pub fn blender_unsupported(self) -> &'static str {
        self.pick(
            "This file type cannot be opened in Blender. Supported: GLB, glTF, FBX, OBJ.",
            "Этот формат нельзя открыть в Blender. Поддерживаются: GLB, glTF, FBX, OBJ.",
        )
    }

    pub fn blender_missing_file(self) -> &'static str {
        self.pick(
            "The selected model file was not found.",
            "Выбранный файл модели не найден.",
        )
    }

    pub fn blender_launch_failed(self, error: &str) -> String {
        match self {
            Self::En => format!("Could not start Blender: {error}"),
            Self::Ru => format!("Не удалось запустить Blender: {error}"),
        }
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

    pub fn pair_button(self) -> &'static str {
        self.pick("Pair", "Пара")
    }

    pub fn pair_back(self) -> &'static str {
        self.pick("← Back", "← Назад")
    }

    pub fn pair_source_empty(self) -> &'static str {
        self.pick("Source: choose…", "Исходник: выбрать…")
    }

    pub fn pair_source_value(self, file: &str) -> String {
        match self {
            Self::En => format!("Source: {file}"),
            Self::Ru => format!("Исходник: {file}"),
        }
    }

    pub fn pair_candidate_empty(self) -> &'static str {
        self.pick("Candidate: choose…", "Вариант: выбрать…")
    }

    pub fn pair_candidate_value(self, file: &str) -> String {
        match self {
            Self::En => format!("Candidate: {file}"),
            Self::Ru => format!("Вариант: {file}"),
        }
    }

    pub fn pair_compare(self) -> &'static str {
        self.pick("Compare", "Сравнить")
    }

    pub fn pair_flip_source(self) -> &'static str {
        self.pick("Before · source", "До · исходник")
    }

    pub fn pair_flip_candidate(self) -> &'static str {
        self.pick("After · candidate", "После · вариант")
    }

    pub fn pair_jump(self, key: &str) -> String {
        format!("{} ({key})", self.pick("Worst tile", "К худшему"))
    }
    pub fn pair_empty(self) -> &'static str {
        self.pick(
            "Choose a source and a candidate to compare",
            "Выберите исходник и вариант для сравнения",
        )
    }

    pub fn pair_loading(self, source: &str, candidate: &str) -> String {
        match self {
            Self::En => format!("Loading pair…  {source}  ↔  {candidate}"),
            Self::Ru => format!("Загрузка пары…  {source}  ↔  {candidate}"),
        }
    }

    pub fn pair_source_failed(self, file: &str, error: &str) -> String {
        match self {
            Self::En => format!("Could not load source {file}: {error}"),
            Self::Ru => format!("Не удалось загрузить исходник {file}: {error}"),
        }
    }

    pub fn pair_candidate_failed(self, file: &str, error: &str) -> String {
        match self {
            Self::En => format!("Could not load candidate {file}: {error}"),
            Self::Ru => format!("Не удалось загрузить вариант {file}: {error}"),
        }
    }

    pub fn pair_load_failed(self, error: &str) -> String {
        match self {
            Self::En => format!("Could not load pair: {error}"),
            Self::Ru => format!("Не удалось загрузить пару: {error}"),
        }
    }

    pub fn pair_no_compare(self) -> &'static str {
        self.pick(
            "Comparison not run — press Compare",
            "Сравнение не запускалось — нажмите «Сравнить»",
        )
    }

    pub fn pair_summary(
        self,
        tiles: usize,
        missing: usize,
        extra: usize,
        depth: usize,
        color: usize,
        alpha: usize,
    ) -> String {
        match self {
            Self::En => format!(
                "Calculated · differing tiles: {tiles} · geometry −{missing} +{extra} px · depth {depth} px · color {color} px · alpha {alpha} px"
            ),
            Self::Ru => format!(
                "Рассчитано · тайлов с отличиями: {tiles} · геометрия −{missing} +{extra} пкс · глубина {depth} пкс · цвет {color} пкс · альфа {alpha} пкс"
            ),
        }
    }

    pub fn pair_no_worst(self) -> &'static str {
        self.pick(
            "No differing tiles in the measured passes",
            "Тайлов с отличиями в измеренных проходах нет",
        )
    }

    pub fn pair_worst(
        self,
        index: usize,
        total: usize,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        reasons: &str,
    ) -> String {
        match self {
            Self::En => {
                format!(
                    "Worst retained tile {index}/{total} (preview): ({x}, {y}) {width}×{height} px · {reasons}"
                )
            }
            Self::Ru => {
                format!(
                    "Худший из сохранённых тайлов {index}/{total} (превью): ({x}, {y}) {width}×{height} пкс · {reasons}"
                )
            }
        }
    }

    pub fn pair_compare_working(self) -> &'static str {
        self.pick(
            "Comparing… (Esc/Back cancels)",
            "Сравнение… (Esc/Назад — отмена)",
        )
    }

    pub fn pair_hint(self, flip: &str, worst: &str) -> String {
        match self {
            Self::En => format!("{flip} — before/after · {worst} — worst tile · Esc — back"),
            Self::Ru => format!("{flip} — до/после · {worst} — к худшему · Esc — назад"),
        }
    }
    pub fn pair_blend_warning(self) -> &'static str {
        self.pick(
            "BLEND materials: translucency is diagnostic only, visibility not verified",
            "Материалы BLEND: прозрачность только диагностика, видимость не проверена",
        )
    }

    pub fn pair_compare_cancelled(self) -> &'static str {
        self.pick("Comparison cancelled", "Сравнение отменено")
    }

    pub fn pair_incomplete(self, code: &str, detail: &str) -> String {
        match self {
            Self::En if detail.is_empty() => {
                format!("Comparison incomplete ({code}) — not a success")
            }
            Self::En => format!("Comparison incomplete ({code}) — not a success · {detail}"),
            Self::Ru if detail.is_empty() => format!("Сравнение неполное ({code}) — не успех"),
            Self::Ru => format!("Сравнение неполное ({code}) — не успех · {detail}"),
        }
    }

    pub fn pair_error(self, code: &str, detail: &str) -> String {
        match self {
            Self::En if detail.is_empty() => format!("Comparison error ({code})"),
            Self::En => format!("Comparison error ({code}): {detail}"),
            Self::Ru if detail.is_empty() => format!("Ошибка сравнения ({code})"),
            Self::Ru => format!("Ошибка сравнения ({code}): {detail}"),
        }
    }

    pub fn report_button(self) -> &'static str {
        self.pick("Report…", "Отчёт…")
    }

    pub fn report_filter(self) -> PCWSTR {
        match self {
            Self::En => w!("Reports (*.jsonl)\0*.jsonl\0All files (*.*)\0*.*\0"),
            Self::Ru => w!("Отчёты (*.jsonl)\0*.jsonl\0Все файлы (*.*)\0*.*\0"),
        }
    }

    pub fn journal_filter(self) -> PCWSTR {
        match self {
            Self::En => w!("Review journal (*.jsonl)\0*.jsonl\0All files (*.*)\0*.*\0"),
            Self::Ru => w!("Журнал проверки (*.jsonl)\0*.jsonl\0Все файлы (*.*)\0*.*\0"),
        }
    }

    pub fn journal_default_name(self) -> &'static str {
        self.pick("review-journal.jsonl", "журнал-проверки.jsonl")
    }

    pub fn report_panel_title(self, file: &str, rows: usize, problems: usize) -> String {
        match self {
            Self::En => format!("Report: {file} · {rows} entries · {problems} problems"),
            Self::Ru => format!("Отчёт: {file} · записей: {rows} · проблем: {problems}"),
        }
    }

    pub fn report_close(self) -> &'static str {
        self.pick("Close", "Закрыть")
    }

    pub fn report_prev_problem(self) -> &'static str {
        self.pick("◀ Problem", "◀ Проблема")
    }

    pub fn report_next_problem(self) -> &'static str {
        self.pick("Problem ▶", "Проблема ▶")
    }

    pub fn report_journal(self) -> &'static str {
        self.pick("Journal…", "Журнал…")
    }

    pub fn report_accept(self) -> &'static str {
        self.pick("Accept", "Принять")
    }

    pub fn report_reject(self) -> &'static str {
        self.pick("Reject", "Отклонить")
    }

    pub fn report_row_text(
        self,
        status: &str,
        reasons: &str,
        source: &str,
        candidate: &str,
    ) -> String {
        match self {
            Self::En => format!("{status} · {reasons} · {source} -> {candidate}"),
            Self::Ru => format!("{status} · {reasons} · {source} → {candidate}"),
        }
    }

    pub fn report_missing_path(self, path: &str) -> String {
        match self {
            Self::En => format!("Report path is missing: {path}"),
            Self::Ru => format!("Файл из отчёта не найден: {path}"),
        }
    }

    pub fn report_unsupported_path(self, path: &str) -> String {
        match self {
            Self::En => format!("Report model format is not supported: {path}"),
            Self::Ru => format!("Формат модели из отчёта не поддерживается: {path}"),
        }
    }

    pub fn report_load_failed(self, error: &str) -> String {
        match self {
            Self::En => format!("Could not open report: {error}"),
            Self::Ru => format!("Не удалось открыть отчёт: {error}"),
        }
    }

    pub fn report_no_entries(self) -> &'static str {
        self.pick("Report has no entries", "В отчёте нет записей")
    }

    pub fn report_restored(self, camera: bool, defect: bool) -> &'static str {
        match (self, camera, defect) {
            (Self::En, true, true) => "Stored camera and defect location restored from report",
            (Self::En, true, false) => "Stored camera restored from report",
            (Self::En, false, true) => "Stored defect location restored from report",
            (Self::En, false, false) => "Report entry has no stored camera or defect location",
            (Self::Ru, true, true) => "Сохранённые камера и место дефекта восстановлены из отчёта",
            (Self::Ru, true, false) => "Сохранённая камера восстановлена из отчёта",
            (Self::Ru, false, true) => "Сохранённое место дефекта восстановлено из отчёта",
            (Self::Ru, false, false) => "В записи отчёта нет сохранённых камеры и места дефекта",
        }
    }

    pub fn report_journal_selected(self, file: &str) -> String {
        match self {
            Self::En => format!("Journal: {file} (append only)"),
            Self::Ru => format!("Журнал: {file} (только дозапись)"),
        }
    }

    pub fn report_journal_missing(self) -> &'static str {
        self.pick(
            "Choose a journal file before saving a verdict",
            "Выберите файл журнала перед сохранением решения",
        )
    }

    pub fn report_journal_error(self, error: &str) -> String {
        match self {
            Self::En => format!("Journal error: {error}"),
            Self::Ru => format!("Ошибка журнала: {error}"),
        }
    }

    pub fn verdict_label(self, verdict: Verdict) -> &'static str {
        match (self, verdict) {
            (Self::En, Verdict::Accepted) => "accepted",
            (Self::En, Verdict::Rejected) => "rejected",
            (Self::Ru, Verdict::Accepted) => "принято",
            (Self::Ru, Verdict::Rejected) => "отклонено",
        }
    }

    pub fn report_verdict_saved(self, verdict: Verdict, file: &str) -> String {
        match self {
            Self::En => format!(
                "Owner verdict saved: {} → {file}",
                self.verdict_label(verdict)
            ),
            Self::Ru => format!(
                "Решение проверяющего сохранено: {} → {file}",
                self.verdict_label(verdict)
            ),
        }
    }

    pub fn tile_reason(self, reason: TileReason) -> &'static str {
        match reason {
            TileReason::MissingGeometry => self.pick("missing geometry", "нет геометрии"),
            TileReason::InteriorHole => self.pick("internal hole", "внутренний разрыв"),
            TileReason::ExteriorShape => self.pick("outer shape loss", "потеря внешней формы"),
            TileReason::ExtraGeometry => self.pick("extra geometry", "лишняя геометрия"),
            TileReason::DepthDifference => self.pick("depth difference", "разница глубины"),
            TileReason::BaseColorDifference => {
                self.pick("base color difference", "разница базового цвета")
            }
            TileReason::AlphaVisibleDifference => {
                self.pick("alpha visibility difference", "разница видимости альфы")
            }
            TileReason::BlendDiagnostic => {
                self.pick("BLEND (diagnostic only)", "BLEND (только диагностика)")
            }
        }
    }

    pub fn rig_title(self, joints: usize, clips: usize) -> String {
        match self {
            Self::En => format!("Rig · {joints} joints · {clips} clips"),
            Self::Ru => format!("Риг · костей: {joints} · клипов: {clips}"),
        }
    }

    pub fn rig_loading(self, file: &str) -> String {
        match self {
            Self::En => format!("Loading rig… {file}"),
            Self::Ru => format!("Загрузка рига… {file}"),
        }
    }

    pub fn rig_failed(self, error: &str) -> String {
        match self {
            Self::En => format!("Rig error: {error}"),
            Self::Ru => format!("Ошибка рига: {error}"),
        }
    }

    pub fn rig_only_gltf(self) -> &'static str {
        self.pick(
            "Rig/animation is available for GLB and glTF only",
            "Риг/анимация доступны только для GLB и glTF",
        )
    }

    pub fn rig_fbx_unsupported(self) -> &'static str {
        self.pick(
            "FBX animation is not supported (GLB/glTF only)",
            "Анимация FBX не поддерживается (только GLB/glTF)",
        )
    }

    pub fn rig_model_loading(self) -> &'static str {
        self.pick("Model is still loading", "Модель ещё загружается")
    }

    pub fn rig_no_clips(self) -> &'static str {
        self.pick("No clips (rest pose)", "Нет клипов (поза покоя)")
    }

    pub fn rig_play(self) -> &'static str {
        self.pick("Play", "Пуск")
    }

    pub fn rig_pause(self) -> &'static str {
        self.pick("Pause", "Пауза")
    }

    pub fn rig_clip_prefix(self, index: usize, count: usize, name: &str) -> String {
        match self {
            Self::En => format!("Clip {index}/{count}: {name}  "),
            Self::Ru => format!("Клип {index}/{count}: {name}  "),
        }
    }

    pub fn rig_time_unit(self) -> &'static str {
        self.pick(" s", " с")
    }

    pub fn rig_clip(
        self,
        index: usize,
        count: usize,
        name: &str,
        time: f32,
        duration: f32,
    ) -> String {
        format!(
            "{}{time:.2} / {duration:.2}{}",
            self.rig_clip_prefix(index, count, name),
            self.rig_time_unit()
        )
    }

    pub fn rig_parse_failed(self) -> &'static str {
        self.pick("Rig parsing failed", "Ошибка разбора рига")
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

    #[test]
    fn pair_labels_and_limitations_are_localized() {
        assert_eq!(Lang::En.pair_button(), "Pair");
        assert_eq!(Lang::Ru.pair_button(), "Пара");
        assert_eq!(Lang::En.pair_back(), "← Back");
        assert_eq!(Lang::Ru.pair_back(), "← Назад");
        assert_eq!(Lang::En.pair_flip_source(), "Before · source");
        assert_eq!(Lang::Ru.pair_flip_candidate(), "После · вариант");
        assert_eq!(
            Lang::En.pair_summary(2, 10, 4, 3, 8, 1),
            "Calculated · differing tiles: 2 · geometry −10 +4 px · depth 3 px · color 8 px · alpha 1 px"
        );
        assert_eq!(
            Lang::En.pair_worst(1, 3, 32, 64, 32, 32, "missing geometry"),
            "Worst retained tile 1/3 (preview): (32, 64) 32×32 px · missing geometry"
        );
        assert_eq!(
            Lang::Ru.pair_worst(1, 3, 32, 64, 32, 32, "нет геометрии"),
            "Худший из сохранённых тайлов 1/3 (превью): (32, 64) 32×32 пкс · нет геометрии"
        );
        assert!(Lang::En.pair_compare_working().contains("cancels"));
        assert!(Lang::Ru.pair_compare_working().contains("отмена"));
        assert_eq!(
            Lang::En.tile_reason(crate::compare::TileReason::MissingGeometry),
            "missing geometry"
        );
        assert_eq!(
            Lang::Ru.tile_reason(crate::compare::TileReason::BlendDiagnostic),
            "BLEND (только диагностика)"
        );
        assert!(Lang::En.pair_blend_warning().contains("not verified"));
        assert!(Lang::Ru.pair_blend_warning().contains("не проверена"));
        assert_eq!(
            Lang::En.pair_incomplete("missing_render", ""),
            "Comparison incomplete (missing_render) — not a success"
        );
        assert_eq!(
            Lang::Ru.pair_error("render_failed", "bad"),
            "Ошибка сравнения (render_failed): bad"
        );
        assert_eq!(Lang::En.pair_compare_cancelled(), "Comparison cancelled");
    }
}
