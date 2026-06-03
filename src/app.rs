use crate::models::{FeatureEntry, FeatureStatus, OperationLog, QueryResult, ViveToolInstall};
use crate::source::{SourceFetcher, PUREINFOTECH_URL};
use crate::state::{merge_catalog_update, AppState, StateStore};
use crate::vivetool::ViveToolClient;
use chrono::{DateTime, Local, Utc};
use eframe::egui;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

const BACKGROUND_REFRESH_INTERVAL: Duration = Duration::from_secs(60 * 60);

pub fn run() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1120.0, 760.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Vive ID Manager",
        options,
        Box::new(|cc| {
            configure_winui_style(&cc.egui_ctx);
            Box::new(ViveIdApp::new(cc))
        }),
    )
}

struct ViveIdApp {
    store: Option<StateStore>,
    state: AppState,
    tx: Sender<AppEvent>,
    rx: Receiver<AppEvent>,
    selected: BTreeSet<String>,
    query: String,
    status: String,
    last_error: Option<String>,
    is_refreshing: bool,
    is_installing: bool,
    is_querying: bool,
    is_enabling: bool,
    restore_point: bool,
    confirm_enable_ids: Option<Vec<u64>>,
    latest_query: Vec<QueryResult>,
    active_tab: Tab,
    last_auto_refresh: Instant,
}

impl ViveIdApp {
    fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = mpsc::channel();
        let (store, state, status, last_error) = match StateStore::new() {
            Ok(store) => {
                let state = store.load().unwrap_or_default();
                (Some(store), state, "Ready".to_owned(), None)
            }
            Err(err) => (
                None,
                AppState::default(),
                "Local state unavailable".to_owned(),
                Some(err.to_string()),
            ),
        };

        let mut app = Self {
            store,
            state,
            tx,
            rx,
            selected: BTreeSet::new(),
            query: String::new(),
            status,
            last_error,
            is_refreshing: false,
            is_installing: false,
            is_querying: false,
            is_enabling: false,
            restore_point: true,
            confirm_enable_ids: None,
            latest_query: Vec::new(),
            active_tab: Tab::Catalog,
            last_auto_refresh: Instant::now(),
        };

        if app.state.catalog.is_none() {
            app.refresh_catalog();
        }
        app
    }

    fn refresh_catalog(&mut self) {
        if self.is_refreshing {
            return;
        }
        self.is_refreshing = true;
        self.status = "Refreshing Pureinfotech IDs...".to_owned();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = SourceFetcher::new()
                .and_then(|fetcher| fetcher.fetch_catalog())
                .map_err(|err| err.to_string());
            let _ = tx.send(AppEvent::CatalogFetched(result));
        });
    }

    fn install_vivetool(&mut self) {
        if self.is_installing {
            return;
        }
        let Some(store) = self.store.clone() else {
            self.last_error = Some("Local state is unavailable".to_owned());
            return;
        };
        self.is_installing = true;
        self.status = "Downloading official ViVeTool release...".to_owned();
        let tx = self.tx.clone();
        let current = self.state.vivetool.clone();
        std::thread::spawn(move || {
            let result = ViveToolClient::new(store.vivetool_dir(), store.logs_dir())
                .and_then(|client| client.ensure_installed(current.as_ref()))
                .map_err(|err| err.to_string());
            let _ = tx.send(AppEvent::ViveToolInstalled(result));
        });
    }

    fn query_selected(&mut self) {
        if self.is_querying {
            return;
        }
        let Some((exe_path, ids, store)) = self.operation_inputs() else {
            return;
        };
        self.is_querying = true;
        self.status = "Querying selected IDs...".to_owned();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = ViveToolClient::new(store.vivetool_dir(), store.logs_dir())
                .and_then(|client| client.query_ids_elevated(&exe_path, &ids))
                .map_err(|err| err.to_string());
            let _ = tx.send(AppEvent::QueryCompleted(result));
        });
    }

    fn request_enable_selected(&mut self) {
        let ids = self.selected_ids();
        if ids.is_empty() {
            self.last_error = Some("Select at least one ID first".to_owned());
        } else {
            self.confirm_enable_ids = Some(ids);
        }
    }

    fn enable_confirmed(&mut self) {
        if self.is_enabling {
            return;
        }
        let Some(ids) = self.confirm_enable_ids.take() else {
            return;
        };
        let Some(install) = self.state.vivetool.clone() else {
            self.last_error = Some("Install ViVeTool before enabling IDs".to_owned());
            return;
        };
        let Some(store) = self.store.clone() else {
            self.last_error = Some("Local state is unavailable".to_owned());
            return;
        };
        let exe_path = PathBuf::from(install.exe_path);
        let restore_point = self.restore_point;
        self.is_enabling = true;
        self.status = "Waiting for elevated ViVeTool operation...".to_owned();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = ViveToolClient::new(store.vivetool_dir(), store.logs_dir())
                .and_then(|client| client.enable_and_confirm(&exe_path, ids, restore_point))
                .map_err(|err| err.to_string());
            let _ = tx.send(AppEvent::EnableCompleted(result));
        });
    }

    fn operation_inputs(&mut self) -> Option<(PathBuf, Vec<u64>, StateStore)> {
        let ids = self.selected_ids();
        if ids.is_empty() {
            self.last_error = Some("Select at least one ID first".to_owned());
            return None;
        }
        let Some(install) = self.state.vivetool.clone() else {
            self.last_error = Some("Install ViVeTool before querying IDs".to_owned());
            return None;
        };
        let Some(store) = self.store.clone() else {
            self.last_error = Some("Local state is unavailable".to_owned());
            return None;
        };
        Some((PathBuf::from(install.exe_path), ids, store))
    }

    fn selected_ids(&self) -> Vec<u64> {
        let mut ids = BTreeSet::new();
        if let Some(catalog) = &self.state.catalog {
            for entry in catalog.all_entries() {
                if self.selected.contains(&entry_key(entry)) {
                    ids.extend(entry.ids.iter().copied());
                }
            }
        }
        ids.into_iter().collect()
    }

    fn handle_events(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                AppEvent::CatalogFetched(result) => {
                    self.is_refreshing = false;
                    match result {
                        Ok(catalog) => {
                            let note = merge_catalog_update(&mut self.state, catalog);
                            self.save_state();
                            self.status = match note {
                                Some(note) => {
                                    format!(
                                        "Refresh complete. {} new ID entries found.",
                                        note.added_entries.len()
                                    )
                                }
                                None => "Refresh complete.".to_owned(),
                            };
                        }
                        Err(err) => {
                            self.last_error = Some(err);
                            self.status = "Refresh failed".to_owned();
                        }
                    }
                }
                AppEvent::ViveToolInstalled(result) => {
                    self.is_installing = false;
                    match result {
                        Ok(install) => {
                            self.state.vivetool = Some(install.clone());
                            self.save_state();
                            self.status = format!("ViVeTool {} ready.", install.version);
                        }
                        Err(err) => {
                            self.last_error = Some(err);
                            self.status = "ViVeTool install failed".to_owned();
                        }
                    }
                }
                AppEvent::QueryCompleted(result) => {
                    self.is_querying = false;
                    match result {
                        Ok(results) => {
                            self.latest_query = results;
                            self.status = "Query complete.".to_owned();
                        }
                        Err(err) => {
                            self.last_error = Some(err);
                            self.status = "Query failed".to_owned();
                        }
                    }
                }
                AppEvent::EnableCompleted(result) => {
                    self.is_enabling = false;
                    match result {
                        Ok(log) => {
                            self.latest_query = log.post_query.clone();
                            self.state.operation_logs.insert(0, log);
                            self.save_state();
                            self.status = "Enable operation complete.".to_owned();
                        }
                        Err(err) => {
                            self.last_error = Some(err);
                            self.status = "Enable operation failed".to_owned();
                        }
                    }
                }
            }
        }
    }

    fn save_state(&mut self) {
        if let Some(store) = &self.store {
            if let Err(err) = store.save(&self.state) {
                self.last_error = Some(err.to_string());
            }
        }
    }

    fn maybe_auto_refresh(&mut self, ctx: &egui::Context) {
        if self.last_auto_refresh.elapsed() >= BACKGROUND_REFRESH_INTERVAL {
            self.last_auto_refresh = Instant::now();
            self.refresh_catalog();
        }
        if self.is_refreshing || self.is_installing || self.is_querying || self.is_enabling {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else {
            ctx.request_repaint_after(Duration::from_secs(5));
        }
    }
}

impl eframe::App for ViveIdApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_events();
        self.maybe_auto_refresh(ctx);

        egui::TopBottomPanel::top("top_bar")
            .frame(
                egui::Frame::none()
                    .fill(winui::SURFACE)
                    .inner_margin(egui::Margin::symmetric(18.0, 12.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.heading("Vive ID Manager");
                    ui.separator();
                    ui.label("Pureinfotech ViveTool IDs");
                });
            });

        egui::SidePanel::left("navigation")
            .resizable(false)
            .exact_width(184.0)
            .frame(
                egui::Frame::none()
                    .fill(winui::NAV)
                    .inner_margin(egui::Margin::symmetric(10.0, 12.0)),
            )
            .show(ctx, |ui| {
                ui.vertical(|ui| {
                    nav_button(ui, &mut self.active_tab, Tab::Catalog, "Catalog");
                    nav_button(ui, &mut self.active_tab, Tab::ReleaseNotes, "Release Notes");
                    nav_button(ui, &mut self.active_tab, Tab::Operations, "Operations");
                });
            });

        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(&self.status);
                if let Some(error) = &self.last_error {
                    ui.separator();
                    ui.colored_label(egui::Color32::from_rgb(180, 40, 40), error);
                    if ui.button("Dismiss").clicked() {
                        self.last_error = None;
                    }
                }
            });
        });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(winui::APP_BG)
                    .inner_margin(egui::Margin::same(18.0)),
            )
            .show(ctx, |ui| match self.active_tab {
                Tab::Catalog => self.catalog_ui(ui),
                Tab::ReleaseNotes => self.release_notes_ui(ui),
                Tab::Operations => self.operations_ui(ui),
            });

        self.confirm_enable_window(ctx);
    }
}

impl ViveIdApp {
    fn catalog_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!self.is_refreshing, accent_button("Refresh IDs"))
                .clicked()
            {
                self.refresh_catalog();
            }
            if ui
                .add_enabled(
                    !self.is_installing,
                    egui::Button::new("Install/Update ViVeTool"),
                )
                .clicked()
            {
                self.install_vivetool();
            }
            if ui
                .add_enabled(!self.is_querying, egui::Button::new("Query/Confirm"))
                .clicked()
            {
                self.query_selected();
            }
            if ui
                .add_enabled(!self.is_enabling, accent_button("Enable"))
                .clicked()
            {
                self.request_enable_selected();
            }
            ui.checkbox(&mut self.restore_point, "Create restore point");
        });

        ui.add_space(8.0);
        self.catalog_summary(ui);

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label("Search");
            ui.text_edit_singleline(&mut self.query);
            if ui.button("Clear").clicked() {
                self.query.clear();
            }
        });

        subtle_separator(ui);
        let selected_ids = self.selected_ids();
        ui.label(format!(
            "{} row(s) selected, {} unique ID(s)",
            self.selected.len(),
            selected_ids.len()
        ));

        ui.add_space(4.0);
        let latest_status = self
            .latest_query
            .iter()
            .map(|result| (result.id, result.status))
            .collect::<BTreeMap<_, _>>();
        let latest_new_ids = self
            .state
            .release_notes
            .first()
            .map(|note| {
                note.added_entries
                    .iter()
                    .flat_map(|entry| entry.ids.iter().copied())
                    .collect::<BTreeSet<_>>()
            })
            .unwrap_or_default();

        egui::ScrollArea::vertical().show(ui, |ui| {
            if let Some(catalog) = &self.state.catalog {
                let groups = catalog.groups.clone();
                for group in groups {
                    let visible_entries = group
                        .entries
                        .iter()
                        .filter(|entry| entry.matches_query(&self.query))
                        .cloned()
                        .collect::<Vec<_>>();
                    if visible_entries.is_empty() {
                        continue;
                    }

                    egui::CollapsingHeader::new(group.label())
                        .default_open(false)
                        .show(ui, |ui| {
                            for entry in visible_entries {
                                let key = entry_key(&entry);
                                let is_selected = self.selected.contains(&key);
                                egui::Frame::none()
                                    .fill(winui::CARD)
                                    .stroke(egui::Stroke::new(1.0, winui::BORDER))
                                    .rounding(egui::Rounding::same(6.0))
                                    .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                                    .show(ui, |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            let mut checked = is_selected;
                                            if ui.checkbox(&mut checked, "").changed() {
                                                if checked {
                                                    self.selected.insert(key.clone());
                                                } else {
                                                    self.selected.remove(&key);
                                                }
                                            }
                                            ui.monospace(entry.id_label());
                                            if entry
                                                .ids
                                                .iter()
                                                .any(|id| latest_new_ids.contains(id))
                                            {
                                                ui.colored_label(winui::ACCENT, "New");
                                            }
                                            if entry.ids.iter().any(|id| {
                                                latest_status.get(id)
                                                    == Some(&FeatureStatus::Active)
                                            }) {
                                                ui.colored_label(
                                                    egui::Color32::from_rgb(20, 130, 70),
                                                    "Active",
                                                );
                                            }
                                            ui.label(entry.description);
                                        });
                                    });
                                ui.add_space(4.0);
                            }
                        });
                }
            } else {
                ui.label("No catalog loaded yet.");
                if ui.button("Fetch IDs").clicked() {
                    self.refresh_catalog();
                }
            }
        });
    }

    fn catalog_summary(&self, ui: &mut egui::Ui) {
        if let Some(catalog) = &self.state.catalog {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "Source updated: {}",
                    optional_text(&catalog.source_updated_at)
                ));
                ui.separator();
                ui.label(format!(
                    "HTTP modified: {}",
                    optional_text(&catalog.http_last_modified)
                ));
                ui.separator();
                ui.label(format!(
                    "Last checked: {}",
                    format_dt(self.state.last_checked_at.clone())
                ));
                ui.separator();
                ui.label(format!(
                    "{} groups, {} entries, {} unique IDs",
                    catalog.groups.len(),
                    catalog.total_entries(),
                    catalog.all_ids().len()
                ));
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("Source: {PUREINFOTECH_URL}"));
                ui.separator();
                ui.label(format!(
                    "Last checked: {}",
                    format_dt(self.state.last_checked_at.clone())
                ));
            });
        }

        if let Some(install) = &self.state.vivetool {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("ViVeTool: {}", install.version));
                ui.separator();
                ui.monospace(&install.exe_path);
            });
        } else {
            ui.label("ViVeTool is not installed in app data yet.");
        }
    }

    fn release_notes_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Release Notes");
        subtle_separator(ui);
        if self.state.release_notes.is_empty() {
            ui.label("No added IDs have been detected after the first catalog snapshot.");
            return;
        }

        egui::ScrollArea::vertical().show(ui, |ui| {
            for note in &self.state.release_notes {
                ui.collapsing(
                    format!(
                        "{} - {} new entry(s)",
                        format_dt(Some(note.detected_at.clone())),
                        note.added_entries.len()
                    ),
                    |ui| {
                        ui.label(format!(
                            "Source updated: {}",
                            optional_text(&note.source_updated_at)
                        ));
                        for entry in &note.added_entries {
                            ui.horizontal_wrapped(|ui| {
                                ui.monospace(entry.id_label());
                                ui.label(entry.group_path.join(" / "));
                                ui.label(&entry.description);
                            });
                        }
                    },
                );
            }
        });
    }

    fn operations_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Operations");
        subtle_separator(ui);

        if !self.latest_query.is_empty() {
            ui.label("Latest query results");
            for result in &self.latest_query {
                ui.horizontal_wrapped(|ui| {
                    ui.monospace(result.id.to_string());
                    ui.label(result.status.label());
                    if result.exit_code != Some(0) {
                        ui.label(format!("exit {:?}", result.exit_code));
                    }
                });
            }
            subtle_separator(ui);
        }

        if self.state.operation_logs.is_empty() {
            ui.label("No enable operations recorded.");
            return;
        }

        egui::ScrollArea::vertical().show(ui, |ui| {
            for log in &self.state.operation_logs {
                operation_log_ui(ui, log);
            }
        });
    }

    fn confirm_enable_window(&mut self, ctx: &egui::Context) {
        let Some(ids) = self.confirm_enable_ids.clone() else {
            return;
        };

        egui::Window::new("Confirm Enable")
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label("These unsupported Windows feature flags may not work on every build.");
                ui.label("ViVeTool will run with administrator privileges.");
                ui.add_space(8.0);
                ui.monospace(ids.iter().map(u64::to_string).collect::<Vec<_>>().join(","));
                ui.checkbox(
                    &mut self.restore_point,
                    "Create restore point before enabling",
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        self.confirm_enable_ids = None;
                    }
                    if ui.add(accent_button("Enable IDs")).clicked() {
                        self.enable_confirmed();
                    }
                });
            });
    }
}

fn nav_button(ui: &mut egui::Ui, active: &mut Tab, tab: Tab, label: &str) {
    let selected = *active == tab;
    let button = egui::SelectableLabel::new(selected, label);
    let response = ui.add_sized([164.0, 36.0], button);
    if response.clicked() {
        *active = tab;
    }
}

fn accent_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(label).color(egui::Color32::WHITE))
        .fill(winui::ACCENT)
        .rounding(egui::Rounding::same(4.0))
}

fn subtle_separator(ui: &mut egui::Ui) {
    ui.add_space(4.0);
    ui.separator();
    ui.add_space(4.0);
}

fn operation_log_ui(ui: &mut egui::Ui, log: &OperationLog) {
    ui.collapsing(
        format!(
            "{} - {} ID(s)",
            format_dt(Some(log.started_at.clone())),
            log.ids.len()
        ),
        |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("IDs");
                ui.monospace(
                    log.ids
                        .iter()
                        .map(u64::to_string)
                        .collect::<Vec<_>>()
                        .join(","),
                );
            });
            ui.label(format!(
                "Restore point requested: {}",
                if log.restore_point_requested {
                    "yes"
                } else {
                    "no"
                }
            ));
            ui.label(format!("Enable exit code: {:?}", log.enable_exit_code));
            ui.label("Post-query");
            for result in &log.post_query {
                ui.horizontal_wrapped(|ui| {
                    ui.monospace(result.id.to_string());
                    ui.label(result.status.label());
                });
            }
        },
    );
}

fn entry_key(entry: &FeatureEntry) -> String {
    format!(
        "{}|{}|{}",
        entry.group_path.join("/"),
        entry.id_label(),
        entry.description
    )
}

fn optional_text(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or("unknown")
}

fn format_dt(value: Option<DateTime<Utc>>) -> String {
    value
        .map(|dt| {
            dt.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "never".to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Catalog,
    ReleaseNotes,
    Operations,
}

enum AppEvent {
    CatalogFetched(std::result::Result<crate::models::FeatureCatalog, String>),
    ViveToolInstalled(std::result::Result<ViveToolInstall, String>),
    QueryCompleted(std::result::Result<Vec<QueryResult>, String>),
    EnableCompleted(std::result::Result<OperationLog, String>),
}

fn configure_winui_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.visuals = egui::Visuals::light();
    style.visuals.window_rounding = egui::Rounding::same(8.0);
    style.visuals.widgets.inactive.rounding = egui::Rounding::same(4.0);
    style.visuals.widgets.hovered.rounding = egui::Rounding::same(4.0);
    style.visuals.widgets.active.rounding = egui::Rounding::same(4.0);
    style.visuals.widgets.noninteractive.bg_fill = winui::APP_BG;
    style.visuals.panel_fill = winui::APP_BG;
    style.visuals.window_fill = winui::SURFACE;
    style.visuals.selection.bg_fill = winui::ACCENT;
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    ctx.set_style(style);
}

mod winui {
    use eframe::egui::Color32;

    pub const APP_BG: Color32 = Color32::from_rgb(243, 243, 243);
    pub const SURFACE: Color32 = Color32::from_rgb(255, 255, 255);
    pub const NAV: Color32 = Color32::from_rgb(249, 249, 249);
    pub const CARD: Color32 = Color32::from_rgb(255, 255, 255);
    pub const BORDER: Color32 = Color32::from_rgb(218, 218, 218);
    pub const ACCENT: Color32 = Color32::from_rgb(0, 103, 192);
}
