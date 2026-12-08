<p align="center">
  <img src="assets/brand/readme-hero.svg" alt="ExplorerVision — Нативное расширение Проводника Windows 10 / 11 на Rust" width="860" />
</p>

<p align="center">
  <a href="https://github.com/Jent12312/ExplorerTags/releases"><img src="https://img.shields.io/badge/Version-2.1.0-7C3AED?style=flat-square" alt="Version 2.1.0" /></a>
  <a href="https://github.com/Jent12312/ExplorerTags/actions/workflows/ci.yml"><img src="https://github.com/Jent12312/ExplorerTags/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/Jent12312/ExplorerTags/releases"><img src="https://img.shields.io/github/downloads/Jent12312/ExplorerTags/total?style=flat-square&color=7C3AED&label=Downloads" alt="Downloads" /></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Language-Rust%202021-DEA584?style=flat-square&logo=rust" alt="Rust 2021" /></a>
  <a href="https://slint.dev/"><img src="https://img.shields.io/badge/UI-Slint%20Fluent-8B5CF6?style=flat-square" alt="Slint UI" /></a>
  <a href="https://microsoft.com/windows"><img src="https://img.shields.io/badge/Platform-Windows%2010%20%2F%2011%20(x64)-6D28D9?style=flat-square&logo=windows" alt="Windows 10/11 x64" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPLv3%20%2F%20Commercial-10B981?style=flat-square" alt="Dual License: GPLv3 / Commercial" /></a>
  <img src="https://img.shields.io/badge/Dependencies-Zero%20Runtime-5B21B6?style=flat-square" alt="Zero External Runtime" />
</p>

<p align="center">
  <a href="README.md">English</a> / <strong>Русский</strong>
  &nbsp;/&nbsp;
  <a href="https://github.com/Jent12312/ExplorerTags/releases/latest">Скачать установщик (Releases)</a>
  &nbsp;/&nbsp;
  <a href="CHANGELOG.md">Журнал изменений</a>
  &nbsp;/&nbsp;
  <a href="https://github.com/Jent12312/ExplorerTags/discussions">Обсуждения (Discussions)</a>
  &nbsp;/&nbsp;
  <a href="https://boosty.to/jents">Поддержать (Boosty)</a>
  &nbsp;/&nbsp;
  <a href="#сборка-из-исходников">Сборка из исходников</a>
</p>

**ExplorerVision** *(ранее **ExplorerTags**)* — нативное расширение для Проводника Windows на **Rust + Slint + MinHook**, которое объединяет цветную маркировку и мульти-теги для **папок и любых файлов**, отображение размера папок прямо в родной колонке **«Размер»**, кастомизацию интерфейса Проводника и быстрый предпросмотр по клавише **Пробел** (QuickLook) с WebView2, 3D-просмотром, медиаплеером и пагинацией.

> [!NOTE]
> **О переименовании (v2.1.0):** Начиная с версии **v2.1.0**, проект **ExplorerTags** переименован в **ExplorerVision** — новое название точнее отражает расширенный набор возможностей (QuickLook с WebView2/3D/медиаплеером, нативные размеры папок и кастомизацию Проводника). Для бесшовного обновления с v2.0.0 без потери пользовательских данных и настроек внутренние имена крейтов, бинарников (`ExplorerTags.dll`, `ExplorerTagsUI.exe`, `explorer-tags-tray.exe`), ключи реестра, каталог `%APPDATA%\ExplorerTags` и адрес репозитория (`Jent12312/ExplorerTags`) сохранены прежними.

Полная история изменений доступна в [CHANGELOG.md](CHANGELOG.md).

<p align="center">
  <img src="docs/screenshots/explorer-folder-sizes.png" alt="Проводник Windows с цветными папками, группировкой по тегам, размерами папок и прозрачностью" width="820" />
</p>

---

## Ключевые возможности

### 1. Нативные теги для файлов и папок + Студия цвета папок
* **Нативные теги для любых файлов и папок:**
  * **Папки:** В контекстном меню Проводника доступен пункт **«Настроить папку...»** — цвет, иконка и мульти-теги (`desktop.ini` UTF-16 LE + `%APPDATA%\ExplorerTags\registry.json`).
  * **Любые файлы:** Теги для отдельных файлов хранятся в потоках **NTFS ADS** (`<файл>:ExplorerTags`) с резервной синхронизацией в `registry.json` — **без изменения байтов и контрольной суммы файла**.
  * **Интеграция с Проводником:** Отображение в колонках **«Тег проекта»** (`ExplorerTags.ProjectTag`) и **«Теги»** (`System.Keywords`) с группировкой, сортировкой, панелью подробностей (`PreviewDetails` / `FullDetails`) и всплывающими подсказками (`InfoTip`). Объединение с родными метаданными (`.jpg`, `.docx`, `.mp4` и др.) без дубликатов.
  * **Автоматическое включение столбца «Теги»:** При установке/регистрации `ExplorerTags.dll` стандартные шаблоны папок (`Generic`, `Documents`, `Downloads`, `Pictures`, `Music`, `Videos` и др.) получают столбец `System.Keywords` сразу после «Размер» (аккуратно удаляется при деинсталляции).
* **Мульти-теги и цвета по умолчанию:** Можно назначать сразу несколько тегов на объект; при выборе тега у папки автоматически подставляется закреплённый за ним цвет.
* **Студия цвета папок (RGB / HSL / ChooseColorW):** Генерация 8-слойных `.ico` (16×16 – 256×256) прямо в памяти, 24 предустановленных оттенка и каталог готовых иконок.
* **Защита от переименования (NTFS File ID):** Отслеживание 128-битного `FILE_ID_128` сохраняет привязку тегов при переименовании и перемещении папок.

<p align="center">
  <img src="docs/screenshots/folder-customizer.png" alt="Окно настройки цвета и тегов папки ExplorerVision" width="680" />
</p>

### 2. Размер папок в родной колонке «Размер» (`System.Size`)
* **Нативное отображение и единицы (`байт / КБ / МБ / ГБ / ТБ`):** Внутрипроцессные перехваты `windows.storage.dll` и `propsys.dll` (`PSFormatForDisplay` / `PSFormatForDisplayAlloc`) выводят размер папок в штатной колонке **«Размер»** и автоматически масштабируют единицы для файлов и папок вместо принудительных КБ.
* **Правильная сортировка:** Папки корректно сортируются по своему размеру как внутри группы папок, так и в смешанном режиме вместе с файлами.
* **Быстрый движок, bottom-up кэш и нулевой фоновый шторм:**
  * При запущенном **Voidtools Everything** размеры запрашиваются мгновенно через IPC (`< 1 мс`).
  * Без Everything используется нативный Win32-обход на базе `FindFirstFileExW` (`FIND_FIRST_EX_LARGE_FETCH`) с **bottom-up кэшированием подпапок** (до глубины 3) и двухконтурным планировщиком **Fast Lane / Deep Lane (LIFO)**.
  * Посчитанные размеры сохраняются на диск (`%APPDATA%\ExplorerTags\folder_sizes.json`) и мгновенно подгружаются после перезагрузки ПК.
  * Фоновый наблюдатель `ReadDirectoryChangesW` (без прав администратора) помечает изменённые узлы в памяти без лишней нагрузки на диск и пересчитывает только открытые пользователем папки.
* **Контроль нагрузки на диск и фильтры:**
  * **Тихий (по умолчанию, до ~10% диска):** фоновый поток `THREAD_MODE_BACKGROUND_BEGIN` с адаптивными паузами между батчами.
  * **Средний (~35% диска)** и **Быстрый** — переключаются мгновенно прямо во время обхода.
  * Тумблеры: смешанная сортировка папок с файлами, сетевые диски и **«Считать системные папки (Windows, Program Files, ProgramData)»** с предупреждением.

### 3. Кастомизация Проводника (`ExplorerTags.dll` + контроллер окон)
Встроенный резолвер PDB-символов (`pe_symbols.rs` с кэшированием RVA в `%APPDATA%\ExplorerTags\symbol_offsets.json`) и `minhook` обеспечивают нативное изменение поведения Проводника без сторонних утилит:
* **Зебра-строки в списке:** Чередующаяся мягкая подсветка строк в таблице/списке Проводника через `dui70.dll` (`DirectUI::Element::PaintBackground`).
* **Окна Проводника:** Регулировка прозрачности активного и неактивного окна (30%–100%), режимы без рамок (`BorderlessFrame`, `FullBorderless` с перетаскиванием по `Alt + ЛКМ`), закрепление `Always on Top` и скрытие пунктирной рамки фокуса (`ItemsView`).

<p align="center">
  <img src="docs/screenshots/tray-explorer-fx.png" alt="Вкладка «Вид Проводника» в параметрах ExplorerVision" width="740" />
</p>

### 4. Быстрый предпросмотр по клавише «Пробел» (QuickLook)
* **Мгновенный предпросмотр и бейдж тегов:** Открытие по **Пробелу** для файлов и папок (с защитой от облачных placeholder-ов OneDrive/iCloud) и отображением контурного бейджа тегов в шапке.
* **Встроенный Edge WebView2-хост:** Ленивая STA-инициализация с автовыгрузкой `msedgewebview2.exe` через 180 сек простоя и автоматическим откатом на Slint-рендер при отсутствии WebView2 Runtime.
* **Богатые форматы, таблицы и 3D:**
  * GitHub-стилизация Markdown, выделяемая подсветка синтаксиса кода, сортируемые и копируемые таблицы **CSV / TSV / XLSX**, нативный Chromium PDF без верхней панели инструментов, а также **офлайн WebGL2 3D-вьюер** для `.obj`, `.stl` и `.glb`.
  * **Пагинация больших файлов:** Постраничный просмотр текста/кода (500 строк) и таблиц CSV/TSV/XLSX (200 строк) с переключателем страниц в шапке QuickLook.
  * **Студийный медиаплеер:** Автозапуск, перемотка `−5с / +5с`, скраббер, сохраняемая громкость, скорость `0.5x–2x`, повтор и полноэкранный режим.
  * **Расширенные декодеры и кэш:** HEIC, HEIF, AVIF, TIFF, JXR, DDS и RAW (`.dng`, `.cr2`, `.nef`, `.arw`, `.orf`, `.rw2`) через Windows WIC, чёткий рендер `.svg` через `resvg`, `.docx` / `.pptx` / `.odt` / `.ods`, `.zip` (с декодированием кириллицы CP866/OEM), папки (с расчётом размера), асинхронный STA-воркер и LRU-кэш превью.

<p align="center">
  <img src="docs/screenshots/quicklook-code.png" alt="Быстрый предпросмотр кода с подсветкой синтаксиса в QuickLook" width="740" />
</p>

### 5. Ассистент в системном трее (`explorer-tags-tray`)
* Вкладка **«Объекты»** со списком всех размеченных папок и файлов, фильтром `Все / Папки / Файлы`, поиском и отображением размера.
* Управление справочником тегов (и цветами по умолчанию), вкладка **«Вид Проводника»**, настройка профилей нагрузки, темы (`Как в Windows` / `Тёмная` / `Светлая`) и автозапуска (синхронизированного с `StartupApproved\Run`).

<p align="center">
  <img src="docs/screenshots/tray-folders.png" alt="Ассистент в системном трее — список размеченных объектов" width="740" />
</p>

---

## Архитектура проекта

```
ExplorerTags/
├── assets/
│   └── brand/                   # Фирменный логотип, баннер и иконки (SVG, PNG, ICO)
├── crates/
│   ├── explorer-tags-core/      # Ядро: desktop.ini, NTFS ADS (:ExplorerTags),
│   │                            # NTFS File ID, Win32 FindFirstFileExW + bottom-up кэш,
│   │                            # IPC-брокер Named Pipe и резолвер PDB-символов
│   ├── explorer-tags-shell/     # COM In-Process DLL и внутрипроцессные хуки Explorer:
│   │                            # IExplorerCommand (папки и *), IPropertyStore,
│   │                            # MinHook для System.Size, сортировки, FolderTypes и DUI70
│   ├── explorer-tags-ui/        # Нативный Slint GUI настройки тегов, цветов и иконок
│   └── explorer-tags-tray/      # Фоновый агент трея: QuickLook (WebView2 + WIC + resvg),
│                                # контроллер окон, инжектор и наблюдатель ReadDirectoryChangesW
├── docs/screenshots/            # Скриншоты приложения
├── Icons/                       # Набор готовых иконок папок
├── res/                         # Схема свойств (PropertySchema.propdesc) и AppxManifest.xml
└── CHANGELOG.md                 # Журнал изменений по версиям
```

---

## Горячие клавиши и управление

| Действие | Где работает | Что происходит |
|---|---|---|
| **Space (Пробел)** | Проводник / Рабочий стол | Открыть / закрыть быстрый предпросмотр (QuickLook) |
| **Esc** | Окно QuickLook | Закрыть предпросмотр |
| **Ctrl + F** | QuickLook (режим кода) | Поиск по строкам файла |
| **Ctrl + Alt + B** | В любом месте | Переключить режим рамок Проводника |
| **Ctrl + Alt + T** | В любом месте | Включить / выключить прозрачность окон Проводника |
| **Alt + ЛКМ** | Полный Borderless Проводник | Перетаскивание окна Проводника за любую область |
| **ПКМ по папке / файлу** | Проводник Windows | Открыть **«Настроить папку...»** или **«Настроить теги файла...»** |
| **ЛКМ по иконке трея** | Панель задач | Открыть окно параметров ExplorerVision |

---

## Сборка из исходников

### Требования
* **ОС:** Windows 10 или Windows 11 (64-bit).
* **Rust:** 1.80+ (`x86_64-pc-windows-msvc`).
* **Visual Studio Build Tools / MSVC C++**.

### Команды сборки

```powershell
git clone https://github.com/Jent12312/ExplorerTags.git
cd ExplorerTags

cargo test --workspace
cargo clippy --workspace --all-targets
cargo build --release --workspace
```

Готовые бинарники появятся в `target\release\`:
* `ExplorerTags.dll` (регистрируется через `regsvr32 /s ExplorerTags.dll`)
* `ExplorerTagsUI.exe`
* `explorer-tags-tray.exe`

Готовый установщик для Windows доступен на странице [GitHub Releases](https://github.com/Jent12312/ExplorerTags/releases).

---

## Поддержать разработку

Если ExplorerVision экономит вам время, вы можете поддержать развитие проекта:

* **Boosty (карты РФ и зарубежные карты):** https://boosty.to/jents
* **USDT (TRC-20):** `TPGK1k7qynFsgck4t8J3LYANtAiEeJMYoE`
* **TON / USDT (TON):** `UQDaFAFwj2_4iEk9Vu7TL1cHSr4YaapMf3CKhm6Yn0OkM7It`

---

## Лицензия

Проект распространяется по модели **двойного лицензирования (Dual-License)**:
* **Открытая лицензия:** [GNU GPLv3](LICENSE) — бесплатно для личного использования и open-source проектов на условиях GPLv3.
* **Коммерческая лицензия:** [LICENSE-COMMERCIAL.md](LICENSE-COMMERCIAL.md) — для использования или встраивания в закрытые коммерческие продукты. Контакты: `atabek12312@gmail.com` / Telegram [@Atabek12312](https://t.me/Atabek12312).
