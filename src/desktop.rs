use crate::{ApiError, App, lan, platform, stream, update};
use axum::{Json, extract::State};
use eframe::egui::{self, Color32, RichText};
use serde::Deserialize;
use std::{path::PathBuf, sync::mpsc, time::Duration};
use wry::{WebView, WebViewBuilder, WebViewBuilderExtWindows};

const INK: Color32 = Color32::from_rgb(23, 22, 21);
const PAPER: Color32 = Color32::from_rgb(255, 252, 245);
const CANVAS: Color32 = Color32::from_rgb(245, 239, 228);
const YELLOW: Color32 = Color32::from_rgb(255, 211, 44);
const LIME: Color32 = Color32::from_rgb(215, 237, 121);
const PURPLE: Color32 = Color32::from_rgb(182, 161, 251);
const PINK: Color32 = Color32::from_rgb(255, 151, 182);

pub fn run(app: App, url: String) -> eframe::Result<()> {
    let runtime = tokio::runtime::Handle::current();
    eframe::run_native(
        "LanScreenRust",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1080.0, 800.0])
                .with_min_inner_size([760.0, 570.0]),
            ..Default::default()
        },
        Box::new(move |creation| {
            let mut visuals = egui::Visuals::light();
            visuals.panel_fill = CANVAS;
            visuals.window_fill = PAPER;
            visuals.override_text_color = Some(INK);
            visuals.selection.bg_fill = PURPLE;
            creation.egui_ctx.set_visuals(visuals);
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

enum Event {
    Sources(platform::Sources),
    Peers(Result<Vec<lan::Peer>, ApiError>),
    Measured(Result<(), ApiError>),
    Started(Result<(), ApiError>),
    Viewer(ViewerState),
    Checked(Result<Option<update::Release>, String>),
    Updating(Result<(), String>),
}

#[derive(Default, Deserialize)]
struct ViewerState {
    name: String,
    state: String,
    reserve: String,
    outputs: Vec<(String, String)>,
}

struct Desktop {
    app: App,
    runtime: tokio::runtime::Handle,
    origin: String,
    sender: mpsc::Sender<Event>,
    events: mpsc::Receiver<Event>,
    page: Page,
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
    watch_target: String,
    surface_url: Option<String>,
    surface: Option<WebView>,
    web_context: wry::WebContext,
    surface_rect: Option<egui::Rect>,
    surface_scale: f32,
    viewer: ViewerState,
    viewer_values: Option<(u8, u8, String)>,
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
            sources: None,
            refreshing: false,
            starting: false,
            notice: String::new(),
            peers: Vec::new(),
            searching: false,
            measuring: false,
            test_target: String::new(),
            address_index: 0,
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
        self.viewer = ViewerState::default();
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
        egui::TopBottomPanel::top("navigation")
            .frame(panel(PAPER).inner_margin(12))
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.heading(RichText::new("LanScreenRust").strong().size(22.0));
                    ui.add_space(16.0);
                    for (page, label) in [
                        (Page::Broadcast, "Трансляция"),
                        (Page::Watch, "Просмотр"),
                        (Page::Network, "Сеть"),
                    ] {
                        if button(
                            ui,
                            label,
                            if self.page == page { YELLOW } else { PAPER },
                            true,
                        ) {
                            self.page = page;
                            self.notice.clear();
                            if page != Page::Broadcast && self.peers.is_empty() && !self.searching {
                                self.discover();
                            }
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if self.checking {
                            "Проверка…"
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
                        ui.small(format!("v{}", env!("CARGO_PKG_VERSION")));
                    });
                });
            });
    }

    fn broadcast(&mut self, ui: &mut egui::Ui) {
        let current = self.app.current();
        let summary = current.as_ref().map(|session| session.summary());
        panel(YELLOW).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new(match summary.as_ref().map(|summary| summary.state) {
                    Some("live") => "● В эфире",
                    Some("starting") => "● Запускаем захват",
                    Some("error") => "Ошибка захвата",
                    _ => "Локальная сеть",
                })
                .strong(),
            );
            ui.heading(RichText::new("Трансляция экрана.").size(46.0).strong());
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.label("Ссылка для зрителей");
                let selected = self.app.addresses.get(self.address_index);
                egui::ComboBox::from_id_salt("share")
                    .width(225.0)
                    .selected_text(selected.map_or("Нет локального IPv4", String::as_str))
                    .show_ui(ui, |ui| {
                        for (index, address) in self.app.addresses.iter().enumerate() {
                            ui.selectable_value(&mut self.address_index, index, address);
                        }
                    });
                if let Some(address) = self.app.addresses.get(self.address_index)
                    && button(ui, "Копировать", PAPER, true)
                {
                    ui.ctx().copy_text(address.clone());
                }
                if button(ui, "Предпросмотр", PAPER, true) {
                    self.connect(None);
                }
            });
        });
        ui.add_space(14.0);
        ui.horizontal_wrapped(|ui| {
            ui.heading("Настройки эфира");
            if button(ui, "Обновить источники", PAPER, !self.refreshing) {
                self.refresh_sources();
            }
        });
        ui.add_space(8.0);
        ui.columns(2, |columns| {
            panel(PAPER).show(&mut columns[0], |ui| self.source_controls(ui));
            panel(PAPER).show(&mut columns[1], |ui| self.quality_controls(ui));
        });
        ui.add_space(12.0);
        panel(PAPER).show(ui, |ui| self.audio_controls(ui));
        ui.add_space(13.0);
        ui.horizontal_wrapped(|ui| {
            let label = if summary.as_ref().is_some_and(|s| s.state != "error") {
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
            if let Some(summary) = &summary {
                if button(ui, "Завершить", PINK, !self.starting)
                    && let Some(session) = self.app.session.lock().unwrap().take()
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
                    if let (Some(capture), Some(encoder), Some(fps)) =
                        (&summary.capture, &summary.encoder, summary.encoded_fps)
                    {
                        ui.label(format!("{capture} / {encoder} · на выходе {fps:.0} FPS"));
                    }
                }
            }
        });
        if let Some(summary) = summary {
            if let Some(error) = summary.error {
                ui.colored_label(Color32::DARK_RED, error);
            }
            for warning in summary.warnings {
                ui.colored_label(Color32::DARK_RED, warning);
            }
        }
    }

    fn source_controls(&mut self, ui: &mut egui::Ui) {
        title(ui, "Источник", LIME);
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
            ("Тестовый сигнал", stream::Source::Test),
        ];
        ui.horizontal_wrapped(|ui| {
            for (label, source) in source_types {
                if matches!(source, stream::Source::Test) && !self.app.diagnostics {
                    continue;
                }
                let selected = std::mem::discriminant(&source)
                    == std::mem::discriminant(&self.settings.source);
                if button(ui, label, if selected { LIME } else { PAPER }, true) && !selected {
                    self.settings.source = source;
                }
            }
        });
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
        title(ui, "Качество и буфер", PURPLE);
        egui::Grid::new("quality")
            .num_columns(2)
            .spacing([12.0, 9.0])
            .show(ui, |ui| {
                ui.label("Разрешение");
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
                ui.end_row();
                ui.label("Кадров в секунду");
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
                ui.end_row();
                ui.label("Видео, Мбит/с");
                ui.add(
                    egui::DragValue::new(&mut self.settings.video_mbps)
                        .range(1.0..=stream::MAX_VIDEO_MBPS)
                        .speed(0.1)
                        .max_decimals(1),
                );
                ui.end_row();
                ui.label("Кодировщик");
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
                ui.end_row();
                ui.label("Буфер зрителей");
                let response = ui.add(
                    egui::Slider::new(&mut self.settings.buffer_ms, 100..=5000)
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
                ui.end_row();
            });
        ui.checkbox(
            &mut self.settings.auto,
            "Подбирать качество по замерам сети",
        );
    }

    fn audio_controls(&mut self, ui: &mut egui::Ui) {
        title(ui, "Звук", PINK);
        let Some(sources) = &self.sources else {
            return;
        };
        ui.columns(2, |columns| {
            device(
                &mut columns[0],
                "Системный звук",
                &mut self.settings.system,
                &mut self.settings.system_kbps,
                &sources.outputs,
                64,
                320,
            );
            device(
                &mut columns[1],
                "Микрофон",
                &mut self.settings.mic,
                &mut self.settings.mic_kbps,
                &sources.microphones,
                32,
                192,
            );
        });
        if let Some(error) = &sources.audio_error {
            ui.colored_label(Color32::DARK_RED, error);
        }
    }

    fn watch(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        if !self.fullscreen {
            ui.heading(RichText::new("Просмотр эфира.").size(34.0).strong());
            ui.horizontal_wrapped(|ui| {
                ui.label("Адрес ведущего");
                let submitted = ui
                    .add(
                        egui::TextEdit::singleline(&mut self.watch_target)
                            .hint_text("192.168.1.15:42040")
                            .desired_width(225.0),
                    )
                    .lost_focus()
                    && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if button(ui, "Подключиться", YELLOW, true) || submitted {
                    let target = self.watch_target.clone();
                    self.connect(Some(&target));
                }
                if button(ui, "Найти устройства", PAPER, !self.searching) {
                    self.discover();
                }
            });
            if self.surface_url.is_none() {
                for peer in self.peers.clone() {
                    ui.horizontal_wrapped(|ui| {
                        if button(ui, &peer.name, if peer.live { LIME } else { PAPER }, true) {
                            self.watch_target = peer.url.clone();
                            self.connect(Some(&peer.url));
                        }
                        ui.label(peer.url);
                    });
                }
            }
        }
        if self.surface_url.is_none() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            if button(ui, "Отключиться", PINK, true) {
                self.close_surface();
                self.fullscreen = false;
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            }
            let label = if self.fullscreen {
                "Выйти из полного экрана"
            } else {
                "Полный экран"
            };
            if button(ui, label, PAPER, self.surface_url.is_some()) {
                self.fullscreen = !self.fullscreen;
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
            }
            ui.label(&self.viewer.name);
            ui.label(&self.viewer.state);
            ui.label(&self.viewer.reserve);
        });
        if self.surface_url.is_none() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::Slider::new(&mut self.volume[0], 0..=100)
                    .text("Компьютер")
                    .suffix("%"),
            );
            ui.add(
                egui::Slider::new(&mut self.volume[1], 0..=100)
                    .text("Микрофон")
                    .suffix("%"),
            );
            choices(
                ui,
                "sink",
                &mut self.sink,
                self.viewer.outputs.iter().cloned(),
            );
        });
        if !self.notice.is_empty() {
            ui.label(&self.notice);
        }
        let rect = ui
            .allocate_space(ui.available_size().max(egui::vec2(4.0, 4.0)))
            .1;
        let scale = ui.ctx().pixels_per_point();
        if self.surface.is_none() {
            let url = self.surface_url.clone().unwrap();
            let prefix = format!("{}/watch?", self.origin);
            let tx = self.sender.clone();
            let browser = WebViewBuilder::new_with_web_context(&mut self.web_context)
                .with_url(&url)
                .with_bounds(surface_bounds(rect, scale))
                .with_navigation_handler(move |candidate| candidate.starts_with(&prefix))
                .with_ipc_handler(move |request| {
                    if request.body().len() < 8192
                        && let Ok(state) = serde_json::from_str(request.body())
                    {
                        let _ = tx.send(Event::Viewer(state));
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
        panel(LIME).show(ui, |ui| {
            ui.heading(RichText::new("Устройства в сети.").size(40.0).strong());
            ui.horizontal_wrapped(|ui| {
                if button(
                    ui,
                    "Найти устройства",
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
        ui.horizontal_wrapped(|ui| {
            ui.label("Замер по IPv4 и порту");
            ui.text_edit_singleline(&mut self.test_target);
            if button(ui, "Замерить", PAPER, !self.measuring && !self.searching) {
                self.measure(vec![self.test_target.clone()]);
            }
        });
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
                ui.heading(name);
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
        if !self.fullscreen {
            self.navigation(ctx);
        }
        if self.page != Page::Watch
            && let Some(surface) = &self.surface
        {
            let _ = surface.set_visible(false);
        }
        if self.fullscreen && ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.fullscreen = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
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
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(CANVAS).inner_margin(18))
            .show(ctx, |ui| {
                if self.page == Page::Watch {
                    self.watch(ui, frame);
                } else {
                    egui::ScrollArea::vertical().show(ui, |ui| match self.page {
                        Page::Broadcast => self.broadcast(ui),
                        Page::Network => self.network(ui),
                        Page::Watch => unreachable!(),
                    });
                }
                if !self.notice.is_empty()
                    && (self.page != Page::Watch || self.surface_url.is_none())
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
    egui::ComboBox::from_id_salt(id)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            for (option, label) in options {
                ui.selectable_value(value, option, label);
            }
        });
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

fn panel(fill: Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .inner_margin(14)
        .outer_margin(3)
        .corner_radius(12)
        .stroke(egui::Stroke::new(2.0_f32, INK))
        .shadow(egui::Shadow {
            offset: [4, 4],
            blur: 0,
            spread: 0,
            color: INK,
        })
}

fn title(ui: &mut egui::Ui, text: &str, color: Color32) {
    ui.label(
        RichText::new(text)
            .size(18.0)
            .strong()
            .background_color(color),
    );
    ui.add_space(8.0);
}

fn button(ui: &mut egui::Ui, text: &str, color: Color32, enabled: bool) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).strong())
            .fill(color)
            .corner_radius(6)
            .min_size(egui::vec2(0.0, 28.0))
            .stroke(egui::Stroke::new(1.5_f32, INK)),
    )
    .clicked()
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
