# 🎨 ExplorerTags for Windows 10/11 (v2.0 Rust Edition)

[![Rust](https://img.shields.io/badge/Language-Rust%202021-DEA584?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![Slint UI](https://img.shields.io/badge/UI-Slint%20Fluent%20Design-0078D4?style=flat-square&logo=windows11)](https://slint.dev/)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%20%2F%2011%20(x64)-0078D7?style=flat-square&logo=windows)](https://microsoft.com/windows)
[![License](https://img.shields.io/badge/License-MIT-green?style=flat-square)](LICENSE)
[![Zero Runtime](https://img.shields.io/badge/Dependencies-Zero%20External%20Runtime-success?style=flat-square)]()

**ExplorerTags** — нативное расширение для Проводника Windows на **Rust + Slint + MinHook**, которое объединяет цветную маркировку и мульти-теги для **папок** *(теги для отдельных файлов пока не работают)*, отображение размера папок прямо в родной колонке **«Размер»**, кастомизацию интерфейса Проводника и быстрый предпросмотр файлов по клавише **Пробел** (QuickLook).

<p align="center">
  <img src="docs/screenshots/explorer-folder-sizes.png" alt="Проводник Windows с цветными папками, группировкой по тегам, размерами папок и прозрачностью" width="820" />
</p>

---

## ⚡ Ключевые возможности

### 🎨 1. Цвет папок и мульти-теги для папок
> [!NOTE]
> **Теги для файлов пока не работают:** функция назначения и отображения тегов для отдельных файлов временно не работает (экспериментальный задел). Стабильно поддерживаются теги, иконки и цветовая маркировка для **папок**.

* **Папки:** В контекстном меню Проводника доступен пункт **«Настроить папку...»**.
* **Безопасное хранение тегов:** Для **папок** используются `desktop.ini` (UTF-16 LE) + системная иконка и цвет + `registry.json`.
* **Мульти-теги и цвета по умолчанию:** Можно назначать сразу несколько тегов на объект; при выборе тега у папки автоматически подставляется закреплённый за ним цвет.
* **Студия цвета папок (RGB / HSL / ChooseColorW):** Генерация 8-слойных `.ico` (16×16 – 256×256) прямо в памяти, 24 предустановленных оттенка и каталог готовых иконок.
* **Защита от переименования (NTFS File ID):** Отслеживание 128-битного `FILE_ID_128` сохраняет привязку тегов при переименовании и перемещении папок.

<p align="center">
  <img src="docs/screenshots/folder-customizer.png" alt="Окно настройки цвета и тегов папки ExplorerTagsUI" width="680" />
</p>

### 📊 2. Размер папок в родной колонке «Размер» (`System.Size`)
* **Нативное отображение и единицы (`байт / КБ / МБ / ГБ / ТБ`):** Внутрипроцессные перехваты `windows.storage.dll` и `propsys.dll` (`PSFormatForDisplay` / `PSFormatForDisplayAlloc`) выводят размер папок в штатной колонке **«Размер»** и автоматически масштабируют единицы для файлов и папок вместо принудительных КБ.
* **Правильная сортировка:** Папки корректно сортируются по своему размеру как внутри группы папок, так и в смешанном режиме вместе с файлами.
* **Постоянный кэш и точечный пересчёт:**
  * Посчитанные размеры сохраняются на диск (`%APPDATA%\ExplorerTags\folder_sizes.json`) и мгновенно загружаются после закрытия Проводника или перезагрузки ПК.
  * Фоновый наблюдатель `ReadDirectoryChangesW` (без прав администратора) при изменении файла пересчитывает **только** затронутую папку и её закэшированных родителей.
* **Гибридный движок и контроль нагрузки на диск:**
  * Если запущен **Voidtools Everything**, размеры запрашиваются мгновенно через IPC (`< 1 мс`).
  * Без Everything работает фоновый обход с выбором профиля нагрузки в настройках:
    * **Тихий (по умолчанию, до ~10% диска):** 1 фоновый поток в режиме `THREAD_MODE_BACKGROUND_BEGIN` с адаптивными паузами между батчами — диск не нагружается (большие каталоги могут сканироваться до 30 минут, затем результат навсегда остаётся в кэше).
    * **Средний (~35% диска)** и **Быстрый** — для ускоренного пересчёта при необходимости.

### 🪟 3. Кастомизация Проводника (`ExplorerTags.dll` + контроллер окон)
Встроенный резолвер PDB-символов (`pe_symbols.rs` с кэшированием RVA в `%APPDATA%\ExplorerTags\symbol_offsets.json`) и `minhook` обеспечивают нативное изменение поведения Проводника без сторонних утилит:
* **Зебра-строки в списке:** Чередующаяся мягкая подсветка строк в таблице/списке Проводника через `dui70.dll` (`DirectUI::Element::PaintBackground`).
* **Окна Проводника:** Регулировка прозрачности активного и неактивного окна (30%–100%), режимы без рамок (`BorderlessFrame`, `FullBorderless` с перетаскиванием по `Alt + ЛКМ`), закрепление `Always on Top` и скрытие пунктирной рамки фокуса (`ItemsView`).

<p align="center">
  <img src="docs/screenshots/tray-explorer-fx.png" alt="Вкладка «Вид Проводника» в параметрах ExplorerTags" width="740" />
</p>

### 🔍 4. Быстрый предпросмотр по клавише «Пробел» (QuickLook)
* Мгновенное открытие предпросмотра для файлов и папок с защитой от облачных placeholder-ов OneDrive/iCloud.
* Поддержка изображений (масштаб `100% / По окну`), кода с подсветкой и поиском по строкам (`Ctrl+F`, UTF-16 LE/BE, UTF-8, CP_ACP), документов `.docx` / `.xlsx` / `.pptx` / `.odt` / `.ods`, архивов, PDF и папок (с расчётом размера), с учётом мультимониторного DPI.

<p align="center">
  <img src="docs/screenshots/quicklook-code.png" alt="Быстрый предпросмотр кода с подсветкой синтаксиса в QuickLook" width="740" />
</p>

### ⚙️ 5. Ассистент в системном трее (`explorer-tags-tray`)
* Список всех размеченных папок с фильтрацией по тегам, поиском и отображением размера.
* Управление справочником тегов (и цветами по умолчанию), вкладка **«Вид Проводника»**, настройка профилей нагрузки, темы (`Как в Windows` / `Тёмная` / `Светлая`) и автозапуска.

<p align="center">
  <img src="docs/screenshots/tray-folders.png" alt="Ассистент в системном трее — список размеченных папок" width="740" />
</p>

---

## 🏛️ Архитектура проекта

```
ExplorerTags/
├── crates/
│   ├── explorer-tags-core/      # Ядро: desktop.ini, NTFS ADS (:ExplorerTags),
│   │                            # NTFS File ID, кэш размеров и 10% I/O троттлинг,
│   │                            # IPC-брокер Named Pipe и резолвер PDB-символов
│   ├── explorer-tags-shell/     # COM In-Process DLL и внутрипроцессные хуки Explorer:
│   │                            # IExplorerCommand (папки и *), IPropertyStore,
│   │                            # MinHook для System.Size, сортировки, меню и DUI70
│   ├── explorer-tags-ui/        # Нативный Slint GUI настройки тегов, цветов и иконок
│   └── explorer-tags-tray/      # Фоновый агент трея: QuickLook, контроллер окон,
│                                # инжектор ExplorerTags.dll и наблюдатель ReadDirectoryChangesW
├── Icons/                       # Набор готовых иконок папок
├── res/                         # Схема свойств (PropertySchema.propdesc) и AppxManifest.xml
└── installer.iss                # Скрипт Inno Setup для сборки установщика
```

---

## ⌨️ Горячие клавиши и управление

| Действие | Где работает | Что происходит |
|---|---|---|
| **Space (Пробел)** | Проводник / Рабочий стол | Открыть / закрыть быстрый предпросмотр (QuickLook) |
| **Esc** | Окно QuickLook | Закрыть предпросмотр |
| **Ctrl + F** | QuickLook (режим кода) | Поиск по строкам файла |
| **Ctrl + Alt + B** | В любом месте | Переключить режим рамок Проводника |
| **Ctrl + Alt + T** | В любом месте | Включить / выключить прозрачность окон Проводника |
| **Alt + ЛКМ** | Полный Borderless Проводник | Перетаскивание окна Проводника за любую область |
| **ПКМ по папке** *(или файлу)* | Проводник Windows | Пункт **«Настроить папку...»** *(пункт **«Настроить теги файла...»** для файлов пока не работает)* |
| **ЛКМ по иконке трея** | Панель задач | Открыть окно параметров ExplorerTags |

---

## 🔨 Сборка из исходников

### Требования
* **ОС:** Windows 10 или Windows 11 (64-bit).
* **Rust:** 1.80+ (target `x86_64-pc-windows-msvc`).
* **Visual Studio Build Tools / MSVC C++**.
* **Inno Setup 6 / 7** (опционально, для сборки `Setup.exe`).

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

### Сборка установщика (Inno Setup 6 / 7)

```powershell
& "C:\Program Files\Inno Setup 7\ISCC.exe" installer.iss
```

Готовый установщик будет создан в `InstallerOutput\ExplorerTags_Setup_v2.0.exe`. При запуске он закроет старые процессы, скопирует файлы в `%APPDATA%\ExplorerTags\`, зарегистрирует COM DLL, добавит `explorer-tags-tray.exe` в автозагрузку, перезапустит Проводник и запустит ассистента в трее.

---

## 📄 Лицензия

Проект распространяется под открытой лицензией [MIT](LICENSE).
