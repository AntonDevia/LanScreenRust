use crate::{ApiError, App, lan, platform, stream, update};
use axum::{Json, extract::State};
use eframe::egui::{self, Color32};
use serde::Deserialize;
use std::{path::PathBuf, sync::mpsc, time::Duration};
use wry::{WebView, WebViewBuilder, WebViewBuilderExtWindows};

mod theme;
use theme::{
    CANVAS, INK, Icon, LIME, PAPER, PINK, PURPLE, YELLOW, bold, button, folder, panel, pill, tile,
    title,
};

const COMPACT_WIDTH: f32 = 720.0;

pub fn run(app: App, url: String) -> eframe::Result<()> {
    let runtime = tokio::runtime::Handle::current();
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))
        .expect("Invalid embedded icon");
    eframe::run_native(
        "LanScreenRust",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_icon(icon)
                .with_inner_size([340.0, 670.0])
                .with_min_inner_size([340.0, 440.0]),
            centered: true,
            ..Default::default()
        },
        Box::new(move |creation| {
            theme::apply(&creation.egui_ctx);
            Ok(Box::new(Desktop::new(app, runtime, url)))
        }),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Broadcast,
    Watch,
    Network,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    Source,
    Video,
    Audio,
}

enum Event {
    Sources(platform::Sources),
    Peers(Result<Vec<lan::Peer>, ApiError>),
    Measured(Result<(), ApiError>),
    Started(Result<(), ApiError>),
    Viewer(ViewerState),
    ViewerAction(ViewerAction),
    Checked(Result<Option<update::Release>, String>),
    Updating(Result<(), String>),
}

#[derive(Default, Deserialize)]
struct ViewerState {
    name: String,
    state: String,
    reserve: String,
    outputs: Vec<(String, String)>,
    can_control: bool,
    control: String,
    requesting: bool,
    controlling: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ViewerAction {
    ToggleFullscreen,
    ExitFullscreen,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ViewerMessage {
    Control { action: ViewerAction },
    State(ViewerState),
}

struct Desktop {
    app: App,
    runtime: tokio::runtime::Handle,
    origin: String,
    sender: mpsc::Sender<Event>,
    events: mpsc::Receiver<Event>,
    page: Page,
    settings_page: SettingsPage,
    settings: stream::Settings,
    sources: Option<platform::Sources>,
    refreshing: bool,
    starting: bool,
    notice: String,
    peers: Vec<lan::Peer>,
    searching: bool,
    measuring: bool,
    test_target: String,
    address_index: usize,
    copied_until: f64,
    watch_target: String,
    surface_url: Option<String>,
    surface: Option<WebView>,
    web_context: wry::WebContext,
    surface_rect: Option<egui::Rect>,
    surface_scale: f32,
    viewer: ViewerState,
    viewer_values: Option<(u8, u8, String)>,
    viewer_fullscreen: Option<bool>,
    volume: [u8; 2],
    sink: String,
    fullscreen: bool,
    checking: bool,
    installing: bool,
    release: Option<update::Release>,
}

impl Desktop {
    fn new(app: App, runtime: tokio::runtime::Handle, origin: String) -> Self {
        let (sender, events) = mpsc::channel();
        let settings = load_settings().unwrap_or(stream::Settings {
            source: stream::Source::Monitor { id: 0 },
            height: 1080,
            fps: 60,
            video_mbps: 12.0,
            system_kbps: 160,
            mic_kbps: 96,
            system: Some("default".into()),
            mic: None,
            encoder: "auto".into(),
            auto: true,
            buffer_ms: stream::default_buffer(),
        });
        let mut desktop = Self {
            app,
            runtime,
            origin,
            sender,
            events,
            settings,
            page: Page::Broadcast,
            settings_page: SettingsPage::Source,
            sources: None,
            refreshing: false,
            starting: false,
            notice: String::new(),
            peers: Vec::new(),
            searching: false,
            measuring: false,
            test_target: String::new(),
            address_index: 0,
            copied_until: 0.0,
            watch_target: String::new(),
            surface_url: None,
            surface: None,
            web_context: wry::WebContext::new(config_path().and_then(|path| {
                let directory = path.parent()?.join("WebView");
                std::fs::create_dir_all(&directory).ok()?;
                Some(directory)
            })),
            surface_rect: None,
            surface_scale: 0.0,
            viewer: ViewerState::default(),
            viewer_values: None,
            viewer_fullscreen: None,
            volume: [75, 75],
            sink: String::new(),
            fullscreen: false,
            checking: false,
            installing: false,
            release: None,
        };
        desktop.refresh_sources();
        desktop
    }

    fn refresh_sources(&mut self) {
        self.refreshing = true;
        let sender = self.sender.clone();
        self.runtime.spawn_blocking(move || {
            let _ = sender.send(Event::Sources(platform::sources()));
        });
    }

    fn discover(&mut self) {
        self.searching = true;
        let app = self.app.clone();
        let sender = self.sender.clone();
        self.runtime.spawn(async move {
            let result = lan::discover(State(app)).await.map(|Json(peers)| peers);
            let _ = sender.send(Event::Peers(result));
        });
    }

    fn measure(&mut self, urls: Vec<String>) {
        if self.measuring || self.searching {
            return;
        }
        self.measuring = true;
        let app = self.app.clone();
        let sender = self.sender.clone();
        self.runtime.spawn(async move {
            let urls = if urls.is_empty() {
                match lan::discover(State(app.clone())).await {
                    Ok(Json(peers)) => {
                        let urls = peers.iter().map(|peer| peer.url.clone()).collect();
                        let _ = sender.send(Event::Peers(Ok(peers)));
                        urls
                    }
                    Err(error) => {
                        let _ = sender.send(Event::Measured(Err(error)));
                        return;
                    }
                }
            } else {
                urls
            };
            if urls.is_empty() {
                let _ = sender.send(Event::Measured(Err(ApiError::bad(
                    "Устройства для замера не найдены.",
                ))));
                return;
            }
            let mut failures = Vec::new();
            for url in urls {
                if let Err(error) =
                    lan::measure(State(app.clone()), Json(lan::Target { url: url.clone() })).await
                {
                    failures.push(format!("{url} · {error}"));
                }
            }
            let result = if failures.is_empty() {
                Ok(())
            } else {
                Err(ApiError::bad(failures.join(" / ")))
            };
            let _ = sender.send(Event::Measured(result));
        });
    }

    fn start(&mut self) {
        self.starting = true;
        self.notice = "Подготовка трансляции…".into();
        save_settings(&self.settings);
        let app = self.app.clone();
        let settings = self.settings.clone();
        let sender = self.sender.clone();
        self.runtime.spawn(async move {
            if settings.auto
                && app.current().is_none()
                && let Ok(Json(peers)) = lan::discover(State(app.clone())).await
            {
                for peer in &peers {
                    let measured = app.lan.peers.lock().unwrap().contains_key(&peer.url);
                    if !measured {
                        let _ = lan::measure(
                            State(app.clone()),
                            Json(lan::Target {
                                url: peer.url.clone(),
                            }),
                        )
                        .await;
                    }
                }
                let _ = sender.send(Event::Peers(Ok(peers)));
            }
            let result = crate::start(State(app), Json(settings)).await.map(|_| ());
            let _ = sender.send(Event::Started(result));
        });
    }

    fn connect(&mut self, target: Option<&str>) {
        let mut url = reqwest::Url::parse(&format!("{}/watch", self.origin)).unwrap();
        url.query_pairs_mut().append_pair("surface", "1");
        if let Some(target) = target {
            match self.app.lan.target(target) {
                Ok(target) => {
                    url.query_pairs_mut().append_pair("url", &target);
                }
                Err(error) => {
                    self.notice = error.to_string();
                    return;
                }
            }
        }
        self.close_surface();
        self.volume = if target.is_none() { [0, 0] } else { [75, 75] };
        self.surface_url = Some(url.to_string());
        self.page = Page::Watch;
        self.notice.clear();
    }

    fn close_surface(&mut self) {
        self.surface = None;
        self.surface_url = None;
        self.surface_rect = None;
        self.viewer_values = None;
        self.viewer_fullscreen = None;
        self.viewer = ViewerState::default();
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, enabled: bool) {
        if self.fullscreen == enabled || (enabled && self.surface.is_none()) {
            return;
        }
        self.fullscreen = enabled;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(enabled));
        if enabled && let Some(surface) = &self.surface {
            let _ = surface.focus();
        }
    }

    fn events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Sources(sources) => {
                    self.refreshing = false;
                    if let stream::Source::Monitor { id } = &mut self.settings.source
                        && !sources.monitors.iter().any(|monitor| monitor.id == *id)
                    {
                        *id = sources.monitors.first().map_or(0, |monitor| monitor.id);
                    }
                    for (id, devices) in [
                        (&mut self.settings.system, &sources.outputs),
                        (&mut self.settings.mic, &sources.microphones),
                    ] {
                        if id.as_ref().is_some_and(|id| {
                            id != "default" && !devices.iter().any(|device| &device.id == id)
                        }) {
                            *id = Some("default".into());
                        }
                    }
                    self.sources = Some(sources);
                }
                Event::Peers(result) => {
                    self.searching = false;
                    match result {
                        Ok(peers) => self.peers = peers,
                        Err(error) => self.notice = error.to_string(),
                    }
                }
                Event::Measured(result) => {
                    self.measuring = false;
                    self.notice = result
                        .map_or_else(|error| error.to_string(), |()| "Замер завершён.".into());
                }
                Event::Started(result) => {
                    self.starting = false;
                    self.notice = result
                        .err()
                        .map_or_else(String::new, |error| error.to_string());
                }
                Event::Viewer(data) => self.viewer = data,
                Event::ViewerAction(action) if self.page == Page::Watch => match action {
                    ViewerAction::ToggleFullscreen => self.set_fullscreen(ctx, !self.fullscreen),
                    ViewerAction::ExitFullscreen => self.set_fullscreen(ctx, false),
                },
                Event::ViewerAction(_) => {}
                Event::Checked(result) => {
                    self.checking = false;
                    match result {
                        Ok(Some(release)) => self.release = Some(release),
                        Ok(None) => {
                            self.release = None;
                            self.notice = "Установлена последняя версия.".into();
                        }
                        Err(error) => self.notice = error,
                    }
                }
                Event::Updating(result) => match result {
                    Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                    Err(error) => {
                        self.installing = false;
                        self.notice = error;
                    }
                },
            }
        }
    }

    fn navigation(&mut self, ctx: &egui::Context) {
        let compact = ctx.content_rect().width() < COMPACT_WIDTH;
        egui::TopBottomPanel::top("navigation")
            .frame(
                egui::Frame::new()
                    .fill(PAPER)
                    .inner_margin(if compact {
                        egui::Margin::symmetric(12, 8)
                    } else {
                        egui::Margin::symmetric(19, 12)
                    })
                    .stroke(egui::Stroke::new(2.0_f32, INK)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    tile(ui, Icon::Screen, YELLOW);
                    let size = if compact { 18.0 } else { 23.0 };
                    ui.label(bold("LanScreen", size));
                    ui.add_space(-7.0);
                    ui.label(bold("Rust", size).color(Color32::from_rgb(93, 66, 169)));
                    if !compact {
                        self.navigation_tabs(ui, false);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if self.checking {
                            "Проверка…"
                        } else if compact {
                            "Обновления"
                        } else {
                            "Проверить обновления"
                        };
                        if button(ui, label, PAPER, !self.checking && !self.installing) {
                            self.checking = true;
                            self.notice.clear();
                            let sender = self.sender.clone();
                            self.runtime.spawn(async move {
                                let _ = sender.send(Event::Checked(update::check().await));
                            });
                        }
                        if !compact || ctx.content_rect().width() >= 460.0 {
                            ui.small(format!("v{}", env!("CARGO_PKG_VERSION")));
                        }
                    });
                });
                if compact {
                    self.navigation_tabs(ui, true);
                }
            });
    }

    fn navigation_tabs(&mut self, ui: &mut egui::Ui, compact: bool) {
        egui::Frame::new()
            .fill(CANVAS)
            .corner_radius(11)
            .stroke(egui::Stroke::new(1.7_f32, INK))
            .inner_margin(5)
            .show(ui, |ui| {
                let broadcast = if ui.available_width() < 370.0 {
                    "Эфир"
                } else {
                    "Трансляция"
                };
                let pages = [
                    (Page::Broadcast, broadcast),
                    (Page::Watch, "Просмотр"),
                    (Page::Network, "Сеть"),
                ];
                if compact {
                    ui.columns(pages.len(), |columns| {
                        for (column, (page, label)) in columns.iter_mut().zip(pages) {
                            column.spacing_mut().interact_size.x = column.available_width();
                            self.navigation_tab(column, page, label);
                        }
                    });
                } else {
                    ui.horizontal(|ui| {
                        for (page, label) in pages {
                            self.navigation_tab(ui, page, label);
                        }
                    });
                }
            });
    }

    fn navigation_tab(&mut self, ui: &mut egui::Ui, page: Page, label: &str) {
        if button(ui, label, if self.page == page { INK } else { PAPER }, true) {
            if page != Page::Watch
                && let Some(surface) = &self.surface
            {
                let _ = surface.evaluate_script("window.releaseControl?.()");
            }
            self.page = page;
            self.notice.clear();
            if page != Page::Broadcast && self.peers.is_empty() && !self.searching {
                self.discover();
            }
        }
    }

    fn host_control(&self, ctx: &egui::Context) {
        let Some(session) = self.app.current() else {
            return;
        };
        let viewer = session.control.lock().unwrap().viewer();
        let Some(viewer) = viewer else { return };
        egui::TopBottomPanel::top("control-request")
            .frame(
                egui::Frame::new()
                    .fill(if viewer.active { LIME } else { PURPLE })
                    .inner_margin(egui::Margin::symmetric(12, 6))
                    .stroke(egui::Stroke::new(2.0_f32, INK)),
            )
            .show(ctx, |ui| {
                let text = if viewer.active {
                    "Управляет"
                } else {
                    "Запрос управления"
                };
                ui.label(bold(
                    format!("{text} · {} · {}", viewer.ip, viewer.code),
                    13.0,
                ));
                ui.horizontal(|ui| {
                    if !viewer.active && button(ui, "Разрешить", LIME, true) {
                        session.control.lock().unwrap().decide(&viewer, true);
                    }
                    let label = if viewer.active {
                        "Отозвать управление"
                    } else {
                        "Отклонить"
                    };
                    if button(ui, label, PINK, true) {
                        session.control.lock().unwrap().decide(&viewer, false);
                    }
                });
            });
    }

    fn broadcast(&mut self, ui: &mut egui::Ui, summary: Option<&stream::Summary>) {
        let compact = ui.ctx().content_rect().width() < COMPACT_WIDTH;
        panel(YELLOW)
            .inner_margin(if compact { 13 } else { 22 })
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let (label, indicator) = match summary.map(|summary| summary.state) {
                    Some("live") => ("В эфире", LIME),
                    Some("starting") if compact => ("Запуск…", YELLOW),
                    Some("starting") => ("Запускаем захват", YELLOW),
                    Some("error") if compact => ("Ошибка", PINK),
                    Some("error") => ("Ошибка захвата", PINK),
                    _ => ("Локальная сеть", LIME),
                };
                if ui.available_width() >= 930.0 {
                    ui.columns(3, |columns| {
                        pill(&mut columns[0], label, indicator);
                        columns[0].add_space(1.0);
                        columns[0].label(bold("Трансляция\nэкрана.", 51.0));
                        columns[0].label("Изображение и звук по вашей локальной сети.");
                        columns[1].add_space(22.0);
                        columns[1].vertical_centered(theme::monitor_illustration);
                        columns[2].add_space(55.0);
                        self.share_link(&mut columns[2]);
                    });
                } else if compact {
                    let heading_size = if ui.available_width() < 312.0 {
                        22.0
                    } else {
                        28.0
                    };
                    ui.horizontal(|ui| {
                        ui.label(bold("Трансляция", heading_size));
                        pill(ui, label, indicator);
                    });
                    self.share_link(ui);
                } else {
                    ui.columns(2, |columns| {
                        pill(&mut columns[0], label, indicator);
                        columns[0].label(bold("Трансляция\nэкрана.", 43.0));
                        self.share_link(&mut columns[1]);
                    });
                }
            });
        if compact {
            ui.add_space(6.0);
            self.compact_settings(ui);
            return;
        }
        ui.add_space(16.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(bold("Настройки эфира", 27.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if self.refreshing {
                    "Обновляем…"
                } else {
                    "Обновить источники"
                };
                if button(ui, label, PAPER, !self.refreshing) {
                    self.refresh_sources();
                }
            });
        });
        ui.add_space(3.0);
        ui.columns(2, |columns| {
            folder(&mut columns[0], LIME, |ui| {
                ui.set_min_height(218.0);
                self.source_controls(ui);
            });
            folder(&mut columns[1], PURPLE, |ui| {
                ui.set_min_height(218.0);
                self.quality_controls(ui);
            });
        });
        ui.add_space(10.0);
        folder(ui, PINK, |ui| self.audio_controls(ui));
        ui.add_space(8.0);
    }

    fn compact_settings(&mut self, ui: &mut egui::Ui) {
        ui.columns(3, |columns| {
            for (column, (page, label, color)) in columns.iter_mut().zip([
                (SettingsPage::Source, "Источник", LIME),
                (SettingsPage::Video, "Видео", PURPLE),
                (SettingsPage::Audio, "Звук", PINK),
            ]) {
                column.spacing_mut().interact_size.x = column.available_width();
                if button(
                    column,
                    label,
                    if self.settings_page == page {
                        color
                    } else {
                        PAPER
                    },
                    true,
                ) {
                    self.settings_page = page;
                }
            }
        });
        ui.add_space(5.0);
        // Keep the surrounding controls in place even when a long device list needs room.
        egui::ScrollArea::vertical()
            .id_salt(("settings", self.settings_page as u8))
            .auto_shrink([false, true])
            .show(ui, |ui| match self.settings_page {
                SettingsPage::Source => folder(ui, LIME, |ui| {
                    ui.vertical_centered(|ui| {
                        self.source_controls(ui);
                        let label = if self.refreshing {
                            "Обновляем…"
                        } else {
                            "Обновить источники"
                        };
                        if button(ui, label, PAPER, !self.refreshing) {
                            self.refresh_sources();
                        }
                    });
                }),
                SettingsPage::Video => folder(ui, PURPLE, |ui| {
                    ui.vertical_centered(|ui| self.quality_controls(ui));
                }),
                SettingsPage::Audio => folder(ui, PINK, |ui| {
                    ui.vertical_centered(|ui| self.audio_controls(ui));
                }),
            });
    }

    fn broadcast_actions(&mut self, ui: &mut egui::Ui, summary: Option<&stream::Summary>) {
        let compact = ui.ctx().content_rect().width() < COMPACT_WIDTH;
        ui.horizontal_wrapped(|ui| {
            let label = if self.starting {
                "Подготовка…"
            } else if compact && summary.is_some_and(|s| s.state != "error") {
                "Применить"
            } else if summary.is_some_and(|s| s.state != "error") {
                "Применить настройки"
            } else {
                "Начать трансляцию"
            };
            if button(
                ui,
                label,
                YELLOW,
                !self.starting && !self.installing && self.sources.is_some(),
            ) {
                self.start();
            }
            if compact
                && button(
                    ui,
                    if summary.is_some() {
                        "Просмотр"
                    } else {
                        "Предпросмотр"
                    },
                    PAPER,
                    true,
                )
            {
                self.connect(None);
            }
            if let Some(summary) = summary {
                if button(
                    ui,
                    if compact {
                        "Стоп"
                    } else {
                        "Завершить"
                    },
                    PINK,
                    !self.starting,
                ) && let Some(session) = self.app.session.lock().unwrap().take()
                {
                    session.stop.cancel();
                }
                if summary.state == "live" {
                    ui.label(format!(
                        "{}p · {} FPS · {:.1} Мбит/с · зрителей: {}",
                        summary.settings.height,
                        summary.settings.fps,
                        summary.settings.video_mbps,
                        summary.viewers
                    ));
                    if !compact
                        && let (Some(capture), Some(encoder), Some(fps)) =
                            (&summary.capture, &summary.encoder, summary.encoded_fps)
                    {
                        ui.label(format!("{capture} / {encoder} · на выходе {fps:.0} FPS"));
                    }
                }
            }
        });
        if let Some(summary) = summary {
            if let Some(error) = &summary.error {
                ui.colored_label(Color32::DARK_RED, error);
            }
            for warning in &summary.warnings {
                ui.colored_label(Color32::DARK_RED, warning);
            }
        }
        if !self.notice.is_empty() {
            ui.label(&self.notice);
        }
    }

    fn share_link(&mut self, ui: &mut egui::Ui) {
        let compact = ui.ctx().content_rect().width() < COMPACT_WIDTH;
        ui.label(bold("Ссылка для зрителей", 14.0));
        if compact {
            let address_width = (ui.available_width() - 126.0).clamp(120.0, 187.0);
            ui.horizontal(|ui| {
                self.share_address(ui, address_width);
                self.copy_link(ui);
            });
        } else {
            self.share_address(ui, 245.0);
            ui.horizontal_wrapped(|ui| {
                self.copy_link(ui);
                if button(ui, "Предпросмотр", PAPER, true) {
                    self.connect(None);
                }
            });
        }
    }

    fn share_address(&mut self, ui: &mut egui::Ui, width: f32) {
        let selected = self.app.addresses.get(self.address_index);
        ui.scope(|ui| {
            let width = ui.available_width().min(width);
            ui.set_width(width);
            let address = selected.map_or("Нет локального IPv4", String::as_str);
            let label = if width < 187.0 {
                address.trim_start_matches("http://")
            } else {
                address
            };
            egui::ComboBox::from_id_salt("share")
                .width(width)
                .truncate()
                .selected_text(label)
                .show_ui(ui, |ui| {
                    for (index, address) in self.app.addresses.iter().enumerate() {
                        ui.selectable_value(&mut self.address_index, index, address);
                    }
                })
                .response
                .on_hover_text(address);
        });
    }

    fn copy_link(&mut self, ui: &mut egui::Ui) {
        let now = ui.input(|input| input.time);
        let copied = now < self.copied_until;
        if let Some(address) = self.app.addresses.get(self.address_index)
            && button(
                ui,
                if copied {
                    "Скопировано"
                } else {
                    "Копировать"
                },
                if copied { LIME } else { PAPER },
                true,
            )
        {
            ui.ctx().copy_text(address.clone());
            self.copied_until = now + 1.4;
        }
    }

    fn source_controls(&mut self, ui: &mut egui::Ui) {
        title(ui, "Источник", "Что увидит зритель", LIME, Icon::Screen);
        let Some(sources) = &self.sources else {
            ui.label("Загрузка источников…");
            return;
        };
        let first = sources.monitors.first().map_or(0, |monitor| monitor.id);
        let source_types = [
            ("Монитор", stream::Source::Monitor { id: first }),
            (
                "Окно / игра",
                stream::Source::Window {
                    id: sources.windows.first().map_or(0, |window| window.id),
                },
            ),
            ("За курсором", stream::Source::Cursor),
            (
                "Несколько",
                stream::Source::Monitors {
                    ids: sources.monitors.iter().map(|monitor| monitor.id).collect(),
                },
            ),
        ];
        let mut select = |ui: &mut egui::Ui, (label, source): (&str, stream::Source)| {
            let selected =
                std::mem::discriminant(&source) == std::mem::discriminant(&self.settings.source);
            if button(ui, label, if selected { LIME } else { PAPER }, true) && !selected {
                self.settings.source = source;
            }
        };
        ui.columns(2, |columns| {
            for (index, option) in source_types.into_iter().enumerate() {
                let column = &mut columns[index % 2];
                column.spacing_mut().interact_size.x = column.available_width();
                select(column, option);
            }
        });
        if self.app.diagnostics {
            select(ui, ("Тестовый сигнал", stream::Source::Test));
        }
        ui.add_space(8.0);
        match &mut self.settings.source {
            stream::Source::Monitor { id } => choices(
                ui,
                "monitor",
                id,
                sources
                    .monitors
                    .iter()
                    .map(|monitor| (monitor.id, monitor.name.clone())),
            ),
            stream::Source::Window { id } => choices(
                ui,
                "window",
                id,
                sources
                    .windows
                    .iter()
                    .map(|window| (window.id, window.name.clone())),
            ),
            stream::Source::Monitors { ids } => {
                for monitor in &sources.monitors {
                    let mut selected = ids.contains(&monitor.id);
                    if ui.checkbox(&mut selected, &monitor.name).changed() {
                        if selected {
                            ids.push(monitor.id);
                        } else {
                            ids.retain(|id| *id != monitor.id);
                        }
                    }
                }
            }
            stream::Source::Cursor => {
                ui.label("Монитор переключается при переходе курсора.");
            }
            stream::Source::Test => {
                ui.label("Тестовое изображение и две звуковые дорожки.");
            }
        }
    }

    fn quality_controls(&mut self, ui: &mut egui::Ui) {
        title(
            ui,
            "Качество и буфер",
            "Разрешение, FPS, битрейт и запас",
            PURPLE,
            Icon::Bolt,
        );
        ui.columns(2, |columns| {
            columns[0].vertical_centered_justified(|ui| {
                ui.label(bold("Разрешение", 13.0));
                choices(
                    ui,
                    "height",
                    &mut self.settings.height,
                    [
                        (720, "HD · 720p"),
                        (1080, "Full HD · 1080p"),
                        (1440, "QHD · 1440p"),
                        (2160, "4K · 2160p"),
                    ],
                );
                ui.label(bold("Видео, Мбит/с", 13.0));
                ui.add(
                    egui::DragValue::new(&mut self.settings.video_mbps)
                        .range(1.0..=stream::MAX_VIDEO_MBPS)
                        .speed(0.1)
                        .max_decimals(1),
                );
            });
            columns[1].vertical_centered_justified(|ui| {
                ui.label(bold("Кадров в секунду", 13.0));
                choices(
                    ui,
                    "fps",
                    &mut self.settings.fps,
                    [
                        (30, "30 FPS"),
                        (60, "60 FPS"),
                        (120, "120 FPS"),
                        (200, "200 FPS"),
                    ],
                );
                ui.label(bold("Кодировщик", 13.0));
                choices(
                    ui,
                    "encoder",
                    &mut self.settings.encoder,
                    [
                        ("auto", "Автоматически"),
                        ("nvenc", "NVIDIA NVENC"),
                        ("qsv", "Intel Quick Sync"),
                        ("amf", "AMD AMF"),
                        ("software", "Процессор · x264"),
                    ]
                    .map(|(value, label)| (value.to_owned(), label)),
                );
            });
        });
        ui.horizontal_wrapped(|ui| {
            if ui.available_width() < 300.0 {
                ui.spacing_mut().slider_width = 85.0;
            }
            ui.label(bold("Буфер зрителей", 13.0));
            let response = ui.add(
                egui::Slider::new(&mut self.settings.buffer_ms, 100..=5000)
                    .trailing_fill(true)
                    .suffix(" мс")
                    .step_by(50.0),
            );
            if response.changed()
                && let Some(session) = self.app.current()
                && let Err(error) = session.set_buffer(self.settings.buffer_ms)
            {
                self.notice = error.to_string();
            }
            if response.drag_stopped() || response.lost_focus() {
                save_settings(&self.settings);
            }
        });
        ui.checkbox(
            &mut self.settings.auto,
            "Подбирать качество по замерам сети",
        );
    }

    fn audio_controls(&mut self, ui: &mut egui::Ui) {
        title(ui, "Звук", "Системный звук и микрофон", PINK, Icon::Sound);
        let Some(sources) = &self.sources else {
            return;
        };
        ui.columns(2, |columns| {
            columns[0].vertical_centered_justified(|ui| {
                device(
                    ui,
                    "Системный звук",
                    &mut self.settings.system,
                    &mut self.settings.system_kbps,
                    &sources.outputs,
                    64,
                    320,
                )
            });
            columns[1].vertical_centered_justified(|ui| {
                device(
                    ui,
                    "Микрофон",
                    &mut self.settings.mic,
                    &mut self.settings.mic_kbps,
                    &sources.microphones,
                    32,
                    192,
                )
            });
        });
        if let Some(error) = &sources.audio_error {
            ui.colored_label(Color32::DARK_RED, error);
        }
    }

    fn watch(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let connected = self.surface_url.is_some();
        let compact = ui.ctx().content_rect().width() < COMPACT_WIDTH;
        if connected {
            ui.label(bold("Просмотр эфира", 27.0));
        } else {
            panel(PURPLE).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    tile(ui, Icon::Play, PAPER);
                    ui.label(bold("Просмотр", if compact { 29.0 } else { 43.0 }));
                });
            });
            ui.add_space(13.0);
        }
        let connect_controls = |ui: &mut egui::Ui, app: &mut Desktop| {
            ui.label(bold("Адрес ведущего", 14.0));
            let submitted = ui
                .add(
                    egui::TextEdit::singleline(&mut app.watch_target)
                        .hint_text("192.168.1.15:42040")
                        .desired_width(ui.available_width().min(225.0)),
                )
                .lost_focus()
                && ui.input(|input| input.key_pressed(egui::Key::Enter));
            ui.horizontal_wrapped(|ui| {
                if button(ui, "Подключиться", YELLOW, true) || submitted {
                    let target = app.watch_target.clone();
                    app.connect(Some(&target));
                }
                let label = if app.searching {
                    "Поиск…"
                } else {
                    "Найти устройства"
                };
                if button(ui, label, PAPER, !app.searching) {
                    app.discover();
                }
            });
        };
        if connected && compact {
            ui.collapsing("Сменить ведущего", |ui| {
                connect_controls(ui, self)
            });
        } else if connected {
            connect_controls(ui, self);
        } else {
            folder(ui, LIME, |ui| connect_controls(ui, self));
            if self.surface_url.is_none() {
                egui::ScrollArea::vertical()
                    .id_salt("watch-peers")
                    .show(ui, |ui| {
                        for peer in self.peers.clone() {
                            ui.add_space(5.0);
                            panel(PAPER).show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal_wrapped(|ui| {
                                    if button(
                                        ui,
                                        &peer.name,
                                        if peer.live { LIME } else { PAPER },
                                        true,
                                    ) {
                                        self.watch_target = peer.url.clone();
                                        self.connect(Some(&peer.url));
                                    }
                                    ui.label(peer.url);
                                });
                            });
                        }
                    });
            }
        }
        if self.surface_url.is_none() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            if button(ui, "Отключиться", PINK, true) {
                self.close_surface();
                self.set_fullscreen(ui.ctx(), false);
            }
            if button(ui, "Полный экран", YELLOW, self.surface.is_some()) {
                self.set_fullscreen(ui.ctx(), true);
            }
            ui.label(bold(&self.viewer.name, 14.0));
            ui.label(&self.viewer.state);
            ui.label(&self.viewer.reserve);
        });
        if self.surface_url.is_none() {
            return;
        }
        if self.viewer.can_control
            && let Some(surface) = &self.surface
        {
            ui.horizontal_wrapped(|ui| {
                let waiting = self.viewer.requesting;
                let enabled = self.viewer.controlling;
                let label = if enabled {
                    "Завершить управление"
                } else if waiting {
                    "Отменить запрос"
                } else {
                    "Управление"
                };
                if button(ui, label, if enabled { LIME } else { PURPLE }, true) {
                    let _ = surface.evaluate_script("window.nativeControl?.()");
                    let _ = surface.focus();
                }
                if enabled {
                    ui.label("Ctrl+Shift+F12");
                } else {
                    ui.label(&self.viewer.control);
                }
            });
        }
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::Slider::new(&mut self.volume[0], 0..=100)
                    .trailing_fill(true)
                    .text("Компьютер")
                    .suffix("%"),
            );
            ui.add(
                egui::Slider::new(&mut self.volume[1], 0..=100)
                    .trailing_fill(true)
                    .text("Микрофон")
                    .suffix("%"),
            );
        });
        if !self.viewer.outputs.is_empty() {
            choices(
                ui,
                "sink",
                &mut self.sink,
                self.viewer.outputs.iter().cloned(),
            );
        }
        if !self.notice.is_empty() {
            ui.label(&self.notice);
        }
        let rect = panel(INK)
            .inner_margin(2)
            .show(ui, |ui| {
                ui.allocate_space(ui.available_size().max(egui::vec2(4.0, 4.0)))
                    .1
            })
            .inner;
        self.show_surface(ui.ctx(), frame, rect);
    }

    fn show_surface(&mut self, ctx: &egui::Context, frame: &eframe::Frame, rect: egui::Rect) {
        let scale = ctx.pixels_per_point();
        if self.surface.is_none() {
            let Some(url) = self.surface_url.clone() else {
                return;
            };
            let prefix = format!("{}/watch?", self.origin);
            let tx = self.sender.clone();
            let repaint = ctx.clone();
            let browser = WebViewBuilder::new_with_web_context(&mut self.web_context)
                .with_url(&url)
                .with_bounds(surface_bounds(rect, scale))
                .with_navigation_handler(move |candidate| candidate.starts_with(&prefix))
                .with_ipc_handler(move |request| {
                    if request.body().len() < 8192
                        && let Ok(message) = serde_json::from_str(request.body())
                    {
                        let event = match message {
                            ViewerMessage::State(state) => Event::Viewer(state),
                            ViewerMessage::Control { action } => Event::ViewerAction(action),
                        };
                        let _ = tx.send(event);
                        repaint.request_repaint();
                    }
                })
                .with_additional_browser_args("--autoplay-policy=no-user-gesture-required");
            match browser.build_as_child(frame) {
                Ok(surface) => self.surface = Some(surface),
                Err(error) => {
                    self.notice =
                        format!("Не удалось открыть встроенный проигрыватель WebView2: {error}");
                    self.close_surface();
                }
            }
        }
        if let Some(surface) = &self.surface {
            let _ = surface.set_visible(true);
            if self.surface_rect != Some(rect) || self.surface_scale != scale {
                if let Err(error) = surface.set_bounds(surface_bounds(rect, scale)) {
                    self.notice = error.to_string();
                }
                self.surface_rect = Some(rect);
                self.surface_scale = scale;
            }
            if !self.viewer.state.is_empty()
                && self.viewer_fullscreen != Some(self.fullscreen)
                && surface
                    .evaluate_script(&format!("window.nativeFullscreen?.({})", self.fullscreen))
                    .is_ok()
            {
                self.viewer_fullscreen = Some(self.fullscreen);
            }
            let values = (self.volume[0], self.volume[1], self.sink.clone());
            if !self.viewer.state.is_empty() && self.viewer_values.as_ref() != Some(&values) {
                let sink = serde_json::to_string(&values.2).unwrap_or_default();
                let script = format!(
                    "window.nativePlayback?.({}, {}, {sink})",
                    values.0, values.1
                );
                if surface.evaluate_script(&script).is_ok() {
                    self.viewer_values = Some(values);
                }
            }
        }
    }

    fn network(&mut self, ui: &mut egui::Ui) {
        let compact = ui.ctx().content_rect().width() < COMPACT_WIDTH;
        panel(LIME).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                tile(ui, Icon::Network, PAPER);
                ui.label(bold("Устройства в сети", if compact { 22.0 } else { 43.0 }));
            });
            ui.horizontal_wrapped(|ui| {
                if button(
                    ui,
                    if self.searching {
                        "Поиск…"
                    } else {
                        "Найти устройства"
                    },
                    PAPER,
                    !self.searching && !self.measuring,
                ) {
                    self.discover();
                }
                let label = if self.measuring {
                    "Выполняется замер…"
                } else {
                    "Замерить все"
                };
                if button(ui, label, YELLOW, !self.measuring && !self.searching) {
                    self.measure(self.peers.iter().map(|peer| peer.url.clone()).collect());
                }
            });
        });
        ui.add_space(12.0);
        folder(ui, PURPLE, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(bold("Замер по IPv4 и порту", 14.0));
                ui.add(
                    egui::TextEdit::singleline(&mut self.test_target)
                        .hint_text("192.168.1.15:42040")
                        .desired_width(175.0),
                );
                if button(ui, "Замерить", PAPER, !self.measuring && !self.searching) {
                    self.measure(vec![self.test_target.clone()]);
                }
            });
        });
        if !self.notice.is_empty() {
            ui.label(&self.notice);
        }
        egui::ScrollArea::vertical()
            .id_salt("network-peers")
            .show(ui, |ui| self.network_results(ui));
    }

    fn network_results(&mut self, ui: &mut egui::Ui) {
        let measured = self.app.lan.peers.lock().unwrap().clone();
        let mut rows: std::collections::BTreeMap<_, _> = measured
            .keys()
            .map(|url| (url.clone(), url.clone()))
            .collect();
        rows.extend(
            self.peers
                .iter()
                .map(|peer| (peer.url.clone(), peer.name.clone())),
        );
        for (url, name) in rows {
            ui.add_space(8.0);
            panel(PAPER).show(ui, |ui| {
                ui.label(bold(name, 19.0));
                ui.label(&url);
                if let Some(info) = measured.get(&url) {
                    ui.label(format!(
                        "К зрителю {:.1} Мбит/с · обратно {:.1} Мбит/с · RTT {:.1} мс",
                        info.upload_mbps, info.download_mbps, info.rtt_ms
                    ));
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Учесть, Мбит/с");
                        let mut value = info.budget().clamp(1.0, 100_000.0);
                        let changed = ui
                            .push_id(&url, |ui| {
                                ui.add(
                                    egui::DragValue::new(&mut value)
                                        .range(1.0..=100_000.0)
                                        .speed(0.5)
                                        .max_decimals(1),
                                )
                            })
                            .inner
                            .changed();
                        if changed
                            || (info.override_mbps.is_some()
                                && button(ui, "Вернуть замер", PAPER, true))
                        {
                            if let Some(stored) = self.app.lan.peers.lock().unwrap().get_mut(&url) {
                                stored.override_mbps = changed.then_some(value);
                            }
                        }
                    });
                }
                if url.starts_with("http://")
                    && button(ui, "Замерить", PAPER, !self.measuring && !self.searching)
                {
                    self.measure(vec![url.clone()]);
                }
            });
        }
    }
}

impl eframe::App for Desktop {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.events(ctx);
        if self.fullscreen && ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.set_fullscreen(ctx, false);
        }
        if self.fullscreen {
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(Color32::BLACK))
                .show(ctx, |ui| self.show_surface(ctx, frame, ui.max_rect()));
            return;
        }
        self.navigation(ctx);
        self.host_control(ctx);
        let compact = ctx.content_rect().width() < COMPACT_WIDTH;
        if self.page != Page::Watch
            && let Some(surface) = &self.surface
        {
            let _ = surface.set_visible(false);
        }
        if let Some(release) = self.release.clone() {
            egui::TopBottomPanel::top("update")
                .frame(panel(LIME))
                .show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("Доступна версия {}", release.version));
                        ui.hyperlink_to("GitHub Releases", update::RELEASES_PAGE);
                        let label = if self.installing {
                            "Скачивание…"
                        } else {
                            "Установить и перезапустить"
                        };
                        if button(ui, label, PAPER, !self.installing) {
                            self.installing = true;
                            let sender = self.sender.clone();
                            self.runtime.spawn(async move {
                                let _ =
                                    sender.send(Event::Updating(update::install(&release).await));
                            });
                        }
                    });
                });
        }
        let summary = if self.page == Page::Broadcast {
            let current = self.app.current().map(|session| session.summary());
            egui::TopBottomPanel::bottom("stream-actions")
                .frame(
                    egui::Frame::new()
                        .fill(PAPER)
                        .inner_margin(egui::Margin::symmetric(if compact { 12 } else { 22 }, 10))
                        .stroke(egui::Stroke::new(2.0_f32, INK)),
                )
                .show(ctx, |ui| self.broadcast_actions(ui, current.as_ref()));
            current
        } else {
            None
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(CANVAS).inner_margin(if compact {
                egui::Margin::symmetric(12, 10)
            } else {
                egui::Margin::symmetric(22, 16)
            }))
            .show(ctx, |ui| {
                if self.page == Page::Watch {
                    self.watch(ui, frame);
                } else {
                    match self.page {
                        Page::Broadcast if compact => self.broadcast(ui, summary.as_ref()),
                        Page::Broadcast => {
                            egui::ScrollArea::vertical()
                                .show(ui, |ui| self.broadcast(ui, summary.as_ref()));
                        }
                        Page::Network => self.network(ui),
                        Page::Watch => unreachable!(),
                    }
                }
                if !self.notice.is_empty() && self.page == Page::Watch && self.surface_url.is_none()
                {
                    ui.label(&self.notice);
                }
            });
        ctx.request_repaint_after(Duration::from_millis(150));
    }
}

fn surface_bounds(rect: egui::Rect, scale: f32) -> wry::Rect {
    wry::Rect {
        position: wry::dpi::PhysicalPosition::new(
            (rect.left() * scale).round() as i32,
            (rect.top() * scale).round() as i32,
        )
        .into(),
        size: wry::dpi::PhysicalSize::new(
            (rect.width() * scale).round() as u32,
            (rect.height() * scale).round() as u32,
        )
        .into(),
    }
}

fn choices<T: Clone + PartialEq>(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut T,
    options: impl IntoIterator<Item = (T, impl Into<String>)>,
) {
    let options: Vec<_> = options
        .into_iter()
        .map(|(option, label)| (option, label.into()))
        .collect();
    let selected = options
        .iter()
        .find(|(option, _)| option == value)
        .map_or("Выберите", |(_, label)| label);
    let mut combo = egui::ComboBox::from_id_salt(id);
    if ui.ctx().content_rect().width() < COMPACT_WIDTH {
        combo = combo.width(ui.available_width()).truncate();
    }
    combo
        .selected_text(selected)
        .show_ui(ui, |ui| {
            for (option, label) in &options {
                ui.selectable_value(value, option.clone(), label);
            }
        })
        .response
        .on_hover_text(selected);
}

fn device(
    ui: &mut egui::Ui,
    title: &str,
    id: &mut Option<String>,
    bitrate: &mut u32,
    devices: &[platform::Device],
    min: u32,
    max: u32,
) {
    ui.label(title);
    let options = [
        (None, "Выключен".into()),
        (Some("default".into()), "По умолчанию в Windows".into()),
    ]
    .into_iter()
    .chain(
        devices
            .iter()
            .map(|device| (Some(device.id.clone()), device.name.clone())),
    );
    choices(ui, title, id, options);
    ui.add(
        egui::DragValue::new(bitrate)
            .range(min..=max)
            .suffix(" кбит/с"),
    );
}

fn config_path() -> Option<PathBuf> {
    let folder = std::env::var_os("LANSCREENRUST_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA").map(|path| PathBuf::from(path).join("LanScreenRust"))
        })?;
    Some(folder.join("settings.json"))
}

fn load_settings() -> Option<stream::Settings> {
    serde_json::from_slice(&std::fs::read(config_path()?).ok()?).ok()
}

fn save_settings(settings: &stream::Settings) {
    if let Some(path) = config_path()
        && let Some(parent) = path.parent()
        && std::fs::create_dir_all(parent).is_ok()
        && let Ok(data) = serde_json::to_vec_pretty(settings)
    {
        let _ = std::fs::write(path, data);
    }
}
