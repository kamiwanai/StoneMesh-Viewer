# StoneMeshThumb — миниатюры GLB для Проводника

Статус: опциональный нативный провайдер GLB-миниатюр. Отдельный крейт `shell-thumb/`, работает через Windows Shell; просмотрщик не требует установки DLL. Ленивые миниатюры внутри StoneMesh остаются отдельным механизмом.

## Что внутри

- `src/core.rs` — чистый CPU-модуль без Win32: ограниченное чтение потока, разбор
  GLB 2.0 (JSON-чанк + встроенный BIN), плоская заливка треугольников с
  перспективно-корректным z-буфером, фон-градиент, 2x supersampling для размеров
  <= 256 px, deadline-отмена. JSON-парсер переиспользуется из `../src/json.rs`
  без изменений; **до** него выполняется string/escape-aware pre-scan: лимит
  4 MiB, <= 100 000 JSON-значений/ключей, глубина <= 64 и проверка deadline,
  чтобы не раздувать память на `[0,0,0,...]` и не парсить после таймаута.
- `src/com.rs` — COM-сервер in-proc: `IThumbnailProvider` + `IInitializeWithStream`
  (сигнатуры сверены с `windows 0.58.0`), `IClassFactory`, экспорт
  `DllGetClassObject`/`DllCanUnloadNow`.
- `register.ps1`, `unregister.ps1` — опциональная регистрация только в
  `HKCU\Software\Classes`; только с явным `-ConfirmWrite`.
- `Cargo.toml`: Windows COM/GDI bindings + pinned scalar Rust meshoptimizer-rs 0.2.21
  (no SIMD, no C++ toolchain, one pure Rust libm dependency).

## COM-контракт

- CLSID провайдера: `{7C4F3A52-9D61-4E2B-A8F4-5B2E6D1C9A70}`
- IID обработчика миниатюр Shell: `{e357fccd-a995-4576-b01f-234630154e96}`
- Интерфейсы (windows 0.58):
  - `IThumbnailProvider::GetThumbnail(&self, cx: u32, phbmp: *mut HBITMAP, pdwalpha: *mut WTS_ALPHATYPE) -> windows_core::Result<()>`
  - `IInitializeWithStream::Initialize(&self, pstream: Option<&IStream>, grfmode: u32) -> windows_core::Result<()>`
- Провайдер получает от Shell только `IStream`, читает его от начала (Seek 0) с
  жёстким лимитом, не открывает файлы по пути, не читает sidecar-ресурсы, не
  использует `LoadLibrary`/внешний код/сеть/GPU.
- Возвращает 32-битный top-down DIB (`BI_RGB`, `WTSAT_ARGB`, альфа 255).
- При любой ошибке (парсер, лимит, таймаут, память, неверный поток) возвращается
  `E_FAIL` и пустой HBITMAP — Shell оставляет обычный fallback-icon, фальшивая
  картинка не создаётся.
- Изоляция: регистрация **не создаёт** `DisableProcessIsolation` (и удаляет
  устаревшее значение только под своим CLSID), поэтому действует штатный
  изолированный COM-surrogate Windows (`dllhost`/`prevhost`), а не `explorer.exe`.
  Это нужно проверить живым тестом в следующей задаче.

## Границы и лимиты

| Параметр | Лимит |
|---|---|
| Входной поток | 32 MiB (read_limited, declared size только подсказка) |
| JSON-чанк GLB | 4 MiB, <= 100 000 значений/ключей, вложенность <= 64; проверка до `json::parse` |
| Время на чтение+разбор+рендер | 1500 ms (deadline-проверки в pre-scan, циклах чтения и рендера) |
| Вершины / треугольники | 200 000 / 300 000 |
| Accessor count | 900 000; bufferViews <= 8192; accessors <= 4096 |
| Meshopt | 8 MiB per required decoded view; 16 MiB total per thumbnail (geometry only), 1 physical BIN + up to 15 logical buffers, <=512 MiB total declarations |
| Узлы / глубина / примитивы | 4096 / 64 / 4096 |
| Размер миниатюры | 1..1024 px (больше — обрезается до 1024), внутренний буфер <= 512² при 2x SS |
| Память | вход <= 32 MiB + JSON-дерево <= ~100k значений + геометрия + пиксели <= ~8 MiB + 16 MiB decoded geometry (meshopt only) |

GLB-прототип: только треугольные примитивы (`mode` 4; остальные пропускаются),
`POSITION` float VEC3 или целочисленный VEC3 с `KHR_mesh_quantization` (с учётом normalized и node TRS/matrix), индексы u8/u16/u32 или non-indexed, узлы `matrix`/TRS,
несколько примитивов/материалов (плоский `baseColorFactor`). Текстуры, нормали,
анимации, скины, морфы игнорируются. Внешние/встроенные через `uri` буферы,
sparse POSITION/indices are rejected. Additional URI-less buffers are accepted only as logical EXT_meshopt_compression placeholders in a meshopt-required GLB. The DLL decodes only POSITION / indices views using bounded scalar Rust, never allocates the full fallback buffer or unused UV/normal/texture data. The existing timeout and geometry caps still apply; large models return the ordinary icon.
`.gltf`, `.fbx`, `.obj` этим DLL **не поддерживаются** и регистрировать его для
них нельзя до реализации и проверки.

**Ограничение текстур (честно):** это не текстурное превью. Материал рисуется
одним плоским цветом из `baseColorFactor` (или палитрой по умолчанию); карты
`baseColorTexture`, нормалей, прозрачности и т.п. не читаются. Текстурированная
модель без `baseColorFactor` будет выглядеть однотонной (белесой/серой), хотя
силуэт и геометрия остаются узнаваемыми. Это осознанный компромисс прототипа,
а не полноценная замена рендеру StoneMesh.

## План опциональной регистрации (только HKCU, вручную)

Записываются только два места:

1. `HKCU\Software\Classes\CLSID\{7C4F3A52-9D61-4E2B-A8F4-5B2E6D1C9A70}`
   - `(Default)` = `StoneMesh GLB Thumbnail Provider`
   - `InprocServer32\(Default)` = полный путь к `StoneMeshThumb.dll`
   - `InprocServer32\ThreadingModel` = `Apartment`
   - `DisableProcessIsolation` отсутствует (изоляция по умолчанию)
2. `HKCU\Software\Classes\.glb\ShellEx\{e357fccd-a995-4576-b01f-234630154e96}`
   - `(Default)` = `{7C4F3A52-9D61-4E2B-A8F4-5B2E6D1C9A70}`

Не меняются: значение по умолчанию `.glb`, ProgID/ассоциации, HKLM, другие
расширения; флага `-Force`/override нет. `register.ps1` требует `-ConfirmWrite`,
проверяет имя DLL (`StoneMeshThumb.dll`) и **отказывается регистрироваться**,
если для `.glb` уже есть чужой thumbnail handler в HKLM/HKCR/HKCU — в ключах
`.glb\ShellEx\{e357fccd-...}`, `SystemFileAssociations\.glb\...` или в цепочке
ProgID из текущей ассоциации `.glb`. Разрешено только идемпотентное повторение,
если значение уже указывает на наш точный CLSID; наш существующий HKCU CLSID
тоже не перезаписывается, если описание/имя DLL не совпадают.

`unregister.ps1 -DllPath <тот же DLL> -ConfirmWrite` сначала проверяет без записи:
значение ShellEx в HKCU равно нашему CLSID, а ключ CLSID имеет наше описание и
`InprocServer32` с точным путём к переданному `StoneMeshThumb.dll`. При
несовпадении скрипт отказывает и ничего не удаляет. Удаляет только проверенное
значение ShellEx, пустой (после удаления нашего значения) ключ обработчика и
проверенный ключ CLSID; родительские `.glb`/`ShellEx` и чужие данные сохраняются.

**Откат (rollback):** до запуска можно вручную сделать `reg export` трёх ключей
HKCU (`CLSID\{7C4F3A52-...}`, `.glb\ShellEx\{e357fccd-...}`, `.glb`) в папку на
E: — скрипты этого не делают. Штатный откат:
`.\unregister.ps1 -DllPath "<тот же путь>\StoneMeshThumb.dll" -ConfirmWrite`.
Если скрипт отказал, не удаляйте ключи вслепую: сверьте описание/`InprocServer32`
и удалите вручную только свои значения. Explorer скрипты не перезапускают и
кэш не чистят — это отдельные ручные действия пользователя.

**Компромисс с кэшем:** системный кэш миниатюр Windows (`thumbcache_*.db`)
может находиться на системном SSD и обновляться самим Проводником. Провайдер не
добавляет собственный дисковый кэш/временные файлы и ничего не пишет на диск,
но обещать «только E:» для системного кэша Windows нельзя. Рабочие файлы и
сборка — только на E: (`.work/...`, `CARGO_TARGET_DIR` на E:).

## Следующая интеграционная задача

1. Сборка на E: (только с разрешения владельца, не в SM-16):
   `. .\.agents\dev.ps1 env; cargo +stable-x86_64-pc-windows-gnu build --release --manifest-path shell-thumb\Cargo.toml -j 2`
   Ожидается `StoneMeshThumb.dll`; проверить экспорт `DllGetClassObject` и
   `DllCanUnloadNow` (`dumpbin`/`objdump -p`), затем SHA256.
2. Изолированный smoke-тест в отдельном процессе (не Explorer, не проводник):
   загрузить только эту DLL, создать `IThumbnailProvider` через
   `DllGetClassObject`, передать `IInitializeWithStream` поток с синтетическим
   GLB (и с копией реального GLB на E:), проверить HBITMAP/пиксели/альфу,
   повторный вызов, ошибки/таймаут/лимиты, отсутствие записи в файлы.
3. Ручная проверка регистрации на копии файла в тестовой папке на E: с явного
   согласия владельца; проверить, что загружен `dllhost/prevhost`, а не Explorer;
   проверить панель сведений и сетку, обновление иконки после смены файла,
   отсутствие влияния на ассоциации; затем
   `unregister.ps1 -DllPath <тот же DLL> -ConfirmWrite`.
4. Расширение форматов: `.gltf` (stream + внешние ресурсы запрещены или
   реализованы отдельно), `.fbx`, `.obj` — тем же контрактом `core`, с теми же
   лимитами; для каждого расширения отдельная регистрация после проверки.
   Возможно переиспользование существующих парсеров Viewer, но без доступа к
   файловой системе из DLL.
5. Проверить на реальных моделях (кириллица/Unicode, большие файлы, битые GLB,
   текстурированные материалы): плоская заливка без текстур может выглядеть
   однотонной/белёсой (см. ограничение текстур выше) — при необходимости добавить
   ограниченное чтение baseColor-текстур позже, не раздувая прототип.

## Проверки SM-16 (выполнены)

- `rustc +stable-x86_64-pc-windows-gnu --edition 2021 -D warnings --test shell-thumb\src\core.rs`
  (standalone, только std, без Cargo): 10/10 PASS (7 core + 3 json), включая
  синтетический куб со сверкой с точным фоном по строкам, TRS/matrix, Unicode,
  битые/огромные GLB, JSON-amplification pre-scan (100k значений, строки/escape,
  глубина, deadline), обёрнутый `componentType`, deadline, лимит потока,
  ограничение размера 1024.
- `rustfmt --edition 2021 --check`, PowerShell Parser для обоих скриптов
  (без выполнения) и статическая сверка COM-сигнатур с `windows 0.58.0`;
  DLL собрана и проверена: 11/11 CPU-тестов, прямой COM-сценарий и Windows Shell `IShellItemImageFactory` на стандартном и квантизованном GLB. Регистрация опциональна; отдельная панель предпросмотра и текстуры не поддерживаются.
