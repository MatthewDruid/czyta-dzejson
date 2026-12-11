//! Czyta-Dzejson — prosta przeglądarka i edytor plików JSON i XML.
//!
//! XML jest odwzorowywany na drzewo JSON (zob. moduł [`xml`]) i zapisywany z powrotem jako XML.
//!
//! Lewy panel: drzewo obiektów/tablic. Prawy panel: pola zaznaczonego węzła.
//! Menu kontekstowe pól pozwala edytować strukturę i otwierać wartości
//! w osobnych oknach — jako tekst albo (gdy tekst zawiera JSON) jako kolejną
//! przeglądarkę. Zmiany z takiego okna można zapisać z powrotem do pola źródłowego.

// Windows: wydanie nie otwiera dodatkowego okna konsoli obok aplikacji.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod search;
mod xml;

use std::path::{Path, PathBuf};

use eframe::egui;
use serde_json::Value;

const APP_NAME: &str = "Czyta-Dzejson";
const UNDO_LIMIT: usize = 200;
/// Znacznik okna głównego w tytule.
const MAIN_MARK: &str = "◆";
/// Znacznik okna podrzędnego w tytule.
const SUB_MARK: &str = "↳";

const USAGE: &str = "\
Użycie: czyta-dzejson [OPCJE] [PLIK.json | PLIK.xml]

Opcje:
  -R, --readonly   tryb tylko do odczytu (jak `vim -R`)
  -h, --help       pokaż tę pomoc";

fn main() -> eframe::Result {
    let mut readonly = false;
    let mut initial: Option<PathBuf> = None;
    let mut only_files = false;
    for arg in std::env::args_os().skip(1) {
        match arg.to_str() {
            Some("--") if !only_files => only_files = true,
            Some("-R" | "--readonly") if !only_files => readonly = true,
            Some("-h" | "--help") if !only_files => {
                println!("{USAGE}");
                return Ok(());
            }
            Some(s) if s.starts_with('-') && s.len() > 1 && !only_files => {
                eprintln!("Nieznana opcja: {s}\n\n{USAGE}");
                std::process::exit(2);
            }
            _ if initial.is_none() => initial = Some(PathBuf::from(arg)),
            _ => {
                eprintln!("Można podać tylko jeden plik.\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_inner_size([1000.0, 650.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };

    eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |_cc| {
            let mut app = App {
                readonly,
                ..Default::default()
            };
            if let Some(path) = initial {
                app.open(&path);
            }
            Ok(Box::new(app))
        }),
    )
}

// ===========================================================================
// Aplikacja (okno główne)

#[derive(Default)]
struct App {
    path: Option<PathBuf>,
    view: Option<JsonView>,
    /// Błąd wczytywania pliku (gdy `view` jest puste).
    load_error: Option<String>,
    /// Komunikat na pasku narzędzi: Ok = informacja, Err = błąd.
    status: Option<Result<String, String>>,
    windows: Vec<SubWindow>,
    next_id: u64,
    /// Tryb tylko do odczytu (`-R`) — obowiązuje we wszystkich oknach.
    readonly: bool,
    /// Format otwartego pliku — w nim zapisuje „Zapisz”.
    format: DocFormat,
    /// Akcja czekająca na decyzję w sprawie niezapisanych zmian.
    pending: Option<Pending>,
    allow_close: bool,
    last_title: String,
}

#[derive(Clone)]
enum Pending {
    New,
    Open,
    OpenPath(PathBuf),
    Quit,
}

impl App {
    fn alloc_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn main_dirty(&self) -> bool {
        self.view.as_ref().is_some_and(|v| v.dirty)
    }

    fn open(&mut self, path: &Path) {
        let result = std::fs::read(path)
            .map_err(|e| format!("Nie można odczytać pliku: {e}"))
            .and_then(|bytes| {
                String::from_utf8(bytes).map_err(|e| format!("Plik nie jest w UTF-8: {e}"))
            })
            .and_then(|text| parse_document(&text));
        match result {
            Ok((value, format)) => {
                let id = self.alloc_id();
                self.view = Some(JsonView::new(id, value));
                self.format = format;
                self.load_error = None;
            }
            Err(e) => {
                self.view = None;
                self.load_error = Some(e);
            }
        }
        self.path = Some(path.to_path_buf());
        self.status = None;
    }

    fn new_file(&mut self) {
        let id = self.alloc_id();
        self.view = Some(JsonView::new(id, Value::Object(serde_json::Map::new())));
        self.format = DocFormat::Json;
        self.path = None;
        self.load_error = None;
        self.status = None;
    }

    fn open_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("JSON i XML", &[JSON_EXTENSIONS, XML_EXTENSIONS].concat())
            .add_filter("JSON", JSON_EXTENSIONS)
            .add_filter("XML", XML_EXTENSIONS)
            .add_filter("Wszystkie pliki", &["*"])
            .pick_file()
        {
            self.open(&path);
        }
    }

    /// Zapisuje plik; zwraca `true` przy powodzeniu.
    fn save(&mut self) -> bool {
        match self.path.clone() {
            Some(path) if self.view.is_some() => self.save_to(&path, self.format),
            _ => self.save_as(),
        }
    }

    fn save_as(&mut self) -> bool {
        if self.view.is_none() {
            return false;
        }
        let ext = self.format.extension();
        let name = self
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("nowy.{ext}"));
        // Filtr bieżącego formatu jako pierwszy (domyślny).
        let mut dialog = rfd::FileDialog::new();
        dialog = match self.format {
            DocFormat::Json => dialog
                .add_filter("JSON", &["json"])
                .add_filter("XML", &["xml"]),
            DocFormat::Xml(_) => dialog
                .add_filter("XML", &["xml"])
                .add_filter("JSON", &["json"]),
        };
        let Some(path) = dialog.set_file_name(name).save_file() else {
            return false;
        };
        // Format wynika z rozszerzenia — tak można np. zapisać XML jako JSON.
        let format = match DocFormat::from_path(&path) {
            Some(DocFormat::Xml(_)) if matches!(self.format, DocFormat::Xml(_)) => self.format,
            Some(f) => f,
            None => self.format,
        };
        self.save_to(&path, format)
    }

    fn save_to(&mut self, path: &Path, format: DocFormat) -> bool {
        if self.readonly {
            self.status = Some(Err("Tryb tylko do odczytu — zapis zablokowany".to_owned()));
            return false;
        }
        let Some(view) = &mut self.view else {
            return false;
        };
        let text = match serialize_document(&view.root, format) {
            Ok(text) => text,
            Err(e) => {
                self.status = Some(Err(format!("Nie można zapisać: {e}")));
                return false;
            }
        };
        match std::fs::write(path, text) {
            Ok(()) => {
                view.dirty = false;
                self.path = Some(path.to_path_buf());
                self.format = format;
                self.status = Some(Ok(format!("Zapisano {}", path.display())));
                true
            }
            Err(e) => {
                self.status = Some(Err(format!("Błąd zapisu: {e}")));
                false
            }
        }
    }

    /// Wykonuje akcję albo — gdy są niezapisane zmiany — pyta o nie.
    fn request(&mut self, ctx: &egui::Context, action: Pending) {
        let needs_confirm = match action {
            Pending::Quit => self.main_dirty() || !self.windows.is_empty(),
            _ => self.main_dirty(),
        };
        if needs_confirm {
            self.pending = Some(action);
        } else {
            self.perform(ctx, action);
        }
    }

    fn perform(&mut self, ctx: &egui::Context, action: Pending) {
        match action {
            Pending::New => self.new_file(),
            Pending::Open => self.open_dialog(),
            Pending::OpenPath(p) => self.open(&p),
            Pending::Quit => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn file_title(&self) -> String {
        match (&self.path, &self.view) {
            (Some(p), _) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "JSON".to_owned()),
            (None, Some(_)) => "Nowy plik".to_owned(),
            (None, None) => String::new(),
        }
    }

    fn update_title(&mut self, ctx: &egui::Context) {
        let name = self.file_title();
        // „◆” wyróżnia okno główne (zamyka aplikację) na pasku zadań i w Alt+Tab.
        let mut title = match (name.is_empty(), self.main_dirty()) {
            (true, _) => format!("{MAIN_MARK} {APP_NAME}"),
            (false, true) => format!("{MAIN_MARK} ● {name} — {APP_NAME}"),
            (false, false) => format!("{MAIN_MARK} {name} — {APP_NAME}"),
        };
        if self.readonly {
            title.push_str(" [tylko do odczytu]");
        }
        if title != self.last_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        use egui::{Key, Modifiers};
        let save_as =
            ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::S));
        let save = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S));
        let new = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::N));
        let open = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O));
        let toggle_readonly = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::R));
        if toggle_readonly {
            self.readonly = !self.readonly;
        }
        if self.readonly {
            if save || save_as || new {
                self.status = Some(Err(
                    "Tryb tylko do odczytu — wyłącz go (Ctrl+R), aby zapisywać i tworzyć pliki"
                        .to_owned(),
                ));
            }
        } else if save_as {
            self.save_as();
        } else if save {
            self.save();
        }
        if new && !self.readonly {
            self.request(ctx, Pending::New);
        }
        if open {
            self.request(ctx, Pending::Open);
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                let writable = !self.readonly;
                if ui
                    .add_enabled(writable, egui::Button::new("📄 Nowy"))
                    .on_hover_text("Ctrl+N")
                    .clicked()
                {
                    self.request(&ctx, Pending::New);
                }
                if ui.button("📂 Otwórz…").on_hover_text("Ctrl+O").clicked() {
                    self.request(&ctx, Pending::Open);
                }
                let has_view = self.view.is_some();
                if ui
                    .add_enabled(has_view && writable, egui::Button::new("💾 Zapisz"))
                    .on_hover_text("Ctrl+S")
                    .clicked()
                {
                    self.save();
                }
                if ui
                    .add_enabled(has_view && writable, egui::Button::new("Zapisz jako…"))
                    .on_hover_text("Ctrl+Shift+S")
                    .clicked()
                {
                    self.save_as();
                }
                if let Some(view) = &mut self.view {
                    ui.separator();
                    view.undo_redo_buttons(ui, self.readonly);
                }
                ui.separator();
                ui.toggle_value(&mut self.readonly, "🔒 Tylko do odczytu")
                    .on_hover_text(
                        "Ctrl+R — blokuje edycję i zapis we wszystkich oknach \
                         (przy starcie: opcja -R)",
                    );
                ui.separator();
                if has_view {
                    ui.strong(self.format.label()).on_hover_text(
                        "Format zapisu. „Zapisz jako…” z innym rozszerzeniem \
                         (.json / .xml) konwertuje plik.",
                    );
                }
                match &self.path {
                    Some(path) => {
                        ui.label(path.display().to_string());
                    }
                    None if has_view => {
                        ui.label("(nowy plik — niezapisany)");
                    }
                    None => {
                        ui.weak("Otwórz plik lub przeciągnij go do okna");
                    }
                }
                if self.main_dirty() {
                    ui.weak("● niezapisane");
                }
                match &self.status {
                    Some(Ok(msg)) => {
                        ui.weak(msg);
                    }
                    Some(Err(msg)) => {
                        ui.colored_label(ui.visuals().error_fg_color, msg);
                    }
                    None => {}
                }
            });
        });
    }

    fn show_pending_modal(&mut self, ctx: &egui::Context) {
        let Some(action) = self.pending.clone() else {
            return;
        };
        let quitting = matches!(action, Pending::Quit);
        let main_dirty = self.main_dirty();
        let can_save = main_dirty && !self.readonly;
        let file_name = self.file_title();
        let open_windows = self.windows.len();
        let dirty_titles: Vec<String> = self
            .windows
            .iter()
            .filter(|w| w.is_dirty())
            .map(|w| w.title.clone())
            .collect();

        enum Choice {
            Save,
            Discard,
            Cancel,
        }
        let mut choice = None;

        let modal = egui::Modal::new(egui::Id::unique("pending-modal")).show(ctx, |ui| {
            ui.set_max_width(520.0);
            let warn = ui.visuals().warn_fg_color;
            if quitting {
                ui.heading("Zamknąć aplikację?");
                ui.add_space(4.0);
                if open_windows > 0 {
                    ui.label(format!(
                        "Zamknięcie okna głównego zamknie też {}.",
                        sub_windows_phrase(open_windows)
                    ));
                }
                if !dirty_titles.is_empty() {
                    ui.add_space(4.0);
                    ui.colored_label(
                        warn,
                        "⚠ Niezapisane zmiany w tych oknach zostaną utracone \
                         (nie zapisano ich do pola źródłowego):",
                    );
                    for title in &dirty_titles {
                        ui.colored_label(warn, format!("    • {title}"));
                    }
                    ui.weak(
                        "Aby je zachować, anuluj, użyj „⤴ Zapisz do źródła” \
                         w każdym z tych okien, a potem zapisz plik.",
                    );
                }
                if main_dirty {
                    ui.add_space(4.0);
                    if self.readonly {
                        ui.colored_label(
                            warn,
                            format!(
                                "⚠ Plik {file_name} ma niezapisane zmiany — w trybie \
                                 tylko do odczytu zostaną utracone."
                            ),
                        );
                    } else {
                        ui.label(format!("Plik {file_name} ma niezapisane zmiany."));
                    }
                }
            } else {
                ui.heading("Niezapisane zmiany");
                ui.add_space(4.0);
                ui.label(format!("Plik {file_name} ma niezapisane zmiany."));
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let anything_lost = main_dirty || (quitting && !dirty_titles.is_empty());
                let save_label = if quitting { "💾 Zapisz plik i zamknij" } else { "💾 Zapisz" };
                let discard_label = match (quitting, anything_lost) {
                    (true, true) => "Zamknij bez zapisywania",
                    (true, false) => "Zamknij",
                    (false, _) => "Odrzuć zmiany",
                };
                if can_save && ui.button(save_label).clicked() {
                    choice = Some(Choice::Save);
                }
                if ui.button(discard_label).clicked() {
                    choice = Some(Choice::Discard);
                }
                if ui.button("Anuluj").clicked() {
                    choice = Some(Choice::Cancel);
                }
            });
        });
        if modal.should_close() && choice.is_none() {
            choice = Some(Choice::Cancel);
        }

        match choice {
            Some(Choice::Save) => {
                self.pending = None;
                if self.save() {
                    self.perform(ctx, action);
                }
            }
            Some(Choice::Discard) => {
                self.pending = None;
                self.perform(ctx, action);
            }
            Some(Choice::Cancel) => self.pending = None,
            None => {}
        }
    }

    fn find_view_mut(&mut self, view_id: u64) -> Option<&mut JsonView> {
        if let Some(view) = self.view.as_mut().filter(|v| v.id == view_id) {
            return Some(view);
        }
        self.windows.iter_mut().find_map(|w| match &mut w.content {
            WindowContent::Json(v) if v.id == view_id => Some(v),
            _ => None,
        })
    }

    fn apply_write_back(&mut self, target: Target, value: Value) -> Result<(), String> {
        const GONE: &str = "Źródło już nie istnieje (okno zamknięte lub plik zmieniony).";
        match target {
            Target::Field { view, pointer } => {
                let view = self.find_view_mut(view).ok_or(GONE)?;
                view.apply(Edit::Set { pointer, value }).map(|_| ())
            }
            Target::TextWindow(id) => {
                let doc = self
                    .windows
                    .iter_mut()
                    .find_map(|w| match &mut w.content {
                        WindowContent::Text(doc) if w.id == id => Some(doc),
                        _ => None,
                    })
                    .ok_or(GONE)?;
                doc.text = match value {
                    Value::String(s) => s,
                    other => pretty(&other),
                };
                doc.dirty = true;
                Ok(())
            }
        }
    }

    fn show_sub_windows(&mut self, ctx: &egui::Context, requests: &mut Requests) {
        let readonly = self.readonly;
        for win in &mut self.windows {
            let viewport_id = egui::ViewportId::from_hash_of(("subwindow", win.id));
            let marker = if win.is_dirty() { "● " } else { "" };
            let suffix = if readonly { " [tylko do odczytu]" } else { "" };
            let (origin, field) = split_window_title(&win.title);
            let builder = egui::ViewportBuilder::default()
                .with_title(format!(
                    "{SUB_MARK} {marker}{field} (z: {origin}) — {APP_NAME}{suffix}"
                ))
                .with_inner_size([850.0, 550.0]);
            ctx.show_viewport_immediate(viewport_id, builder, |ui, _class| {
                show_sub_window(ui, win, readonly, requests);
            });
        }
    }

    fn process_requests(&mut self, requests: Requests) {
        for req in requests.open {
            let id = self.alloc_id();
            let content = match req.content {
                WindowContent::Json(mut view) => {
                    view.id = id;
                    WindowContent::Json(view)
                }
                text => text,
            };
            self.windows.push(SubWindow {
                id,
                title: req.title,
                content,
                source: req.source,
                open: true,
                error: None,
                confirm_close: false,
            });
        }

        // W trybie tylko do odczytu nic nie trafia do źródeł.
        let write_backs = if self.readonly { Vec::new() } else { requests.write_back };
        for wb in write_backs {
            let result = self.apply_write_back(wb.target, wb.value);
            if let Some(win) = self.windows.iter_mut().find(|w| w.id == wb.from) {
                match result {
                    Ok(()) => {
                        win.set_clean();
                        win.error = None;
                        if wb.close {
                            win.open = false;
                        }
                    }
                    Err(e) => win.error = Some(e),
                }
            }
        }

        self.windows.retain(|w| w.open);
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // Zamykanie okna głównego: pytamy, gdy są niezapisane zmiany
        // albo otwarte okna podrzędne (zostaną zamknięte razem z nim).
        if ctx.input(|i| i.viewport().close_requested())
            && !self.allow_close
            && (self.main_dirty() || !self.windows.is_empty())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.pending = Some(Pending::Quit);
        }

        // Upuszczony plik
        let dropped = ctx.input(|i| {
            i.raw
                .dropped_files
                .first()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
        });
        if let Some(path) = dropped {
            self.request(&ctx, Pending::OpenPath(path));
        }

        self.handle_shortcuts(&ctx);
        self.update_title(&ctx);
        self.toolbar(ui);

        let mut requests = Requests::default();
        let title = self.file_title();

        match &mut self.view {
            Some(view) => view.show(ui, &title, self.readonly, &mut requests),
            None => {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.centered_and_justified(|ui| match &self.load_error {
                        Some(err) => ui.colored_label(ui.visuals().error_fg_color, err),
                        None => ui.weak("Brak otwartego pliku — utwórz nowy (Ctrl+N) lub otwórz istniejący (Ctrl+O)"),
                    });
                });
            }
        }

        self.show_sub_windows(&ctx, &mut requests);
        self.process_requests(requests);
        self.show_pending_modal(&ctx);
    }
}

// ===========================================================================
// Okna podrzędne

/// Rzeczy, o które widoki proszą aplikację w trakcie klatki.
#[derive(Default)]
struct Requests {
    open: Vec<OpenRequest>,
    write_back: Vec<WriteBack>,
}

/// Prośba o otwarcie wartości w nowym oknie.
struct OpenRequest {
    title: String,
    content: WindowContent,
    source: Source,
}

/// Prośba o zapisanie zawartości okna do jego źródła.
struct WriteBack {
    from: u64,
    target: Target,
    value: Value,
    close: bool,
}

/// Skąd pochodzi zawartość okna i jak ją zapisać z powrotem.
struct Source {
    target: Target,
    encoding: Encoding,
}

#[derive(Clone)]
enum Target {
    /// Pole w widoku JSON (głównym albo innego okna).
    Field { view: u64, pointer: String },
    /// Cała zawartość okna tekstowego.
    TextWindow(u64),
}

#[derive(Clone, Copy)]
enum Encoding {
    /// Wartość JSON wstawiana bezpośrednio (okno tekstowe: tekst jest parsowany).
    Value,
    /// JSON zapisywany jako tekst w jednej linii.
    StringCompact,
    /// JSON zapisywany jako tekst sformatowany.
    StringPretty,
    /// Zwykły tekst.
    StringRaw,
    /// XML zapisywany jako tekst (w stylu oryginału).
    StringXml(xml::XmlStyle),
}

impl Encoding {
    fn for_json_text(s: &str) -> Self {
        if s.contains('\n') {
            Encoding::StringPretty
        } else {
            Encoding::StringCompact
        }
    }
}

enum WindowContent {
    Text(TextDoc),
    Json(JsonView),
}

struct TextDoc {
    text: String,
    dirty: bool,
}

impl TextDoc {
    fn new(text: String) -> Self {
        Self { text, dirty: false }
    }
}

struct SubWindow {
    id: u64,
    title: String,
    content: WindowContent,
    source: Source,
    open: bool,
    error: Option<String>,
    confirm_close: bool,
}

impl SubWindow {
    fn is_dirty(&self) -> bool {
        match &self.content {
            WindowContent::Json(v) => v.dirty,
            WindowContent::Text(t) => t.dirty,
        }
    }

    fn set_clean(&mut self) {
        match &mut self.content {
            WindowContent::Json(v) => v.dirty = false,
            WindowContent::Text(t) => t.dirty = false,
        }
    }

    /// Wartość do wpisania w źródło.
    fn write_back_value(&self) -> Result<Value, String> {
        match (&self.content, self.source.encoding) {
            (WindowContent::Json(v), Encoding::Value) => Ok(v.root.clone()),
            (WindowContent::Json(v), Encoding::StringPretty) => Ok(Value::String(pretty(&v.root))),
            (WindowContent::Json(v), Encoding::StringXml(style)) => {
                xml::to_string(&v.root, style).map(Value::String)
            }
            (WindowContent::Json(v), _) => Ok(Value::String(v.root.to_string())),
            (WindowContent::Text(t), Encoding::Value) => serde_json::from_str(&t.text)
                .map_err(|e| format!("Tekst nie jest poprawnym JSON-em: {e}")),
            (WindowContent::Text(t), _) => Ok(Value::String(t.text.clone())),
        }
    }

    fn push_write_back(&mut self, requests: &mut Requests, close: bool) {
        match self.write_back_value() {
            Ok(value) => requests.write_back.push(WriteBack {
                from: self.id,
                target: self.source.target.clone(),
                value,
                close,
            }),
            Err(e) => self.error = Some(e),
        }
    }
}

fn show_sub_window(
    ui: &mut egui::Ui,
    win: &mut SubWindow,
    readonly: bool,
    requests: &mut Requests,
) {
    let ctx = ui.ctx().clone();
    let dirty = win.is_dirty();

    if ctx.input(|i| i.viewport().close_requested()) {
        if dirty {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            win.confirm_close = true;
        } else {
            win.open = false;
        }
    }

    let save_shortcut =
        ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S));
    let mut save = save_shortcut && dirty && !readonly;
    let mut open_text_as_json = false;

    // Wyróżniony pasek: to okno podrzędne, skąd pochodzi, i że nie zamyka aplikacji.
    let accent = ui.visuals().selection.bg_fill;
    egui::Panel::top(("sub-info", win.id))
        .frame(
            egui::Frame::new()
                .fill(accent.gamma_multiply(0.35))
                .inner_margin(egui::Margin::symmetric(8, 4)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("{SUB_MARK} Okno podrzędne")).strong());
                ui.label(format!("· źródło: {}", win.title));
                ui.weak("· zamknięcie nie zamyka aplikacji");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .button(format!("{MAIN_MARK} Pokaż okno główne"))
                        .clicked()
                    {
                        ctx.send_viewport_cmd_to(
                            egui::ViewportId::ROOT,
                            egui::ViewportCommand::Focus,
                        );
                    }
                });
            });
        });

    egui::Panel::top(("sub-toolbar", win.id)).show(ui, |ui| {
        ui.horizontal(|ui| {
            if readonly {
                ui.label("🔒 Tylko do odczytu");
            } else {
                save |= ui
                    .add_enabled(dirty, egui::Button::new("⤴ Zapisz do źródła"))
                    .on_hover_text("Ctrl+S — wpisuje zmiany do pola, z którego otwarto to okno")
                    .clicked();
            }
            ui.separator();
            match &mut win.content {
                WindowContent::Json(view) => view.undo_redo_buttons(ui, readonly),
                WindowContent::Text(doc) => {
                    let kind = embedded_label(&doc.text);
                    open_text_as_json =
                        ui.button(format!("🗂 Otwórz jako {kind}")).clicked();
                    if ui
                        .add_enabled(!readonly, egui::Button::new(format!("✨ Sformatuj {kind}")))
                        .clicked()
                    {
                        match reformat(&doc.text) {
                            Ok(text) => {
                                doc.text = text;
                                doc.dirty = true;
                                win.error = None;
                            }
                            Err(e) => win.error = Some(e),
                        }
                    }
                    if ui.button("📋 Kopiuj").clicked() {
                        ui.ctx().copy_text(doc.text.clone());
                    }
                    ui.weak(format!("{} znaków", doc.text.chars().count()));
                }
            }
            if dirty {
                ui.weak("● niezapisane");
            }
            if let Some(err) = &win.error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }
        });
    });

    match &mut win.content {
        WindowContent::Json(view) => view.show(ui, &win.title, readonly, requests),
        WindowContent::Text(doc) => {
            egui::CentralPanel::default().show(ui, |ui| {
                egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                    if readonly {
                        // `&mut &str` — tekst można zaznaczać i kopiować, ale nie zmieniać.
                        ui.add(
                            egui::TextEdit::multiline(&mut doc.text.as_str())
                                .code_editor()
                                .desired_width(f32::INFINITY),
                        );
                    } else if ui
                        .add(
                            egui::TextEdit::multiline(&mut doc.text)
                                .code_editor()
                                .desired_width(f32::INFINITY),
                        )
                        .changed()
                    {
                        doc.dirty = true;
                    }
                });
            });
        }
    }

    if open_text_as_json && let WindowContent::Text(doc) = &win.content {
        match parse_embedded(&doc.text) {
            Ok((value, encoding)) => {
                requests.open.push(OpenRequest {
                    title: win.title.clone(),
                    content: WindowContent::Json(JsonView::new(0, value)),
                    source: Source {
                        target: Target::TextWindow(win.id),
                        encoding,
                    },
                });
                win.error = None;
            }
            Err(e) => win.error = Some(e),
        }
    }

    if save {
        win.push_write_back(requests, false);
    }

    if win.confirm_close {
        let modal = egui::Modal::new(egui::Id::unique(("close-modal", win.id))).show(&ctx, |ui| {
            ui.heading("Niezapisane zmiany");
            ui.label("Zmiany w tym oknie nie zostały zapisane do pola źródłowego.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if !readonly && ui.button("⤴ Zapisz do źródła i zamknij").clicked() {
                    win.confirm_close = false;
                    win.push_write_back(requests, true);
                }
                if ui.button("Odrzuć zmiany").clicked() {
                    win.open = false;
                }
                if ui.button("Anuluj").clicked() {
                    win.confirm_close = false;
                }
            });
        });
        if modal.should_close() {
            win.confirm_close = false;
        }
    }
}

// ===========================================================================
// Model edycji

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Object,
    Array,
    String,
    Number,
    Bool,
    Null,
}

impl Kind {
    const ALL: [Kind; 6] = [
        Kind::String,
        Kind::Number,
        Kind::Bool,
        Kind::Null,
        Kind::Object,
        Kind::Array,
    ];

    fn of(v: &Value) -> Self {
        match v {
            Value::Null => Kind::Null,
            Value::Bool(_) => Kind::Bool,
            Value::Number(_) => Kind::Number,
            Value::String(_) => Kind::String,
            Value::Array(_) => Kind::Array,
            Value::Object(_) => Kind::Object,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Kind::Null => "null",
            Kind::Bool => "bool",
            Kind::Number => "liczba",
            Kind::String => "tekst",
            Kind::Array => "tablica",
            Kind::Object => "obiekt",
        }
    }

    fn default_value(self) -> Value {
        match self {
            Kind::Null => Value::Null,
            Kind::Bool => Value::Bool(false),
            Kind::Number => Value::from(0),
            Kind::String => Value::String(String::new()),
            Kind::Array => Value::Array(Vec::new()),
            Kind::Object => Value::Object(serde_json::Map::new()),
        }
    }

    /// Konwersja wartości na inny typ — z zachowaniem treści, gdzie to ma sens.
    /// Tekst zawierający JSON zamieniany na obiekt/tablicę jest dekodowany,
    /// a obiekt/tablica zamieniane na tekst — kodowane.
    fn convert(self, v: &Value) -> Value {
        match (self, v) {
            (Kind::String, Value::String(s)) => Value::String(s.clone()),
            (Kind::String, Value::Null) => Value::String(String::new()),
            (Kind::String, other) => Value::String(other.to_string()),
            (Kind::Number, Value::String(s)) => serde_json::from_str::<Value>(s.trim())
                .ok()
                .filter(Value::is_number)
                .unwrap_or_else(|| Value::from(0)),
            (Kind::Number, Value::Bool(b)) => Value::from(*b as i32),
            (Kind::Bool, Value::String(s)) => Value::Bool(s.trim() == "true"),
            (Kind::Bool, Value::Number(n)) => Value::Bool(n.as_f64() != Some(0.0)),
            (Kind::Object, Value::String(s)) => serde_json::from_str::<Value>(s)
                .ok()
                .filter(Value::is_object)
                .unwrap_or_else(|| self.default_value()),
            (Kind::Array, Value::String(s)) => serde_json::from_str::<Value>(s)
                .ok()
                .filter(Value::is_array)
                .unwrap_or_else(|| self.default_value()),
            (kind, _) => kind.default_value(),
        }
    }
}

enum Edit {
    Set {
        pointer: String,
        value: Value,
    },
    Delete {
        pointer: String,
    },
    Rename {
        pointer: String,
        new_key: String,
    },
    Add {
        parent: String,
        /// `None` dla tablic.
        key: Option<String>,
        value: Value,
        /// Po dodaniu od razu rozpocznij edycję wartości.
        edit_after: bool,
    },
    Move {
        pointer: String,
        up: bool,
    },
}

/// Stosuje zmianę; zwraca wskaźnik nowo powstałego elementu (jeśli dotyczy).
fn apply_edit(root: &mut Value, edit: Edit) -> Result<Option<String>, String> {
    const NOT_FOUND: &str = "Nie znaleziono elementu";
    match edit {
        Edit::Set { pointer, value } => {
            *root.pointer_mut(&pointer).ok_or(NOT_FOUND)? = value;
            Ok(None)
        }
        Edit::Delete { pointer } => {
            let (parent, key) = split_pointer(&pointer).ok_or("Nie można usunąć korzenia")?;
            match root.pointer_mut(parent) {
                Some(Value::Object(m)) => {
                    m.shift_remove(&key).ok_or(NOT_FOUND)?;
                }
                Some(Value::Array(a)) => {
                    let i = array_index(&key, a.len())?;
                    a.remove(i);
                }
                _ => return Err(NOT_FOUND.into()),
            }
            Ok(None)
        }
        Edit::Rename { pointer, new_key } => {
            let (parent, old_key) = split_pointer(&pointer).ok_or(NOT_FOUND)?;
            let Some(Value::Object(m)) = root.pointer_mut(parent) else {
                return Err("Tylko pola obiektu mają nazwy".into());
            };
            if new_key != old_key && m.contains_key(&new_key) {
                return Err(format!("Pole „{new_key}” już istnieje"));
            }
            // Przebudowa mapy — zachowuje kolejność pól.
            *m = std::mem::take(m)
                .into_iter()
                .map(|(k, v)| if k == old_key { (new_key.clone(), v) } else { (k, v) })
                .collect();
            Ok(Some(format!("{parent}/{}", escape_pointer(&new_key))))
        }
        Edit::Add {
            parent, key, value, ..
        } => match (root.pointer_mut(&parent), key) {
            (Some(Value::Object(m)), Some(key)) => {
                if m.contains_key(&key) {
                    return Err(format!("Pole „{key}” już istnieje"));
                }
                let ptr = format!("{parent}/{}", escape_pointer(&key));
                m.insert(key, value);
                Ok(Some(ptr))
            }
            (Some(Value::Array(a)), _) => {
                a.push(value);
                Ok(Some(format!("{parent}/{}", a.len() - 1)))
            }
            _ => Err(NOT_FOUND.into()),
        },
        Edit::Move { pointer, up } => {
            let (parent, key) = split_pointer(&pointer).ok_or(NOT_FOUND)?;
            match root.pointer_mut(parent) {
                Some(Value::Array(a)) => {
                    let i = array_index(&key, a.len())?;
                    let j = neighbour(i, up, a.len()).ok_or("Nie można przesunąć dalej")?;
                    a.swap(i, j);
                    Ok(Some(format!("{parent}/{j}")))
                }
                Some(Value::Object(m)) => {
                    let mut entries: Vec<_> = std::mem::take(m).into_iter().collect();
                    let i = entries.iter().position(|(k, _)| *k == key);
                    let moved = i.and_then(|i| Some((i, neighbour(i, up, entries.len())?)));
                    if let Some((i, j)) = moved {
                        entries.swap(i, j);
                    }
                    *m = entries.into_iter().collect();
                    moved.map(|_| None).ok_or_else(|| "Nie można przesunąć dalej".into())
                }
                _ => Err(NOT_FOUND.into()),
            }
        }
    }
}

fn neighbour(i: usize, up: bool, len: usize) -> Option<usize> {
    if up {
        i.checked_sub(1)
    } else {
        (i + 1 < len).then_some(i + 1)
    }
}

fn array_index(key: &str, len: usize) -> Result<usize, String> {
    key.parse::<usize>()
        .ok()
        .filter(|&i| i < len)
        .ok_or_else(|| "Niepoprawny indeks".to_owned())
}

// ===========================================================================
// Widok JSON: drzewo + tabela pól

struct JsonView {
    /// Unikalny identyfikator — rozdziela stan drzewa między oknami.
    id: u64,
    root: Value,
    /// JSON Pointer (RFC 6901) zaznaczonego węzła; "" = korzeń.
    selected: String,
    dirty: bool,
    undo: Vec<Value>,
    redo: Vec<Value>,
    inline: Option<InlineEdit>,
    new_field: NewField,
    error: Option<String>,
    /// Licznik zmian dokumentu — wyniki wyszukiwania odświeżają się po edycji.
    generation: u64,
    search: SearchState,
    /// Pole tabeli wskazane przez wynik wyszukiwania.
    highlight: Option<String>,
    scroll_to_highlight: bool,
}

struct SearchState {
    mode: search::Mode,
    query: String,
    /// Wyniki ostatniego wyszukiwania (wskaźniki) albo błąd wyrażenia.
    results: Option<Result<Vec<String>, String>>,
    /// Zapytanie i tryb, dla których policzono `results`.
    last: Option<(search::Mode, String)>,
    /// Wersja dokumentu, dla której policzono `results`.
    generation: u64,
    current: Option<usize>,
}

/// Edycja „w miejscu” nazwy albo wartości pola.
struct InlineEdit {
    pointer: String,
    field: EditField,
    buffer: String,
    error: Option<String>,
    focused: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditField {
    Key,
    Value,
}

/// Stan wiersza „dodaj pole” pod tabelą.
struct NewField {
    key: String,
    kind: Kind,
}

/// Niezmienny kontekst rysowania jednego widoku.
struct Ctx<'a> {
    view_id: u64,
    title: &'a str,
    root: &'a Value,
    /// Pole wskazane przez wynik wyszukiwania i czy przewinąć do niego.
    highlight: Option<&'a str>,
    scroll_to_highlight: bool,
}

/// Zmiany zebrane podczas rysowania — stosowane po zakończeniu klatki.
struct Out<'a> {
    /// Tryb tylko do odczytu — żadne zmiany nie są zbierane.
    readonly: bool,
    requests: &'a mut Requests,
    edits: Vec<Edit>,
    new_selection: Option<String>,
    start_inline: Option<(String, EditField)>,
}

impl JsonView {
    fn new(id: u64, root: Value) -> Self {
        Self {
            id,
            root,
            selected: String::new(),
            dirty: false,
            undo: Vec::new(),
            redo: Vec::new(),
            inline: None,
            new_field: NewField {
                key: String::new(),
                kind: Kind::String,
            },
            error: None,
            generation: 0,
            search: SearchState {
                mode: search::Mode::Text,
                query: String::new(),
                results: None,
                last: None,
                generation: 0,
                current: None,
            },
            highlight: None,
            scroll_to_highlight: false,
        }
    }

    fn apply(&mut self, edit: Edit) -> Result<Option<String>, String> {
        let snapshot = self.root.clone();
        let result = apply_edit(&mut self.root, edit)?;
        self.undo.push(snapshot);
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.dirty = true;
        self.generation += 1;
        self.fix_selection();
        Ok(result)
    }

    fn undo(&mut self) {
        if let Some(prev) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.root, prev));
            self.after_history_change();
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.root, next));
            self.after_history_change();
        }
    }

    fn after_history_change(&mut self) {
        self.dirty = true;
        self.generation += 1;
        self.inline = None;
        self.error = None;
        self.fix_selection();
    }

    fn undo_redo_buttons(&mut self, ui: &mut egui::Ui, readonly: bool) {
        if ui
            .add_enabled(!readonly && !self.undo.is_empty(), egui::Button::new("↶ Cofnij"))
            .on_hover_text("Ctrl+Z")
            .clicked()
        {
            self.undo();
        }
        if ui
            .add_enabled(!readonly && !self.redo.is_empty(), egui::Button::new("↷ Ponów"))
            .on_hover_text("Ctrl+Y / Ctrl+Shift+Z")
            .clicked()
        {
            self.redo();
        }
    }

    /// Gdy zaznaczona ścieżka przestała istnieć — przejdź do najbliższego przodka.
    fn fix_selection(&mut self) {
        while self.root.pointer(&self.selected).is_none() {
            match self.selected.rfind('/') {
                Some(i) => self.selected.truncate(i),
                None => self.selected.clear(),
            }
        }
    }

    fn select(&mut self, ctx: &egui::Context, pointer: String) {
        // Rozwiń w drzewie wszystkich przodków nowo zaznaczonego węzła.
        let mut prefix = String::new();
        for seg in pointer.split('/').skip(1) {
            let id = node_id(self.id, &prefix);
            let mut state =
                egui::collapsing_header::CollapsingState::load_with_default_open(ctx, id, false);
            state.set_open(true);
            state.store(ctx);
            prefix.push('/');
            prefix.push_str(seg);
        }
        self.inline = None;
        self.highlight = None;
        self.selected = pointer;
    }

    // ---- Wyszukiwanie

    fn search_field_id(&self) -> egui::Id {
        egui::Id::unique(("search-field", self.id))
    }

    fn run_search(&mut self) {
        let s = &mut self.search;
        s.results = Some(search::search(&self.root, s.mode, &s.query));
        s.last = Some((s.mode, s.query.trim().to_owned()));
        s.generation = self.generation;
        s.current = None;
    }

    fn clear_search(&mut self) {
        self.search.results = None;
        self.search.last = None;
        self.search.current = None;
        self.highlight = None;
    }

    fn hits(&self) -> &[String] {
        match &self.search.results {
            Some(Ok(hits)) => hits,
            _ => &[],
        }
    }

    /// Przechodzi do wyniku: zaznacza węzeł (kontener) albo jego rodzica
    /// i podświetla pole (wartość prosta).
    fn go_to_hit(&mut self, ctx: &egui::Context, index: usize) {
        let Some(pointer) = self.hits().get(index).cloned() else {
            return;
        };
        self.search.current = Some(index);
        let is_container = self.root.pointer(&pointer).is_some_and(is_container);
        match split_pointer(&pointer) {
            Some((parent, _)) if !is_container => {
                self.select(ctx, parent.to_owned());
                self.highlight = Some(pointer);
                self.scroll_to_highlight = true;
            }
            _ => self.select(ctx, pointer),
        }
    }

    fn step_hit(&mut self, ctx: &egui::Context, forward: bool) {
        let n = self.hits().len();
        if n == 0 {
            return;
        }
        let next = match (self.search.current, forward) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
        };
        self.go_to_hit(ctx, next);
    }

    fn search_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            let before = self.search.mode;
            egui::ComboBox::from_id_salt(("search-mode", self.id))
                .selected_text(self.search.mode.label())
                .width(90.0)
                .show_ui(ui, |ui| {
                    for mode in search::Mode::ALL {
                        ui.selectable_value(&mut self.search.mode, mode, mode.label());
                    }
                });
            if self.search.mode != before {
                self.clear_search();
            }

            let field_id = self.search_field_id();
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.search.query)
                    .id(field_id)
                    .hint_text(self.search.mode.hint())
                    .font(egui::TextStyle::Monospace)
                    .desired_width((ui.available_width() - 260.0).max(150.0)),
            );
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let clicked = ui.button("🔍 Szukaj").on_hover_text("Enter").clicked();
            if enter || clicked {
                let same = self.search.last.as_ref()
                    == Some(&(self.search.mode, self.search.query.trim().to_owned()));
                if same && !self.hits().is_empty() {
                    // Ponowny Enter — następny wynik.
                    self.step_hit(&ctx, true);
                } else {
                    self.run_search();
                    self.step_hit(&ctx, true);
                }
                if enter {
                    resp.request_focus();
                }
            }

            let n = self.hits().len();
            if ui
                .add_enabled(n > 0, egui::Button::new("⬆"))
                .on_hover_text("Poprzedni (Shift+F3)")
                .clicked()
            {
                self.step_hit(&ctx, false);
            }
            if ui
                .add_enabled(n > 0, egui::Button::new("⬇"))
                .on_hover_text("Następny (F3)")
                .clicked()
            {
                self.step_hit(&ctx, true);
            }
            match &self.search.results {
                Some(Ok(hits)) if hits.is_empty() => {
                    ui.weak("brak wyników");
                }
                Some(Ok(hits)) => {
                    let cur = self.search.current.map_or("–".to_owned(), |i| (i + 1).to_string());
                    ui.label(format!("{cur} / {}", hits.len()));
                }
                Some(Err(e)) => {
                    ui.colored_label(ui.visuals().error_fg_color, "błąd")
                        .on_hover_text(e.as_str());
                }
                None => {}
            }
            if self.search.results.is_some() && ui.button("✖").on_hover_text("Wyczyść").clicked() {
                self.clear_search();
            }
        });
        if let Some(Err(e)) = &self.search.results {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
    }

    fn search_results(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let row_height = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
        let mut clicked = None;
        let hits = self.hits();
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show_rows(ui, row_height, hits.len(), |ui, range| {
                for i in range {
                    let ptr = &hits[i];
                    let preview = self.root.pointer(ptr).map(preview).unwrap_or_default();
                    let text = egui::RichText::new(format!(
                        "{}   {}",
                        path_label(ptr),
                        preview
                    ))
                    .monospace();
                    if ui
                        .selectable_label(self.search.current == Some(i), text)
                        .clicked()
                    {
                        clicked = Some(i);
                    }
                }
            });
        if let Some(i) = clicked {
            self.go_to_hit(&ctx, i);
        }
    }

    fn begin_inline(&mut self, pointer: String, field: EditField) {
        let buffer = match field {
            EditField::Key => match split_pointer(&pointer) {
                Some((_, key)) => key,
                None => return,
            },
            EditField::Value => match self.root.pointer(&pointer) {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Number(n)) => n.to_string(),
                _ => return,
            },
        };
        self.inline = Some(InlineEdit {
            pointer,
            field,
            buffer,
            error: None,
            focused: false,
        });
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        use egui::{Key, Modifiers};
        // Gdy aktywne jest pole tekstowe, Ctrl+Z należy do niego.
        if ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        let redo = ctx.input_mut(|i| {
            i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z)
                || i.consume_key(Modifiers::COMMAND, Key::Y)
        });
        let undo = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Z));
        if redo {
            self.redo();
        } else if undo {
            self.undo();
        }
    }

    /// `title` — nazwa źródła (plik / okno nadrzędne), używana w tytułach nowych okien.
    fn show(&mut self, ui: &mut egui::Ui, title: &str, readonly: bool, requests: &mut Requests) {
        if readonly {
            // Przełączenie w trakcie edycji przerywa ją bez zapisu.
            self.inline = None;
        } else {
            self.handle_shortcuts(ui.ctx());
        }
        self.fix_selection();

        // Wyszukiwanie (działa też w trybie tylko do odczytu).
        let egui_ctx = ui.ctx().clone();
        if egui_ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
            egui_ctx.memory_mut(|m| m.request_focus(self.search_field_id()));
        }
        if !self.hits().is_empty() {
            let (prev, next) = egui_ctx.input_mut(|i| {
                (
                    i.consume_key(egui::Modifiers::SHIFT, egui::Key::F3),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::F3),
                )
            });
            if prev || next {
                self.step_hit(&egui_ctx, next);
            }
        }
        // Dokument zmienił się od ostatniego wyszukiwania — odśwież wyniki.
        if self.search.results.is_some() && self.search.generation != self.generation {
            let current = self.search.current;
            self.run_search();
            let n = self.hits().len();
            self.search.current = current.filter(|&i| i < n);
        }

        egui::Panel::top(("search", self.id)).show(ui, |ui| self.search_bar(ui));
        if !self.hits().is_empty() {
            egui::Panel::bottom(("search-results", self.id))
                .resizable(true)
                .default_size(160.0)
                .show(ui, |ui| self.search_results(ui));
        }

        let mut out = Out {
            readonly,
            requests,
            edits: Vec::new(),
            new_selection: None,
            start_inline: None,
        };

        {
            let ctx = Ctx {
                view_id: self.id,
                title,
                root: &self.root,
                highlight: self.highlight.as_deref(),
                scroll_to_highlight: self.scroll_to_highlight,
            };
            let selected = self.selected.as_str();

            egui::Panel::left(("tree", self.id))
                .resizable(true)
                .default_size(300.0)
                .show(ui, |ui| {
                    egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                        tree_node(ui, &ctx, "(korzeń)", ctx.root, "", selected, &mut out);
                    });
                });

            egui::CentralPanel::default().show(ui, |ui| {
                if let Some(err) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                }
                breadcrumbs(ui, selected, &mut out.new_selection);
                ui.separator();
                let node = ctx.root.pointer(selected).unwrap_or(ctx.root);
                fields_table(
                    ui,
                    &ctx,
                    node,
                    selected,
                    &mut self.inline,
                    &mut self.new_field,
                    &mut out,
                );
            });
        }

        let Out {
            edits,
            new_selection,
            start_inline,
            ..
        } = out;
        self.scroll_to_highlight = false;

        if let Some(sel) = new_selection {
            self.select(ui.ctx(), sel);
        }
        if readonly {
            // Druga linia obrony: w trybie tylko do odczytu nic nie modyfikuje dokumentu.
            return;
        }
        for edit in edits {
            let edit_after = matches!(edit, Edit::Add { edit_after: true, .. });
            match self.apply(edit) {
                Ok(new_ptr) => {
                    self.error = None;
                    if edit_after && let Some(ptr) = new_ptr {
                        self.begin_inline(ptr, EditField::Value);
                    }
                }
                Err(e) => self.error = Some(e),
            }
        }
        if let Some((ptr, field)) = start_inline {
            self.begin_inline(ptr, field);
        }
    }
}

fn node_id(view_id: u64, pointer: &str) -> egui::Id {
    egui::Id::unique(("node", view_id, pointer))
}

fn tree_node(
    ui: &mut egui::Ui,
    ctx: &Ctx,
    label: &str,
    value: &Value,
    pointer: &str,
    selected: &str,
    out: &mut Out,
) {
    let kids: Vec<_> = children(value, pointer)
        .into_iter()
        .filter(|(_, _, v)| is_container(v))
        .collect();
    let is_selected = pointer == selected;
    let text = format!("{label}  {}", summary(value));

    let header = |ui: &mut egui::Ui| {
        let resp = ui.selectable_label(is_selected, text);
        if resp.clicked() {
            out.new_selection = Some(pointer.to_owned());
        }
        resp.context_menu(|ui| value_context_menu(ui, ctx, pointer, value, out));
    };

    if kids.is_empty() {
        ui.horizontal(|ui| {
            ui.add_space(ui.spacing().indent);
            header(ui);
        });
        return;
    }

    egui::collapsing_header::CollapsingState::load_with_default_open(
        ui.ctx(),
        node_id(ctx.view_id, pointer),
        pointer.is_empty(),
    )
    .show_header(ui, header)
    .body(|ui| {
        for (label, ptr, v) in kids {
            tree_node(ui, ctx, &label, v, &ptr, selected, out);
        }
    });
}

fn breadcrumbs(ui: &mut egui::Ui, pointer: &str, new_selection: &mut Option<String>) {
    ui.horizontal_wrapped(|ui| {
        if ui.link("(korzeń)").clicked() {
            *new_selection = Some(String::new());
        }
        let mut acc = String::new();
        for seg in pointer.split('/').skip(1) {
            acc.push('/');
            acc.push_str(seg);
            ui.label("›");
            if ui.link(unescape_pointer(seg)).clicked() {
                *new_selection = Some(acc.clone());
            }
        }
    });
}

fn fields_table(
    ui: &mut egui::Ui,
    ctx: &Ctx,
    node: &Value,
    pointer: &str,
    inline: &mut Option<InlineEdit>,
    new_field: &mut NewField,
    out: &mut Out,
) {
    if !is_container(node) {
        // Korzeń może być wartością prostą.
        ui.horizontal(|ui| {
            ui.weak(type_name(node));
            value_cell(ui, pointer, node, inline, out)
                .context_menu(|ui| value_context_menu(ui, ctx, pointer, node, out));
        });
        return;
    }

    let rows = children(node, pointer);

    egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
        if rows.is_empty() {
            ui.weak("(pusty)");
        } else {
            egui::Grid::new(("fields", ctx.view_id, pointer))
                .striped(true)
                .num_columns(3)
                .spacing([16.0, 6.0])
                .show(ui, |ui| {
                    ui.strong("Pole");
                    ui.strong("Typ");
                    // Rozciągnięcie nagłówka ostatniej kolumny na całą wolną
                    // szerokość — kolumna (i paski wierszy) sięga do prawej krawędzi,
                    // niezależnie od długości wartości.
                    ui.horizontal(|ui| {
                        ui.set_min_width(ui.available_width());
                        ui.strong("Wartość");
                    });
                    ui.end_row();

                    for (key, ptr, v) in rows {
                        let key_resp = key_cell(ui, &key, &ptr, node, inline, out);
                        ui.weak(type_name(v));
                        let value_resp = value_cell(ui, &ptr, v, inline, out);
                        let row = key_resp.union(value_resp);
                        if ctx.highlight == Some(ptr.as_str()) {
                            // Wynik wyszukiwania — ramka wokół wiersza.
                            let rect = row.rect.expand(3.0);
                            let stroke = ui.visuals().selection.stroke;
                            ui.painter().rect_stroke(
                                rect,
                                3.0,
                                egui::Stroke::new(2.0, stroke.color),
                                egui::StrokeKind::Outside,
                            );
                            if ctx.scroll_to_highlight {
                                row.scroll_to_me(Some(egui::Align::Center));
                            }
                        }
                        // To samo menu pod prawym przyciskiem na nazwie i na wartości.
                        row.context_menu(|ui| value_context_menu(ui, ctx, &ptr, v, out));
                        ui.end_row();
                    }
                });
        }
        ui.add_space(8.0);
        ui.separator();
        if out.readonly {
            ui.weak("🔒 Tryb tylko do odczytu. Prawy przycisk — otwieranie w oknie i kopiowanie.");
        } else {
            add_field_row(ui, ctx, pointer, node, new_field, out);
            ui.add_space(4.0);
            ui.weak("Dwuklik na nazwie lub wartości — edycja. Prawy przycisk — więcej opcji.");
        }
    });
}

enum InlineResult {
    Pending,
    Commit,
    Cancel,
}

fn inline_editor(ui: &mut egui::Ui, ed: &mut InlineEdit) -> (egui::Response, InlineResult) {
    let resp = ui
        .vertical(|ui| {
            let width = ui.available_width().clamp(160.0, 600.0);
            let editor = if ed.buffer.contains('\n') {
                egui::TextEdit::multiline(&mut ed.buffer).desired_rows(4)
            } else {
                egui::TextEdit::singleline(&mut ed.buffer)
            };
            let resp = ui.add(
                editor
                    .font(egui::TextStyle::Monospace)
                    .desired_width(width),
            );
            if let Some(err) = &ed.error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }
            resp
        })
        .inner;

    if !ed.focused {
        resp.request_focus();
        ed.focused = true;
    }
    let result = if resp.lost_focus() {
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            InlineResult::Cancel
        } else {
            InlineResult::Commit
        }
    } else {
        InlineResult::Pending
    };
    (resp, result)
}

fn editing<'a>(
    inline: &'a mut Option<InlineEdit>,
    pointer: &str,
    field: EditField,
) -> Option<&'a mut InlineEdit> {
    inline
        .as_mut()
        .filter(|e| e.pointer == pointer && e.field == field)
}

fn key_cell(
    ui: &mut egui::Ui,
    key: &str,
    pointer: &str,
    parent: &Value,
    inline: &mut Option<InlineEdit>,
    out: &mut Out,
) -> egui::Response {
    if let Some(ed) = editing(inline, pointer, EditField::Key) {
        let (resp, result) = inline_editor(ui, ed);
        let mut finished = matches!(result, InlineResult::Cancel);
        if let InlineResult::Commit = result {
            let new_key = ed.buffer.clone();
            if new_key == key {
                finished = true;
            } else if parent.as_object().is_some_and(|m| m.contains_key(&new_key)) {
                ed.error = Some(format!("Pole „{new_key}” już istnieje"));
                ed.focused = false;
            } else {
                out.edits.push(Edit::Rename {
                    pointer: pointer.to_owned(),
                    new_key,
                });
                finished = true;
            }
        }
        if finished {
            *inline = None;
        }
        return resp;
    }

    let resp = ui.add(
        egui::Label::new(egui::RichText::new(key).monospace()).sense(egui::Sense::click()),
    );
    if !out.readonly && parent.is_object() && resp.double_clicked() {
        out.start_inline = Some((pointer.to_owned(), EditField::Key));
    }
    resp
}

fn value_cell(
    ui: &mut egui::Ui,
    pointer: &str,
    v: &Value,
    inline: &mut Option<InlineEdit>,
    out: &mut Out,
) -> egui::Response {
    if let Some(ed) = editing(inline, pointer, EditField::Value) {
        let (resp, result) = inline_editor(ui, ed);
        let mut finished = matches!(result, InlineResult::Cancel);
        if let InlineResult::Commit = result {
            match parse_inline(v, &ed.buffer) {
                Ok(new_value) => {
                    if new_value != *v {
                        out.edits.push(Edit::Set {
                            pointer: pointer.to_owned(),
                            value: new_value,
                        });
                    }
                    finished = true;
                }
                Err(e) => {
                    ed.error = Some(e);
                    ed.focused = false;
                }
            }
        }
        if finished {
            *inline = None;
        }
        return resp;
    }

    match v {
        Value::Bool(_) if out.readonly => value_label(ui, v),
        Value::Bool(b) => {
            let mut checked = *b;
            let resp = ui.checkbox(&mut checked, b.to_string());
            if resp.changed() {
                out.edits.push(Edit::Set {
                    pointer: pointer.to_owned(),
                    value: Value::Bool(checked),
                });
            }
            resp
        }
        Value::Object(_) | Value::Array(_) => {
            let resp = ui.link(summary(v)).on_hover_text("Przejdź do węzła");
            if resp.clicked() {
                out.new_selection = Some(pointer.to_owned());
            }
            resp
        }
        _ => {
            let resp = value_label(ui, v);
            if !out.readonly && resp.double_clicked() && matches!(v, Value::String(_) | Value::Number(_)) {
                out.start_inline = Some((pointer.to_owned(), EditField::Value));
            }
            resp
        }
    }
}

/// Zamienia tekst z edytora na wartość tego samego typu co `old`.
fn parse_inline(old: &Value, buffer: &str) -> Result<Value, String> {
    match old {
        Value::Number(_) => serde_json::from_str::<Value>(buffer.trim())
            .ok()
            .filter(Value::is_number)
            .ok_or_else(|| "To nie jest poprawna liczba".to_owned()),
        _ => Ok(Value::String(buffer.to_owned())),
    }
}

fn add_field_row(
    ui: &mut egui::Ui,
    ctx: &Ctx,
    pointer: &str,
    node: &Value,
    new_field: &mut NewField,
    out: &mut Out,
) {
    let is_object = node.is_object();
    ui.horizontal(|ui| {
        let mut enter = false;
        if is_object {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut new_field.key)
                    .hint_text("nazwa nowego pola")
                    .desired_width(180.0),
            );
            enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        }
        egui::ComboBox::from_id_salt(("new-kind", ctx.view_id))
            .selected_text(new_field.kind.label())
            .show_ui(ui, |ui| {
                for kind in Kind::ALL {
                    ui.selectable_value(&mut new_field.kind, kind, kind.label());
                }
            });

        let exists = node
            .as_object()
            .is_some_and(|m| m.contains_key(&new_field.key));
        let label = if is_object { "➕ Dodaj pole" } else { "➕ Dodaj element" };
        let clicked = ui.add_enabled(!exists, egui::Button::new(label)).clicked();
        if exists {
            ui.colored_label(ui.visuals().error_fg_color, "pole o tej nazwie już istnieje");
        }

        if (clicked || enter) && !exists {
            out.edits.push(Edit::Add {
                parent: pointer.to_owned(),
                key: is_object.then(|| std::mem::take(&mut new_field.key)),
                value: new_field.kind.default_value(),
                edit_after: true,
            });
        }
    });
}

/// Menu kontekstowe wartości: edycja struktury, nowe okna, kopiowanie.
fn value_context_menu(ui: &mut egui::Ui, ctx: &Ctx, pointer: &str, value: &Value, out: &mut Out) {
    let title = format!("{}{}", ctx.title, display_pointer(pointer));
    let field_target = Target::Field {
        view: ctx.view_id,
        pointer: pointer.to_owned(),
    };
    let parent = split_pointer(pointer)
        .and_then(|(p, key)| Some((p, key, ctx.root.pointer(p)?)));

    // --- Otwieranie w nowym oknie
    match value {
        Value::String(s) => {
            let open_label = format!("🗂 Otwórz jako {} w nowym oknie", embedded_label(s));
            match parse_embedded(s) {
                Ok((parsed, encoding)) => {
                    if ui.button(open_label).clicked() {
                        out.requests.open.push(OpenRequest {
                            title: title.clone(),
                            content: WindowContent::Json(JsonView::new(0, parsed)),
                            source: Source {
                                target: field_target.clone(),
                                encoding,
                            },
                        });
                        ui.close();
                    }
                }
                Err(e) => {
                    ui.add_enabled(false, egui::Button::new(open_label))
                        .on_disabled_hover_text(e);
                }
            }
            if ui.button("📄 Otwórz jako tekst w nowym oknie").clicked() {
                out.requests.open.push(OpenRequest {
                    title,
                    content: WindowContent::Text(TextDoc::new(s.clone())),
                    source: Source {
                        target: field_target,
                        encoding: Encoding::StringRaw,
                    },
                });
                ui.close();
            }
            ui.separator();
        }
        Value::Object(_) | Value::Array(_) => {
            if ui.button("🗂 Otwórz w nowym oknie").clicked() {
                out.requests.open.push(OpenRequest {
                    title: title.clone(),
                    content: WindowContent::Json(JsonView::new(0, value.clone())),
                    source: Source {
                        target: field_target.clone(),
                        encoding: Encoding::Value,
                    },
                });
                ui.close();
            }
            if ui.button("📄 Otwórz jako tekst w nowym oknie").clicked() {
                out.requests.open.push(OpenRequest {
                    title,
                    content: WindowContent::Text(TextDoc::new(pretty(value))),
                    source: Source {
                        target: field_target,
                        encoding: Encoding::Value,
                    },
                });
                ui.close();
            }
            ui.separator();
        }
        _ => {}
    }

    // --- Edycja (niedostępna w trybie tylko do odczytu)
    if !out.readonly {
        edit_menu_items(ui, pointer, value, &parent, out);
        ui.separator();
    }

    // --- Kopiowanie
    let (label, text) = match value {
        Value::String(s) => ("📋 Kopiuj wartość", s.clone()),
        Value::Object(_) | Value::Array(_) => ("📋 Kopiuj jako JSON", pretty(value)),
        other => ("📋 Kopiuj wartość", other.to_string()),
    };
    if ui.button(label).clicked() {
        ui.ctx().copy_text(text);
        ui.close();
    }
}

/// Pozycje menu kontekstowego zmieniające dokument.
fn edit_menu_items(
    ui: &mut egui::Ui,
    pointer: &str,
    value: &Value,
    parent: &Option<(&str, String, &Value)>,
    out: &mut Out,
) {
    let parent_ptr = parent.as_ref().map(|(p, _, _)| p.to_string());
    if matches!(value, Value::String(_) | Value::Number(_))
        && ui.button("✏ Edytuj wartość").clicked()
    {
        if let Some(p) = &parent_ptr {
            out.new_selection = Some(p.clone());
        }
        out.start_inline = Some((pointer.to_owned(), EditField::Value));
        ui.close();
    }
    if let Some((p, _, Value::Object(_))) = &parent
        && ui.button("✏ Zmień nazwę").clicked()
    {
        out.new_selection = Some(p.to_string());
        out.start_inline = Some((pointer.to_owned(), EditField::Key));
        ui.close();
    }
    ui.menu_button("🔀 Zmień typ", |ui| {
        let current = Kind::of(value);
        for kind in Kind::ALL {
            if ui
                .add_enabled(kind != current, egui::Button::new(kind.label()))
                .clicked()
            {
                out.edits.push(Edit::Set {
                    pointer: pointer.to_owned(),
                    value: kind.convert(value),
                });
                ui.close();
            }
        }
    });
    if let Some((_, key, parent_value)) = &parent {
        let (index, len) = match parent_value {
            Value::Object(m) => (m.keys().position(|k| k == key), m.len()),
            Value::Array(a) => (key.parse().ok(), a.len()),
            _ => (None, 0),
        };
        if let Some(i) = index {
            if ui
                .add_enabled(i > 0, egui::Button::new("⬆ Przesuń w górę"))
                .clicked()
            {
                out.edits.push(Edit::Move {
                    pointer: pointer.to_owned(),
                    up: true,
                });
                ui.close();
            }
            if ui
                .add_enabled(i + 1 < len, egui::Button::new("⬇ Przesuń w dół"))
                .clicked()
            {
                out.edits.push(Edit::Move {
                    pointer: pointer.to_owned(),
                    up: false,
                });
                ui.close();
            }
        }
        if ui.button("🗑 Usuń").clicked() {
            out.edits.push(Edit::Delete {
                pointer: pointer.to_owned(),
            });
            ui.close();
        }
    }
}

// ===========================================================================
// Pomocnicze

fn is_container(v: &Value) -> bool {
    matches!(v, Value::Object(_) | Value::Array(_))
}

/// JSON zagnieżdżony w polu tekstowym — tylko obiekt lub tablica.
fn parse_embedded_json(s: &str) -> Result<Value, String> {
    let trimmed = s.trim_start();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return Err("nie zaczyna się od { ani [".to_owned());
    }
    serde_json::from_str(s).map_err(|e| e.to_string())
}

/// Czy tekst (pola lub pliku) to XML — rozstrzyga pierwszy znak.
fn is_xml_text(s: &str) -> bool {
    s.trim_start_matches('\u{feff}').trim_start().starts_with('<')
}

/// JSON albo XML zagnieżdżony w polu tekstowym; zwraca drzewo i sposób,
/// w jaki należy je zapisać z powrotem do tekstu.
fn parse_embedded(s: &str) -> Result<(Value, Encoding), String> {
    if is_xml_text(s) {
        xml::parse(s).map(|v| (v, Encoding::StringXml(xml::XmlStyle::like(s))))
    } else {
        parse_embedded_json(s)
            .map(|v| (v, Encoding::for_json_text(s)))
            .map_err(|e| format!("Tekst nie jest JSON-em: {e}"))
    }
}

/// Formatuje (z wcięciami) tekst JSON albo XML.
fn reformat(s: &str) -> Result<String, String> {
    match parse_embedded(s)? {
        (v, Encoding::StringXml(style)) => xml::to_string(
            &v,
            xml::XmlStyle {
                pretty: true,
                ..style
            },
        ),
        (v, _) => Ok(pretty(&v)),
    }
}

fn embedded_label(s: &str) -> &'static str {
    if is_xml_text(s) { "XML" } else { "JSON" }
}

const JSON_EXTENSIONS: &[&str] = &["json", "geojson", "jsonc"];
const XML_EXTENSIONS: &[&str] = &["xml", "xsd", "xsl", "xslt", "svg", "xhtml", "plist", "csproj"];

/// Format pliku na dysku.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DocFormat {
    #[default]
    Json,
    Xml(xml::XmlStyle),
}

impl DocFormat {
    fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if JSON_EXTENSIONS.contains(&ext.as_str()) {
            Some(DocFormat::Json)
        } else if XML_EXTENSIONS.contains(&ext.as_str()) {
            Some(DocFormat::Xml(xml::XmlStyle::default()))
        } else {
            None
        }
    }

    fn extension(self) -> &'static str {
        match self {
            DocFormat::Json => "json",
            DocFormat::Xml(_) => "xml",
        }
    }

    fn label(self) -> &'static str {
        match self {
            DocFormat::Json => "JSON",
            DocFormat::Xml(_) => "XML",
        }
    }
}

/// Wczytuje dokument — XML, gdy zaczyna się od `<`, w przeciwnym razie JSON.
fn parse_document(text: &str) -> Result<(Value, DocFormat), String> {
    if is_xml_text(text) {
        let value = xml::parse(text)?;
        // Plik zapisujemy zawsze z wcięciami; nagłówek — jeśli był.
        let style = xml::XmlStyle {
            pretty: true,
            declaration: xml::XmlStyle::like(text.trim_start_matches('\u{feff}')).declaration,
        };
        Ok((value, DocFormat::Xml(style)))
    } else {
        serde_json::from_str(text)
            .map(|v| (v, DocFormat::Json))
            .map_err(|e| format!("Niepoprawny JSON: {e}"))
    }
}

fn serialize_document(root: &Value, format: DocFormat) -> Result<String, String> {
    let mut text = match format {
        DocFormat::Json => pretty(root),
        DocFormat::Xml(style) => xml::to_string(root, style)?,
    };
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Ok(text)
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}

fn escape_pointer(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn unescape_pointer(seg: &str) -> String {
    seg.replace("~1", "/").replace("~0", "~")
}

/// Dzieli wskaźnik na (wskaźnik rodzica, klucz). `None` dla korzenia.
fn split_pointer(pointer: &str) -> Option<(&str, String)> {
    let i = pointer.rfind('/')?;
    Some((&pointer[..i], unescape_pointer(&pointer[i + 1..])))
}

/// Dzieli tytuł okna podrzędnego „plik › a › b” na („plik”, „a › b”).
fn split_window_title(title: &str) -> (&str, &str) {
    title.split_once(" › ").unwrap_or((title, "(korzeń)"))
}

/// „1 okno podrzędne”, „3 okna podrzędne”, „5 okien podrzędnych”.
fn sub_windows_phrase(n: usize) -> String {
    let few = (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100));
    match n {
        1 => "1 okno podrzędne".to_owned(),
        _ if few => format!("{n} okna podrzędne"),
        _ => format!("{n} okien podrzędnych"),
    }
}

/// Ścieżka do listy wyników, np. "katalog › ksiazka › 1 › tytul".
fn path_label(pointer: &str) -> String {
    let label = display_pointer(pointer);
    match label.strip_prefix(" › ") {
        Some(rest) => rest.to_owned(),
        None => "(korzeń)".to_owned(),
    }
}

/// Krótki, jednowierszowy podgląd wartości.
fn preview(v: &Value) -> String {
    const MAX: usize = 80;
    let text = match v {
        Value::Object(_) | Value::Array(_) => return summary(v),
        Value::String(s) => format!("„{s}”"),
        other => other.to_string(),
    };
    let one_line = text.replace('\n', "⏎");
    if one_line.chars().count() > MAX {
        format!("{}…", one_line.chars().take(MAX).collect::<String>())
    } else {
        one_line
    }
}

/// Czytelna ścieżka do tytułów okien, np. " › owner › address".
fn display_pointer(pointer: &str) -> String {
    pointer
        .split('/')
        .skip(1)
        .map(|seg| format!(" › {}", unescape_pointer(seg)))
        .collect()
}

/// Dzieci węzła: (etykieta, wskaźnik, wartość).
fn children<'a>(v: &'a Value, pointer: &str) -> Vec<(String, String, &'a Value)> {
    match v {
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| (k.clone(), format!("{pointer}/{}", escape_pointer(k)), v))
            .collect(),
        Value::Array(arr) => arr
            .iter()
            .enumerate()
            .map(|(i, v)| (format!("[{i}]"), format!("{pointer}/{i}"), v))
            .collect(),
        _ => Vec::new(),
    }
}

fn summary(v: &Value) -> String {
    match v {
        Value::Object(m) => format!("{{…}} {} pól", m.len()),
        Value::Array(a) => format!("[…] {} elem.", a.len()),
        _ => String::new(),
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::String(s) if looks_like_json(s) => "tekst (JSON)",
        Value::String(s) if xml::looks_like_xml(s) => "tekst (XML)",
        other => Kind::of(other).label(),
    }
}

/// Tania heurystyka do kolumny „Typ” (bez parsowania co klatkę).
fn looks_like_json(s: &str) -> bool {
    let t = s.trim();
    (t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']'))
}

fn value_label(ui: &mut egui::Ui, v: &Value) -> egui::Response {
    let (text, color) = match v {
        Value::Null => ("null".to_owned(), egui::Color32::GRAY),
        Value::Bool(b) => (b.to_string(), egui::Color32::from_rgb(200, 120, 220)),
        Value::Number(n) => (n.to_string(), egui::Color32::from_rgb(90, 160, 240)),
        Value::String(s) => (s.clone(), ui.visuals().text_color()),
        _ => (String::new(), ui.visuals().text_color()),
    };
    ui.add(
        egui::Label::new(egui::RichText::new(text).color(color).monospace())
            .wrap()
            .selectable(true)
            .sense(egui::Sense::click()),
    )
}

// ===========================================================================
// Testy logiki edycji

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(mut root: Value, edit: Edit) -> (Value, Result<Option<String>, String>) {
        let r = apply_edit(&mut root, edit);
        (root, r)
    }

    #[test]
    fn rename_keeps_order() {
        let (v, r) = run(
            json!({"a":1,"b":2,"c":3}),
            Edit::Rename { pointer: "/b".into(), new_key: "x/y".into() },
        );
        assert_eq!(r.unwrap().as_deref(), Some("/x~1y"));
        assert_eq!(v.to_string(), r#"{"a":1,"x/y":2,"c":3}"#);
    }

    #[test]
    fn rename_conflict() {
        let (_, r) = run(json!({"a":1,"b":2}), Edit::Rename { pointer: "/a".into(), new_key: "b".into() });
        assert!(r.is_err());
    }

    #[test]
    fn move_object_and_array() {
        let (v, _) = run(json!({"a":1,"b":2,"c":3}), Edit::Move { pointer: "/c".into(), up: true });
        assert_eq!(v.to_string(), r#"{"a":1,"c":3,"b":2}"#);
        let (v, r) = run(json!([1, 2, 3]), Edit::Move { pointer: "/0".into(), up: false });
        assert_eq!(v, json!([2, 1, 3]));
        assert_eq!(r.unwrap().as_deref(), Some("/1"));
        let (v, r) = run(json!([1, 2]), Edit::Move { pointer: "/0".into(), up: true });
        assert!(r.is_err());
        assert_eq!(v, json!([1, 2]));
    }

    #[test]
    fn add_delete_set() {
        let (v, r) = run(
            json!({"a":[]}),
            Edit::Add { parent: "/a".into(), key: None, value: json!("x"), edit_after: false },
        );
        assert_eq!(r.unwrap().as_deref(), Some("/a/0"));
        let (v, _) = run(v, Edit::Set { pointer: "/a/0".into(), value: json!(5) });
        assert_eq!(v, json!({"a":[5]}));
        let (v, _) = run(v, Edit::Delete { pointer: "/a/0".into() });
        assert_eq!(v, json!({"a":[]}));
        let (_, r) = run(v, Edit::Delete { pointer: "".into() });
        assert!(r.is_err());
    }

    #[test]
    fn convert_decodes_and_encodes_json() {
        let s = json!(r#"{"k":[1,2]}"#);
        let obj = Kind::Object.convert(&s);
        assert_eq!(obj, json!({"k":[1,2]}));
        assert_eq!(Kind::String.convert(&obj), json!(r#"{"k":[1,2]}"#));
        assert_eq!(Kind::Number.convert(&json!(" 12.5 ")), json!(12.5));
    }

    #[test]
    fn xml_document_roundtrip() {
        let src = "\u{feff}<?xml version=\"1.0\"?>\n<a x=\"1\"><b>t</b><b>u</b></a>";
        let (v, format) = parse_document(src).unwrap();
        assert_eq!(v, json!({"a": {"@x": "1", "b": ["t", "u"]}}));
        assert_eq!(format, DocFormat::Xml(xml::XmlStyle { pretty: true, declaration: true }));
        let saved = serialize_document(&v, format).unwrap();
        assert_eq!(parse_document(&saved).unwrap().0, v);
        // Konwersja XML → JSON przez „Zapisz jako .json”.
        assert!(serialize_document(&v, DocFormat::Json).unwrap().starts_with('{'));
        assert_eq!(
            DocFormat::from_path(Path::new("x.XML")),
            Some(DocFormat::Xml(xml::XmlStyle::default()))
        );
    }

    #[test]
    fn embedded_xml_keeps_style() {
        let (v, enc) = parse_embedded("<a><b>1</b></a>").unwrap();
        let Encoding::StringXml(style) = enc else { panic!("oczekiwano XML") };
        assert_eq!(xml::to_string(&v, style).unwrap(), "<a><b>1</b></a>");
        assert_eq!(reformat("<a><b>1</b></a>").unwrap(), "<a>\n  <b>1</b>\n</a>\n");
        assert!(matches!(parse_embedded("{\"k\":1}").unwrap().1, Encoding::StringCompact));
    }

    #[test]
    fn window_title_helpers() {
        assert_eq!(split_window_title("dane.json › a › b"), ("dane.json", "a › b"));
        assert_eq!(split_window_title("dane.json"), ("dane.json", "(korzeń)"));
        let phrases: Vec<_> = [1, 2, 4, 5, 12, 22, 25].map(sub_windows_phrase).into();
        assert_eq!(
            phrases,
            [
                "1 okno podrzędne",
                "2 okna podrzędne",
                "4 okna podrzędne",
                "5 okien podrzędnych",
                "12 okien podrzędnych",
                "22 okna podrzędne",
                "25 okien podrzędnych",
            ]
        );
    }

    #[test]
    fn big_numbers_survive() {
        let v: Value = serde_json::from_str(r#"{"n":12345678901234567890123}"#).unwrap();
        assert_eq!(v.to_string(), r#"{"n":12345678901234567890123}"#);
    }
}
