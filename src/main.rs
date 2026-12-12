//! Aqara G4 for Windows — Rust UI (egui/eframe).
//! Layout per Council spec: small login window; main window with ONE
//! bottom control bar; info panel; PiP (placeholder in main window);
//! fullscreen video with overlay bar; tray with autostart settings.
//! Video pipeline: stream thread (AUTH/STREAM_START/SESSION_START/
//! SET_QUALITY) -> openh264 decode -> egui texture; AAC -> cpal.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use aqara_g4::aqara::commands::Quality;
use aqara_g4::media::AudioOutput;
use aqara_g4::platform::{self, AutostartMode};
use aqara_g4::settings::Settings;
use aqara_g4::stream::{self, Device, StreamConfig, StreamEvent, StreamHandle};
use aqara_g4::update::{self, PreparedUpdate, UpdateEvent};
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use eframe::egui;

/// Cloud background worker: read-only device panel + event polling
/// every 10 s with Windows notifications (no push in the unofficial
/// API — M-031). First poll is a silent baseline, as in Python.
enum CloudCmd {
    Panel(String, serde_json::Value),
}

enum CloudMsg {
    Panel(Vec<String>, Vec<String>),
    Notify(String, String),
    History(Vec<String>),
}

fn spawn_cloud_worker(
    region: String,
    email: String,
    password: String,
    devices: Vec<(String, String)>,
) -> (Sender<CloudCmd>, Receiver<CloudMsg>) {
    use aqara_g4::aqara::cloud::CloudClient;
    use aqara_g4::panel;
    let (cmd_tx, cmd_rx) = channel::<CloudCmd>();
    let (msg_tx, msg_rx) = channel::<CloudMsg>();
    std::thread::spawn(move || {
        let Ok(client) = CloudClient::new(&region) else { return };
        let Ok(tokens) = client.login(&email, &password) else { return };
        let mut token = tokens.token;
        // M-046: history accumulated from cloud polling, persisted.
        let _ = msg_tx.send(CloudMsg::History(aqara_g4::history::format_entries(
            &aqara_g4::history::load(),
        )));
        let fetch_panel = |token: &str, did: &str, base: &serde_json::Value| {
            let detail = client.device_detail(token, did).unwrap_or_default();
            let trait_paths: Vec<&str> = panel::TRAIT_LABELS.iter().map(|(p, _)| *p).collect();
            let traits = client.device_traits(token, did, &trait_paths).unwrap_or_default();
            let setting_rids: Vec<&str> = panel::SETTING_LABELS.iter().map(|(r, _)| *r).collect();
            let settings = client.resources_by_rid(token, did, &setting_rids).unwrap_or_default();
            let event_rids: Vec<&str> = panel::EVENT_RIDS.iter().map(|(r, _)| *r).collect();
            let events = client.resources_by_rid(token, did, &event_rids).unwrap_or_default();
            panel::format_device_panel(base, &detail, &traits, &settings, &events)
        };
        let mut seen: HashMap<(String, String), serde_json::Value> = HashMap::new();
        let mut baseline_done = false;
        let mut fail_streak = 0u32;
        loop {
            // Event poll (all cameras), notify on change after baseline.
            let event_rids: Vec<&str> = panel::EVENT_RIDS.iter().map(|(r, _)| *r).collect();
            let mut any_ok = false;
            for (did, name) in &devices {
                let Ok(mut current) = client.resources_by_rid(&token, did, &event_rids) else {
                    continue;
                };
                any_ok = true;
                if let Ok(traits) = client.device_traits(&token, did, &["2.170.32928"]) {
                    for t in &traits {
                        if let Some(time) = t.get("traitTime").filter(|v| !v.is_null()) {
                            current.insert("button_time".into(), time.clone());
                        }
                    }
                }
                // One physical event changes several rids at once
                // (motion + face + visitor). Collect this poll's
                // changes and toast only the most meaningful text
                // (named face wins); all distinct texts go to history.
                let mut changes: Vec<(u32, String)> = Vec::new();
                for (key, value) in current {
                    let marker = (did.clone(), key.clone());
                    let changed = seen.get(&marker) != Some(&value);
                    let meaningful = !value.is_null()
                        && value.as_str() != Some("")
                        && value.as_str() != Some("0")
                        && value.as_i64() != Some(0);
                    if baseline_done && changed && meaningful {
                        let text = panel::event_notification_text(&key, &value);
                        let priority = panel::event_priority(&key, &text);
                        if !changes.iter().any(|(_, t)| *t == text) {
                            changes.push((priority, text));
                        }
                    }
                    seen.insert(marker, value);
                }
                if !changes.is_empty() {
                    changes.sort_by_key(|(priority, _)| *priority);
                    for (_, text) in &changes {
                        let entries = aqara_g4::history::append(name, text);
                        let _ = msg_tx.send(CloudMsg::History(
                            aqara_g4::history::format_entries(&entries),
                        ));
                    }
                    if let Some((_, best)) = changes.last() {
                        let _ = msg_tx.send(CloudMsg::Notify(name.clone(), best.clone()));
                    }
                }
            }
            baseline_done = true;
            // M-046: token expiry / network loss / sleep-wake — after
            // 3 failed polls (~30 s) log in again from scratch and
            // take a fresh silent baseline.
            if any_ok {
                fail_streak = 0;
            } else {
                fail_streak += 1;
                if fail_streak >= 3 {
                    fail_streak = 0;
                    if let Ok(tokens) = client.login(&email, &password) {
                        token = tokens.token;
                        seen.clear();
                        baseline_done = false;
                    }
                }
            }
            match cmd_rx.recv_timeout(std::time::Duration::from_secs(10)) {
                Ok(CloudCmd::Panel(did, base)) => {
                    let (lines, event_lines) = fetch_panel(&token, &did, &base);
                    let _ = msg_tx.send(CloudMsg::Panel(lines, event_lines));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    });
    (cmd_tx, msg_rx)
}

/// Tray state (Windows): right-click menu with autostart settings,
/// mirroring the Python tray (Открыть / Автозапуск / Режим / Выход).
#[cfg(windows)]
struct TrayState {
    _icon: tray_icon::TrayIcon,
    autostart_item: tray_icon::menu::CheckMenuItem,
    mode_items: Vec<(AutostartMode, tray_icon::menu::CheckMenuItem)>,
}

#[cfg(windows)]
fn build_tray(settings: &Settings) -> Option<TrayState> {
    use tray_icon::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
    let png = image::load_from_memory(include_bytes!("../assets/app.png")).ok()?.into_rgba8();
    let (w, h) = png.dimensions();
    let icon = tray_icon::Icon::from_rgba(png.into_raw(), w, h).ok()?;
    let menu = Menu::new();
    let open = MenuItem::with_id("open", "Открыть", true, None);
    let autostart_item = CheckMenuItem::with_id(
        "autostart",
        "Автозапуск вместе с Windows",
        true,
        settings.autostart_enabled,
        None,
    );
    let mode_menu = Submenu::new("Режим автозапуска", true);
    let mut mode_items = Vec::new();
    for (mode, label) in [
        (AutostartMode::Window, "Окно программы"),
        (AutostartMode::Fullscreen, "Полный экран"),
        (AutostartMode::Pip, "Картинка в картинке"),
    ] {
        let item = CheckMenuItem::with_id(
            format!("mode-{}", mode.arg()),
            label,
            true,
            settings.autostart_mode == mode.arg(),
            None,
        );
        let _ = mode_menu.append(&item);
        mode_items.push((mode, item));
    }
    let quit = MenuItem::with_id("quit", "Выход", true, None);
    let _ = menu.append_items(&[
        &open,
        &PredefinedMenuItem::separator(),
        &autostart_item,
        &mode_menu,
        &PredefinedMenuItem::separator(),
        &quit,
    ]);
    let tray = tray_icon::TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Aqara G4 for Windows")
        .with_icon(icon)
        .build()
        .ok()?;
    Some(TrayState { _icon: tray, autostart_item, mode_items })
}

const INFO_PANEL_WIDTH: f32 = 320.0;

fn main() -> eframe::Result<()> {
    let argv: Vec<String> = std::env::args().collect();
    // Update watchdog (copy of the previous exe in %TEMP%): relaunches
    // the swapped-in version and rolls back if it does not confirm.
    if let Some(code) = update::run_watchdog_if_requested(&argv) {
        std::process::exit(code);
    }
    let autostart_mode = AutostartMode::parse_argv(&argv);
    let settings = Settings::load();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([360.0, 292.0])
            .with_resizable(false)
            .with_title("Aqara G4 for Windows")
            .with_icon(load_app_icon()),
        ..Default::default()
    };
    eframe::run_native(
        "Aqara G4 for Windows",
        options,
        Box::new(move |cc| {
            // Readable dark theme: default egui visuals rendered login
            // fields near-black with invisible text on Windows.
            let mut visuals = egui::Visuals::dark();
            visuals.override_text_color = Some(egui::Color32::from_rgb(230, 237, 243));
            visuals.extreme_bg_color = egui::Color32::from_rgb(13, 17, 23);
            visuals.panel_fill = egui::Color32::from_rgb(22, 27, 34);
            visuals.window_fill = egui::Color32::from_rgb(22, 27, 34);
            visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(33, 38, 45);
            visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(48, 54, 61);
            visuals.widgets.active.bg_fill = egui::Color32::from_rgb(31, 111, 235);
            visuals.selection.bg_fill = egui::Color32::from_rgb(31, 111, 235);
            cc.egui_ctx.set_visuals(visuals);
            Ok(Box::new(App::new(settings, autostart_mode)))
        }),
    )
}

fn load_app_icon() -> egui::IconData {
    let png = image::load_from_memory(include_bytes!("../assets/app.png"))
        .expect("embedded app.png")
        .into_rgba8();
    let (width, height) = png.dimensions();
    egui::IconData { rgba: png.into_raw(), width, height }
}

#[derive(Clone, Copy, PartialEq)]
enum PipEdge { Left, Right, Top, Bottom, TopLeft, TopRight, BottomLeft, BottomRight }

#[derive(Clone, Copy)]
struct PipResize {
    start_pointer: egui::Pos2,
    start_size: egui::Vec2,
    edge: PipEdge,
}

#[derive(PartialEq)]
enum Screen {
    Login,
    Main,
}

struct App {
    settings: Settings,
    screen: Screen,
    password: String,
    status: String,
    muted: bool, // always true at launch (Council)
    pip_open: bool,
    pip_resize: Option<PipResize>,
    pip_aspect_applied: Option<f32>,
    aspect_target: Option<egui::Vec2>,
    fullscreen: bool,
    autostart_mode: Option<AutostartMode>,
    texture: Option<egui::TextureHandle>,
    audio: AudioOutput,
    stream: Option<StreamHandle>,
    devices: Vec<Device>,
    login_rx: Option<Receiver<Result<Vec<Device>, String>>>,
    autologin_pending: bool,
    login_stale: bool,
    stats: String,
    panel_lines: Vec<String>,
    event_lines: Vec<String>,
    history_lines: Vec<String>,
    recording_lines: Vec<String>,
    last_frame: Option<(u32, u32, std::sync::Arc<Vec<u8>>)>,
    recording: bool,
    recording_since: Option<std::time::Instant>,
    cloud_tx: Option<Sender<CloudCmd>>,
    cloud_rx: Option<Receiver<CloudMsg>>,
    update_status: String,
    update_ready: Option<PreparedUpdate>,
    update_rx: Option<Receiver<UpdateEvent>>,
    update_confirm_at: Option<std::time::Instant>,
    #[cfg(windows)]
    tray: Option<TrayState>,
}

impl App {
    fn new(settings: Settings, autostart_mode: Option<AutostartMode>) -> Self {
        let password = if settings.remember {
            platform::load_password(&settings.email).unwrap_or_default()
        } else {
            String::new()
        };
        // Autologin is decided once at startup and fired from poll()
        // on the first frame, not from inside the login UI layout.
        let autologin_pending = settings.autologin
            && settings.remember
            && !settings.email.trim().is_empty()
            && !password.is_empty();
        let initial_status = if settings.autologin
            && settings.remember
            && !settings.email.trim().is_empty()
            && password.is_empty()
        {
            "Сохранённый пароль не найден в Credential Manager — введите пароль,              после входа он сохранится заново."
                .to_string()
        } else {
            String::new()
        };
        Self {
            screen: Screen::Login,
            password,
            status: initial_status,
            muted: true,
            pip_open: false,
            pip_resize: None,
            pip_aspect_applied: None,
            aspect_target: None,
            fullscreen: false,
            autostart_mode,
            texture: None,
            audio: AudioOutput::new(settings.volume),
            stream: None,
            devices: Vec::new(),
            login_rx: None,
            autologin_pending,
            login_stale: false,
            stats: String::new(),
            panel_lines: Vec::new(),
            event_lines: Vec::new(),
            history_lines: Vec::new(),
            recording_lines: aqara_g4::history::list_recordings(),
            last_frame: None,
            recording: false,
            recording_since: None,
            cloud_tx: None,
            cloud_rx: None,
            // Rollback notice from the watchdog wins the first status;
            // otherwise the silent startup check reports in «Информация».
            update_status: update::take_notice().unwrap_or_else(|| {
                format!("Версия {}. Проверка обновлений при старте…", update::CURRENT_VERSION)
            }),
            update_ready: None,
            update_rx: update::spawn_check(false),
            // If we are the freshly swapped-in version, confirm after
            // ~5 s of running so the watchdog drops the old exe.
            update_confirm_at: update::pending_confirmation()
                .map(|_| std::time::Instant::now() + std::time::Duration::from_secs(5)),
            #[cfg(windows)]
            tray: build_tray(&settings),
            settings,
        }
    }

    fn login_ui(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(egui::Color32::from_rgb(22, 27, 34)))
            .show(ctx, |ui| {
                // Centered column; no in-window title (it is in the
                // window title bar — Council feedback M-042).
                let avail = ui.max_rect();
                let width = (avail.width() - 32.0).max(200.0);
                let rect = egui::Rect::from_min_size(
                    avail.min + egui::vec2(16.0, 14.0),
                    egui::vec2(width, avail.height() - 28.0),
                );
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(rect), |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    ui.label("Регион");
                    egui::ComboBox::from_id_salt("region")
                        .selected_text(&self.settings.region)
                        .width(width)
                        .show_ui(ui, |ui| {
                            for r in aqara_g4::aqara::cloud::REGIONS {
                                ui.selectable_value(&mut self.settings.region, r.to_string(), *r);
                            }
                        });
                    ui.label("Почта");
                    let email_changed = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.settings.email)
                                .desired_width(width)
                                .hint_text("email@example.com"),
                        )
                        .changed();
                    ui.label("Пароль");
                    let password_changed = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.password)
                                .password(true)
                                .desired_width(width)
                                .hint_text("Пароль Aqara Home"),
                        )
                        .changed();
                    if email_changed || password_changed {
                        // Editing credentials never submits a login and
                        // never re-triggers autologin; a result already
                        // in flight for the old values is discarded, so
                        // typing cannot surface a stale code 810.
                        self.autologin_pending = false;
                        if self.login_rx.is_some() {
                            self.login_stale = true;
                        }
                        self.status.clear();
                    }
                    // One row (Council feedback M-049): «Запомнить» on the
                    // left, «Автовход» on the right of the same row.
                    ui.horizontal(|ui| {
                        let remember_changed =
                            ui.checkbox(&mut self.settings.remember, "Запомнить").changed();
                        // Autologin only makes sense with remembered
                        // credentials (Python disables it otherwise).
                        if !self.settings.remember {
                            self.settings.autologin = false;
                        }
                        let mut autologin_changed = false;
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                autologin_changed = ui
                                    .add_enabled(
                                        self.settings.remember,
                                        egui::Checkbox::new(
                                            &mut self.settings.autologin,
                                            "Автовход",
                                        ),
                                    )
                                    .changed();
                            },
                        );
                        if remember_changed || autologin_changed {
                            // Persist the choice right away: closing the
                            // window before login must not lose it.
                            if self.settings.remember {
                                self.settings.save();
                            } else {
                                platform::delete_password(&self.settings.email);
                                let mut to_save = self.settings.clone();
                                to_save.email.clear();
                                to_save.autologin = false;
                                to_save.save();
                            }
                        }
                    });
                    ui.add_space(4.0);
                    let logging_in = self.login_rx.is_some();
                    let (btn_rect, btn_resp) = ui.allocate_exact_size(
                        egui::vec2(width, 36.0),
                        if logging_in { egui::Sense::hover() } else { egui::Sense::click() },
                    );
                    let visuals = ui.style().interact(&btn_resp);
                    ui.painter().rect_filled(btn_rect, 6.0, visuals.bg_fill);
                    ui.painter().text(
                        btn_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        if logging_in { "Вход…" } else { "Войти" },
                        egui::FontId::proportional(15.0),
                        visuals.text_color(),
                    );
                    if btn_resp.clicked() && !logging_in {
                        self.autologin_pending = false;
                        self.start_login();
                    }
                    if !self.status.is_empty() {
                        ui.add(egui::Label::new(&self.status).wrap());
                    }
                    if let Some(prepared) = self.update_ready.clone() {
                        ui.add_space(4.0);
                        ui.label(format!(
                            "Доступна версия {} (проверена по sha256).",
                            prepared.version
                        ));
                        if ui
                            .add_sized([width, 32.0], egui::Button::new("Обновить и перезапустить"))
                            .clicked()
                        {
                            self.apply_update(ctx);
                        }
                    }
                });
            });
    }

    fn start_login(&mut self) {
        if self.login_rx.is_some() {
            return;
        }
        self.login_stale = false;
        self.settings.email = self.settings.email.trim().to_string();
        if self.settings.email.is_empty() || self.password.is_empty() {
            self.status = "Введите почту и пароль".into();
            return;
        }
        // Password is persisted only after a SUCCESSFUL login
        // (poll -> persist_login). Saving before verification stored
        // a mistyped password and autologin then looped on code 810
        // (M-042). No «Вход…» label under the button (M-049): the
        // button itself shows «Вход…» while logging in.
        self.status.clear();
        let (tx, rx) = channel();
        let (region, email, password) = (
            self.settings.region.clone(),
            self.settings.email.clone(),
            self.password.clone(),
        );
        std::thread::spawn(move || {
            let _ = tx.send(stream::login_and_devices(&region, &email, &password));
        });
        self.login_rx = Some(rx);
    }

    /// Persist credentials after successful login only. Password goes to
    /// Windows Credential Manager (both current and legacy Python service
    /// names); without «Запомнить» the email is not written to settings.
    fn persist_login(&mut self) {
        let mut to_save = self.settings.clone();
        if self.settings.remember {
            if !platform::save_password(&self.settings.email, &self.password) {
                self.update_status =
                    "Вход выполнен, но пароль не сохранился в Credential Manager —                      автовход в следующий раз не сработает."
                        .into();
            }
        } else {
            platform::delete_password(&self.settings.email);
            to_save.email.clear();
            to_save.autologin = false;
        }
        to_save.save();
    }

    fn start_stream(&mut self) {
        if let Some(old) = self.stream.take() {
            old.stop();
        }
        let did = if self.devices.iter().any(|d| d.did == self.settings.last_camera_did) {
            self.settings.last_camera_did.clone()
        } else if let Some(d) = self
            .devices
            .iter()
            .find(|d| d.model.contains("agl002"))
            .or_else(|| self.devices.first())
        {
            self.settings.last_camera_did = d.did.clone();
            self.settings.save();
            d.did.clone()
        } else {
            self.status = "Камеры в аккаунте не найдены".into();
            return;
        };
        self.texture = None;
        self.stream = Some(stream::spawn(
            StreamConfig {
                region: self.settings.region.clone(),
                email: self.settings.email.clone(),
                password: self.password.clone(),
                did,
                hub_ip: self.settings.hub_ip.clone(),
                quality: Quality::from_settings(&self.settings.quality),
            },
            self.audio.sink(),
        ));
    }

    fn save_snapshot(&mut self) {
        let Some((w, h, rgba)) = &self.last_frame else {
            self.status = "Снимок: нет кадра".into();
            return;
        };
        let dir = platform::snapshots_dir();
        let path = dir.join(format!(
            "AqaraG4_{}.png",
            platform::timestamp_for_filename()
        ));
        let result = std::fs::create_dir_all(&dir).and_then(|_| {
            image::RgbaImage::from_raw(*w, *h, (**rgba).clone())
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "frame"))
                .and_then(|img| {
                    img.save(&path)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))
                })
        });
        self.status = match result {
            Ok(()) => {
                self.recording_lines = aqara_g4::history::list_recordings();
                format!("Снимок сохранён: {}", path.display())
            }
            Err(e) => format!("Снимок не сохранён: {e}"),
        };
    }

    fn apply_update(&mut self, ctx: &egui::Context) {
        let Some(prepared) = self.update_ready.clone() else { return };
        if self.recording {
            self.update_status =
                "Сначала остановите запись, затем обновляйтесь.".into();
            return;
        }
        match update::apply_prepared(&prepared) {
            Ok(()) => {
                // Watchdog relaunches the new exe (and rolls back if
                // it does not confirm); this process just exits.
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(e) => {
                self.update_status = format!("Обновление не применено: {e}");
            }
        }
    }

    fn request_panel(&self) {
        if let (Some(tx), Some(device)) = (
            &self.cloud_tx,
            self.devices.iter().find(|d| d.did == self.settings.last_camera_did),
        ) {
            let _ = tx.send(CloudCmd::Panel(device.did.clone(), device.raw.clone()));
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if self.autologin_pending {
            self.autologin_pending = false;
            self.start_login();
        }
        if let Some(at) = self.update_confirm_at {
            if std::time::Instant::now() >= at {
                update::confirm_pending();
                self.update_confirm_at = None;
                self.update_status = format!(
                    "Обновление до {} установлено.",
                    update::CURRENT_VERSION
                );
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            }
        }
        if let Some(rx) = &self.update_rx {
            match rx.try_recv() {
                Ok(UpdateEvent::UpToDate { latest }) => {
                    self.update_rx = None;
                    self.update_status = format!(
                        "Версия {} — актуальная (последний релиз {}).",
                        update::CURRENT_VERSION, latest
                    );
                }
                Ok(UpdateEvent::Ready(prepared)) => {
                    self.update_status = format!(
                        "Доступна версия {}: скачана с GitHub и проверена по sha256.                          Нажмите «Обновить и перезапустить».",
                        prepared.version
                    );
                    self.update_ready = Some(prepared);
                    self.update_rx = None;
                }
                Ok(UpdateEvent::Failed { manual, message }) => {
                    self.update_rx = None;
                    // Silent startup check: the reason lives in
                    // «Информация» only, login is never blocked.
                    self.update_status = if manual {
                        format!("Проверка обновлений: {message}")
                    } else {
                        format!(
                            "Версия {}. Проверка обновлений при старте не удалась: {message}",
                            update::CURRENT_VERSION
                        )
                    };
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(500));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.update_rx = None;
                }
            }
        }
        if let Some(rx) = &self.cloud_rx {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    CloudMsg::Panel(lines, event_lines) => {
                        self.panel_lines = lines;
                        self.event_lines = event_lines;
                    }
                    CloudMsg::Notify(title, text) => {
                        platform::notify(&title, &text);
                        self.status = format!("{title}: {text}");
                    }
                    CloudMsg::History(lines) => {
                        self.history_lines = lines;
                    }
                }
            }
        }
        self.poll_tray(ctx);
        if let Some(rx) = &self.login_rx {
            if self.login_stale {
                if rx.try_recv().is_ok() {
                    self.login_rx = None;
                    self.login_stale = false;
                } else {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
            } else { match rx.try_recv() {
                Ok(Ok(devices)) => {
                    self.login_rx = None;
                    self.persist_login();
                    self.devices = devices;
                    self.screen = Screen::Main;
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize([1100.0, 1100.0 * 9.0 / 16.0 + 38.0].into()));
                    match self.autostart_mode {
                        Some(AutostartMode::Fullscreen) => {
                            self.fullscreen = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                        }
                        Some(AutostartMode::Pip) => self.pip_open = true,
                        _ => {}
                    }
                    let devices: Vec<(String, String)> = self
                        .devices
                        .iter()
                        .map(|d| (d.did.clone(), d.name.clone()))
                        .collect();
                    let (tx, rx) = spawn_cloud_worker(
                        self.settings.region.clone(),
                        self.settings.email.clone(),
                        self.password.clone(),
                        devices,
                    );
                    self.cloud_tx = Some(tx);
                    self.cloud_rx = Some(rx);
                    self.start_stream();
                    self.request_panel();
                }
                Ok(Err(e)) => {
                    self.login_rx = None;
                    // Keep the typed password for correction; it was
                    // never saved, and autologin is already spent, so
                    // code 810 cannot loop.
                    if e.contains("810") {
                        // Stored password is wrong: drop it so the next
                        // launch does not autologin into the same 810.
                        platform::delete_password(&self.settings.email);
                    }
                    self.status = format!("Ошибка входа: {e}");
                }
                Err(_) => ctx.request_repaint_after(std::time::Duration::from_millis(100)),
            } }
        }
        if let Some(stream) = &self.stream {
            let mut latest = None;
            while let Ok(ev) = stream.events.try_recv() {
                match ev {
                    StreamEvent::Frame(f) => latest = Some(f),
                    StreamEvent::Status(s) => self.status = s,
                    StreamEvent::Stats(s) => self.stats = s,
                    StreamEvent::Error(e) => self.status = format!("Ошибка: {e}"),
                    StreamEvent::Recording(active, path) => {
                        self.recording = active;
                        self.recording_since =
                            if active { Some(std::time::Instant::now()) } else { None };
                        if !active {
                            self.recording_lines = aqara_g4::history::list_recordings();
                        }
                        self.status = if active {
                            format!("Запись: {path}")
                        } else {
                            format!("Запись сохранена: {path}")
                        };
                    }
                    StreamEvent::Started | StreamEvent::Stopped => {}
                }
            }
            if let Some(f) = latest {
                self.last_frame = Some((f.width, f.height, f.rgba.clone()));
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [f.width as usize, f.height as usize],
                    &f.rgba,
                );
                match &mut self.texture {
                    Some(tex) => tex.set(image, egui::TextureOptions::LINEAR),
                    None => {
                        self.texture =
                            Some(ctx.load_texture("video", image, egui::TextureOptions::LINEAR));
                    }
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        }
    }

    #[cfg(windows)]
    fn poll_tray(&mut self, ctx: &egui::Context) {
        while let Ok(event) = tray_icon::menu::MenuEvent::receiver().try_recv() {
            let id: &str = event.id.as_ref();
            match id {
                "open" => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                "quit" => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                "autostart" => {
                    if let Some(tray) = &self.tray {
                        self.settings.autostart_enabled = tray.autostart_item.is_checked();
                    }
                    self.settings.save();
                    let mode = AutostartMode::parse_argv(&[format!(
                        "--autostart-mode={}",
                        self.settings.autostart_mode
                    )])
                    .unwrap_or(AutostartMode::Window);
                    let ok = platform::apply_autostart(self.settings.autostart_enabled, mode);
                    self.status = if ok && self.settings.autostart_enabled {
                        "Автозапуск вместе с Windows включён".into()
                    } else if ok {
                        "Автозапуск выключен".into()
                    } else {
                        "Не удалось изменить автозапуск".into()
                    };
                }
                _ if id.starts_with("mode-") => {
                    let mode_arg = &id["mode-".len()..];
                    self.settings.autostart_mode = mode_arg.to_string();
                    self.settings.save();
                    if let Some(tray) = &self.tray {
                        for (mode, item) in &tray.mode_items {
                            item.set_checked(mode.arg() == mode_arg);
                        }
                    }
                    if self.settings.autostart_enabled {
                        let mode = AutostartMode::parse_argv(&[format!(
                            "--autostart-mode={mode_arg}"
                        )])
                        .unwrap_or(AutostartMode::Window);
                        platform::apply_autostart(true, mode);
                    }
                }
                _ => {}
            }
        }
        while let Ok(event) = tray_icon::TrayIconEvent::receiver().try_recv() {
            if let tray_icon::TrayIconEvent::DoubleClick { .. } = event {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
    }

    #[cfg(not(windows))]
    fn poll_tray(&mut self, _ctx: &egui::Context) {}

    fn bottom_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // Council layout example (M-043): camera, quality, mute and
        // volume on the left; info/PiP/fullscreen icons on the right.
        ui.spacing_mut().slider_width = 140.0;
        // Whole row (camera/quality block included) centered
        // vertically in the bar (Council addition M-044).
        ui.horizontal_centered(|ui| {
            ui.label("Камера:");
            let current_name = self
                .devices
                .iter()
                .find(|d| d.did == self.settings.last_camera_did)
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "Камера".into());
            let mut switch_to: Option<String> = None;
            egui::ComboBox::from_id_salt("camera")
                .selected_text(current_name)
                .width(180.0)
                .show_ui(ui, |ui| {
                    for d in &self.devices {
                        if ui
                            .selectable_label(d.did == self.settings.last_camera_did, &d.name)
                            .clicked()
                        {
                            switch_to = Some(d.did.clone());
                        }
                    }
                });
            if let Some(did) = switch_to {
                self.settings.last_camera_did = did;
                self.settings.save();
                self.start_stream();
                self.request_panel();
            }
            ui.label("Качество:");
            egui::ComboBox::from_id_salt("quality")
                .width(90.0)
                .selected_text(match self.settings.quality.as_str() {
                    "1080" => "1080p",
                    "720" => "720p",
                    _ => "Auto",
                })
                .show_ui(ui, |ui| {
                    for (v, label) in [("auto", "Auto"), ("1080", "1080p"), ("720", "720p")] {
                        if ui.selectable_label(self.settings.quality == v, label).clicked() {
                            self.settings.quality = v.into();
                            self.settings.save();
                            if let Some(stream) = &self.stream {
                                stream.set_quality(Quality::from_settings(v));
                            }
                        }
                    }
                });
            if icon_button(ui, if self.muted { Icon::Mute } else { Icon::Sound }, "Звук").clicked() {
                self.muted = !self.muted;
                self.audio.sink().set_muted(self.muted);
            }
            if ui
                .add(egui::Slider::new(&mut self.settings.volume, 0.0..=1.0).show_value(false))
                .changed()
            {
                self.settings.save();
                self.audio.sink().set_volume(self.settings.volume);
            }
            ui.label(format!("Громкость: {}%", (self.settings.volume * 100.0) as i32));
            if icon_button(ui, Icon::Snapshot, "Снимок кадра (PNG в «Изображения\\Aqara G4»)").clicked() {
                self.save_snapshot();
            }
            if icon_button(
                ui,
                if self.recording { Icon::RecordStop } else { Icon::Record },
                if self.recording {
                    "Остановить запись"
                } else {
                    "Запись видео (MP4 в «Видео\\Aqara G4»)"
                },
            )
            .clicked()
            {
                if let Some(stream) = &self.stream {
                    stream.toggle_recording();
                }
            }
            if self.recording {
                let secs = self
                    .recording_since
                    .map(|t| t.elapsed().as_secs())
                    .unwrap_or(0);
                ui.colored_label(
                    egui::Color32::from_rgb(255, 90, 90),
                    format!("● {:02}:{:02}", secs / 60, secs % 60),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if icon_button(ui, Icon::Fullscreen, "На весь экран").clicked() {
                self.fullscreen = !self.fullscreen;
                self.pip_open = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
            }
            if icon_button(ui, Icon::Pip, "Картинка в картинке").clicked() {
                self.pip_open = !self.pip_open;
                self.pip_aspect_applied = None;
                if self.pip_open && self.fullscreen {
                    self.fullscreen = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                }
            }
            if icon_button(ui, Icon::Info, "Информация").clicked() {
                self.settings.info_open = !self.settings.info_open;
                self.settings.save();
                // M-045: grow/shrink the window by the panel width so
                // opening «Информация» does not squeeze the video area
                // (previously the panel stole width, the aspect fit
                // shrank the window height and black fields appeared).
                if !self.fullscreen {
                    let inner = ctx.input(|i| {
                        i.viewport()
                            .inner_rect
                            .map(|r| r.size())
                            .unwrap_or_else(|| ctx.screen_rect().size())
                    });
                    let delta = if self.settings.info_open {
                        INFO_PANEL_WIDTH
                    } else {
                        -INFO_PANEL_WIDTH
                    };
                    let target = egui::vec2((inner.x + delta).max(560.0), inner.y);
                    self.aspect_target = None;
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(target));
                }
                if self.settings.info_open {
                    self.recording_lines = aqara_g4::history::list_recordings();
                    self.request_panel();
                }
            }
            });
        });
    }

    fn info_contents(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.heading("Информация");
                if !self.status.is_empty() {
                    ui.label(&self.status);
                }
                // Stats arrive as one long "a | b | c" line; show one
                // fact per line instead of a wrapped column.
                for part in self.stats.split(" | ") {
                    ui.label(part);
                }
                ui.separator();
                ui.label("IP хаба (пусто — авто через mDNS, вручную — запасной):");
                ui.add(
                    egui::TextEdit::singleline(&mut self.settings.hub_ip)
                        .desired_width(f32::INFINITY),
                );
                if ui.button("Переподключить").clicked() {
                    self.settings.save();
                    self.start_stream();
                }
                ui.separator();
                if self.panel_lines.is_empty() {
                    ui.label("Загрузка данных устройства…");
                }
                for line in &self.panel_lines {
                    ui.label(line);
                }
                if !self.event_lines.is_empty() {
                    ui.separator();
                    ui.heading("Последние события");
                    for line in &self.event_lines {
                        ui.label(line);
                    }
                }
                ui.separator();
                ui.heading("История событий");
                ui.label(
                    "Собирается из облачного опроса, пока программа запущена:                      у неофициального API Aqara истории событий и облачных                      записей нет.",
                );
                if self.history_lines.is_empty() {
                    ui.label("Пока пусто.");
                }
                for line in self.history_lines.iter().take(50) {
                    ui.label(line);
                }
                ui.separator();
                ui.heading("Записи и снимки");
                if self.recording_lines.is_empty() {
                    ui.label("Пока пусто. Снимок и запись — кнопками внизу.");
                }
                for line in &self.recording_lines {
                    ui.label(line);
                }
                if ui.button("Открыть папку записей").clicked() {
                    platform::open_folder(&platform::recordings_dir());
                }
                ui.separator();
                ui.heading("Обновления");
                ui.label(&self.update_status);
                ui.horizontal(|ui| {
                    let checking = self.update_rx.is_some();
                    if ui
                        .add_enabled(!checking, egui::Button::new("Проверить обновления"))
                        .clicked()
                    {
                        self.update_status = "Проверка обновлений на GitHub…".into();
                        self.update_rx = update::spawn_check(true);
                    }
                    if self.update_ready.is_some()
                        && ui.button("Обновить и перезапустить").clicked()
                    {
                        let ctx = ui.ctx().clone();
                        self.apply_update(&ctx);
                    }
                });
                ui.separator();
                if ui.button("Обновить информацию").clicked() {
                    self.request_panel();
                }
            });
    }

    fn main_ui(&mut self, ctx: &egui::Context) {
        if self.settings.info_open && self.fullscreen {
            // Fullscreen: overlay on the right, video stays full-size.
            egui::Area::new(egui::Id::new("info_overlay"))
                .anchor(egui::Align2::RIGHT_TOP, egui::vec2(0.0, 0.0))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    egui::Frame::none()
                        .fill(egui::Color32::from_black_alpha(200))
                        .inner_margin(egui::Margin::symmetric(12.0, 10.0))
                        .show(ui, |ui| {
                            ui.set_width(INFO_PANEL_WIDTH);
                            ui.set_max_height(ctx.screen_rect().height() - 20.0);
                            self.info_contents(ui);
                        });
                });
        } else if self.settings.info_open {
            // M-045: fixed width + vertical scroll. Previously the
            // default SidePanel width was too narrow (stats wrapped
            // into a column) and long content was cut off at the
            // bottom with no way to scroll to it.
            egui::SidePanel::right("info")
                .exact_width(INFO_PANEL_WIDTH)
                .resizable(false)
                .show(ctx, |ui| self.info_contents(ui));
        }
        // M-044: no black bars above/below the video and no cropping.
        // Windowed: the window height is fitted to the stream aspect
        // (video area = width / aspect, bar immediately under it).
        // Fullscreen: the bar overlays the video bottom edge, so the
        // video uses the whole screen height; any remaining bars are
        // only the unavoidable aspect mismatch, frame never cropped.
        let central_rect;
        if self.fullscreen {
            central_rect = self.central_ui(ctx);
            let bar_width = (central_rect.width() - 16.0).max(200.0);
            egui::Area::new(egui::Id::new("fullscreen_bar"))
                .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(0.0, 0.0))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    egui::Frame::none()
                        .fill(egui::Color32::from_black_alpha(170))
                        .inner_margin(egui::Margin::symmetric(8.0, 6.0))
                        .show(ui, |ui| {
                            ui.set_width(bar_width);
                            self.bottom_bar(ui, ctx);
                        });
                });
        } else {
            let bar = egui::TopBottomPanel::bottom("bar")
                .show(ctx, |ui| self.bottom_bar(ui, ctx));
            let bar_height = bar.response.rect.height();
            central_rect = self.central_ui(ctx);
            self.fit_window_to_video(ctx, central_rect, bar_height);
        }
        if self.fullscreen {
            // Close cross in the top-right corner exits fullscreen (M-042).
            let mut exit = false;
            egui::Area::new(egui::Id::new("fullscreen_close"))
                .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-12.0, 12.0))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    egui::Frame::none()
                        .fill(egui::Color32::from_black_alpha(140))
                        .rounding(8.0)
                        .inner_margin(4.0)
                        .show(ui, |ui| {
                            if icon_button(ui, Icon::Close, "Выйти из полного экрана").clicked() {
                                exit = true;
                            }
                        });
                });
            if exit {
                self.fullscreen = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            }
        }
        if self.pip_open {
            self.pip_ui(ctx);
        }
        if self.fullscreen && ui_escape(ctx) {
            self.fullscreen = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
    }

    fn central_ui(&mut self, ctx: &egui::Context) -> egui::Rect {
        let mut rect = egui::Rect::NOTHING;
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(egui::Color32::BLACK))
            .show(ctx, |ui| {
                rect = ui.max_rect();
                if self.pip_open {
                    ui.centered_and_justified(|ui| {
                        ui.label("Видео открыто в картинке в картинке");
                    });
                } else if let Some(tex) = &self.texture {
                    draw_video(ui, tex);
                } else {
                    ui.centered_and_justified(|ui| {
                        ui.label("Подключение к камере…");
                    });
                }
            });
        rect
    }

    /// Fit window height to the stream aspect so the video area has
    /// exactly the stream proportions: no black bars above/below,
    /// no cropping, bottom bar immediately under the video (M-044).
    /// Width (user-chosen) is kept; height follows. Skipped while
    /// fullscreen or maximized, where the size is not ours to set.
    fn fit_window_to_video(&mut self, ctx: &egui::Context, central: egui::Rect, bar_height: f32) {
        let Some(tex) = &self.texture else { return };
        let [tw, th] = tex.size();
        if tw == 0 || th == 0 || central.width() < 50.0 {
            return;
        }
        let aspect = tw as f32 / th as f32;
        let desired_central_h = central.width() / aspect;
        let delta = desired_central_h - central.height();
        if delta.abs() <= 2.0 {
            self.aspect_target = None;
            return;
        }
        let (inner, monitor, maximized) = ctx.input(|i| {
            let v = i.viewport();
            (
                v.inner_rect.map(|r| r.size()).unwrap_or_else(|| ctx.screen_rect().size()),
                v.monitor_size,
                v.maximized.unwrap_or(false),
            )
        });
        if maximized {
            return;
        }
        let mut target = egui::vec2(inner.x, inner.y + delta);
        if let Some(monitor) = monitor {
            let max_h = monitor.y * 0.96;
            if target.y > max_h {
                // Shrink width too so the whole window stays on screen
                // with the video area still at stream proportions.
                target.y = max_h;
                let info_width = (inner.x - central.width()).max(0.0);
                target.x = (max_h - bar_height).max(200.0) * aspect + info_width;
            }
        }
        target.x = target.x.max(560.0);
        target.y = target.y.max(320.0);
        let already = self
            .aspect_target
            .map(|t| (t - target).length() <= 2.0)
            .unwrap_or(false);
        if !already {
            self.aspect_target = Some(target);
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(target));
        }
    }

    fn pip_ui(&mut self, ctx: &egui::Context) {
        // PiP (M-042): no fields around video (cover-fill, no panel
        // margins), close cross top-right, controls overlay bottom,
        // mouse resize on edges/corners keeping video aspect ratio,
        // drag by video moves the window.
        let aspect = self
            .texture
            .as_ref()
            .map(|t| t.size()[0] as f32 / t.size()[1].max(1) as f32)
            .filter(|a| *a > 0.2 && *a < 5.0)
            .unwrap_or(16.0 / 9.0);
        let mut close = false;
        let mut go_fullscreen = false;
        let mut pip_width = 480.0f32;
        let pip_id = egui::ViewportId::from_hash_of("pip");
        ctx.show_viewport_immediate(
            pip_id,
            egui::ViewportBuilder::default()
                .with_title("Aqara G4 — PiP")
                .with_inner_size([480.0, 480.0 / aspect])
                .with_always_on_top()
                .with_decorations(false)
                .with_resizable(true),
            |ctx, _class| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::none().fill(egui::Color32::BLACK))
                    .show(ctx, |ui| {
                        let rect = ui.max_rect();
                        pip_width = rect.width();
                        if let Some(tex) = &self.texture {
                            draw_video(ui, tex);
                        }
                        // --- resize / move handling ---
                        let pointer = ui.input(|i| i.pointer.hover_pos());
                        let edge = pointer.and_then(|p| pip_edge_at(rect, p));
                        if let Some(e) = edge {
                            ctx.set_cursor_icon(match e {
                                PipEdge::Left | PipEdge::Right => egui::CursorIcon::ResizeHorizontal,
                                PipEdge::Top | PipEdge::Bottom => egui::CursorIcon::ResizeVertical,
                                PipEdge::TopLeft | PipEdge::BottomRight => egui::CursorIcon::ResizeNwSe,
                                PipEdge::TopRight | PipEdge::BottomLeft => egui::CursorIcon::ResizeNeSw,
                            });
                        }
                        let response = ui.interact(rect, egui::Id::new("pip_drag"), egui::Sense::drag());
                        if response.drag_started() {
                            if let (Some(p), Some(e)) = (pointer, edge) {
                                self.pip_resize = Some(PipResize {
                                    start_pointer: p,
                                    start_size: rect.size(),
                                    edge: e,
                                });
                            } else if pointer.map(|p| p.y < rect.bottom() - 48.0 && !(p.x > rect.right() - 52.0 && p.y < rect.top() + 52.0)).unwrap_or(false) {
                                ctx.send_viewport_cmd_to(pip_id, egui::ViewportCommand::StartDrag);
                            }
                        }
                        if let Some(resize) = self.pip_resize {
                            if ui.input(|i| i.pointer.primary_down()) {
                                if let Some(p) = pointer {
                                    let d = p - resize.start_pointer;
                                    let width = match resize.edge {
                                        PipEdge::Right | PipEdge::TopRight | PipEdge::BottomRight => resize.start_size.x + d.x,
                                        PipEdge::Left | PipEdge::TopLeft | PipEdge::BottomLeft => resize.start_size.x - d.x,
                                        PipEdge::Top => (resize.start_size.y - d.y) * aspect,
                                        PipEdge::Bottom => (resize.start_size.y + d.y) * aspect,
                                    }
                                    .clamp(240.0, 1920.0);
                                    ctx.send_viewport_cmd_to(
                                        pip_id,
                                        egui::ViewportCommand::InnerSize(egui::vec2(width, width / aspect)),
                                    );
                                }
                            } else {
                                self.pip_resize = None;
                            }
                        }
                    });
                // Controls overlay, bottom-left over the video.
                egui::Area::new(egui::Id::new("pip_controls"))
                    .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(8.0, -8.0))
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        egui::Frame::none()
                            .fill(egui::Color32::from_black_alpha(140))
                            .rounding(8.0)
                            .inner_margin(6.0)
                            .show(ui, |ui| {
                                ui.spacing_mut().slider_width = 120.0;
                                ui.horizontal(|ui| {
                                    if icon_button(ui, if self.muted { Icon::Mute } else { Icon::Sound }, "Звук").clicked() {
                                        self.muted = !self.muted;
                                        self.audio.sink().set_muted(self.muted);
                                    }
                                    if ui
                                        .add(egui::Slider::new(&mut self.settings.volume, 0.0..=1.0).show_value(false))
                                        .changed()
                                    {
                                        self.settings.save();
                                        self.audio.sink().set_volume(self.settings.volume);
                                    }
                                    if icon_button(ui, Icon::Fullscreen, "На весь экран").clicked() {
                                        go_fullscreen = true;
                                    }
                                });
                            });
                    });
                // Close cross, top-right corner.
                egui::Area::new(egui::Id::new("pip_close"))
                    .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-8.0, 8.0))
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        egui::Frame::none()
                            .fill(egui::Color32::from_black_alpha(140))
                            .rounding(8.0)
                            .inner_margin(4.0)
                            .show(ui, |ui| {
                                if icon_button(ui, Icon::Close, "Закрыть").clicked() {
                                    close = true;
                                }
                            });
                    });
                if ctx.input(|i| i.viewport().close_requested()) {
                    close = true;
                }
            },
        );
        // PiP window follows stream aspect exactly (M-044): if the
        // stream proportions change (quality switch), refit height
        // to the current width — no bars, no cropping.
        if !close && !go_fullscreen
            && self.pip_aspect_applied.map(|a| (a - aspect).abs() > 0.005).unwrap_or(true)
        {
            self.pip_aspect_applied = Some(aspect);
            ctx.send_viewport_cmd_to(
                pip_id,
                egui::ViewportCommand::InnerSize(egui::vec2(pip_width, pip_width / aspect)),
            );
        }
        if close {
            self.pip_open = false;
            self.pip_resize = None;
            self.pip_aspect_applied = None;
        }
        if go_fullscreen {
            self.pip_open = false;
            self.pip_resize = None;
            self.pip_aspect_applied = None;
            self.fullscreen = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
        }
    }
}

fn pip_edge_at(rect: egui::Rect, p: egui::Pos2) -> Option<PipEdge> {
    const M: f32 = 8.0;
    if !rect.expand(M).contains(p) {
        return None;
    }
    let left = p.x <= rect.left() + M;
    let right = p.x >= rect.right() - M;
    let top = p.y <= rect.top() + M;
    let bottom = p.y >= rect.bottom() - M;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(PipEdge::TopLeft),
        (_, true, true, _) => Some(PipEdge::TopRight),
        (true, _, _, true) => Some(PipEdge::BottomLeft),
        (_, true, _, true) => Some(PipEdge::BottomRight),
        (true, _, _, _) => Some(PipEdge::Left),
        (_, true, _, _) => Some(PipEdge::Right),
        (_, _, true, _) => Some(PipEdge::Top),
        (_, _, _, true) => Some(PipEdge::Bottom),
        _ => None,
    }
}

/// Vector-drawn toolbar icons. Emoji/symbol glyphs (speaker, info, PiP,
/// fullscreen) are missing from egui's bundled font and rendered as
/// empty boxes on Windows, so draw them with the painter instead.
#[derive(Clone, Copy)]
enum Icon {
    Sound,
    Mute,
    Info,
    Pip,
    Fullscreen,
    Close,
    Snapshot,
    Record,
    RecordStop,
}

fn icon_button(ui: &mut egui::Ui, icon: Icon, tooltip: &str) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(30.0, 26.0), egui::Sense::click());
    let visuals = ui.style().interact(&response);
    let painter = ui.painter();
    painter.rect(rect, 6.0, visuals.bg_fill, visuals.bg_stroke);
    let c = rect.center();
    let col = visuals.fg_stroke.color;
    let stroke = egui::Stroke::new(1.8_f32, col);
    match icon {
        Icon::Sound | Icon::Mute => {
            // Speaker body + cone.
            let body = egui::Rect::from_min_max(
                egui::pos2(c.x - 8.0, c.y - 3.0),
                egui::pos2(c.x - 4.0, c.y + 3.0),
            );
            painter.rect_filled(body, 0.0, col);
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(c.x - 4.0, c.y - 3.0),
                    egui::pos2(c.x + 1.0, c.y - 7.0),
                    egui::pos2(c.x + 1.0, c.y + 7.0),
                    egui::pos2(c.x - 4.0, c.y + 3.0),
                ],
                col,
                egui::Stroke::NONE,
            ));
            if matches!(icon, Icon::Mute) {
                painter.line_segment(
                    [egui::pos2(c.x + 4.0, c.y - 4.0), egui::pos2(c.x + 9.0, c.y + 4.0)],
                    stroke,
                );
                painter.line_segment(
                    [egui::pos2(c.x + 9.0, c.y - 4.0), egui::pos2(c.x + 4.0, c.y + 4.0)],
                    stroke,
                );
            } else {
                for r in [4.5f32, 7.5] {
                    let arc: Vec<egui::Pos2> = (0..=8)
                        .map(|i| {
                            let a = -0.9 + 1.8 * i as f32 / 8.0;
                            egui::pos2(c.x + 2.0 + r * a.cos(), c.y + r * a.sin())
                        })
                        .collect();
                    painter.add(egui::Shape::line(arc, stroke));
                }
            }
        }
        Icon::Info => {
            painter.circle_stroke(c, 8.0, stroke);
            painter.circle_filled(egui::pos2(c.x, c.y - 4.0), 1.4, col);
            painter.line_segment(
                [egui::pos2(c.x, c.y - 1.0), egui::pos2(c.x, c.y + 5.0)],
                stroke,
            );
        }
        Icon::Pip => {
            let outer = egui::Rect::from_center_size(c, egui::vec2(18.0, 14.0));
            painter.rect_stroke(outer, 2.0, stroke);
            let inner = egui::Rect::from_min_max(
                egui::pos2(c.x + 1.0, c.y + 1.0),
                egui::pos2(c.x + 8.0, c.y + 6.0),
            );
            painter.rect_filled(inner, 1.0, col);
        }
        Icon::Fullscreen => {
            for (dx, dy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let corner = egui::pos2(c.x + dx * 8.0, c.y + dy * 7.0);
                painter.line_segment(
                    [corner, egui::pos2(corner.x - dx * 5.0, corner.y)],
                    stroke,
                );
                painter.line_segment(
                    [corner, egui::pos2(corner.x, corner.y - dy * 5.0)],
                    stroke,
                );
            }
        }
        Icon::Snapshot => {
            // Camera body + lens.
            let body = egui::Rect::from_center_size(c, egui::vec2(17.0, 12.0));
            painter.rect_stroke(body, 2.0, stroke);
            painter.line_segment(
                [egui::pos2(c.x - 4.0, body.top()), egui::pos2(c.x - 2.5, body.top() - 3.0)],
                stroke,
            );
            painter.line_segment(
                [egui::pos2(c.x - 2.5, body.top() - 3.0), egui::pos2(c.x + 2.5, body.top() - 3.0)],
                stroke,
            );
            painter.line_segment(
                [egui::pos2(c.x + 2.5, body.top() - 3.0), egui::pos2(c.x + 4.0, body.top())],
                stroke,
            );
            painter.circle_stroke(c, 3.6, stroke);
        }
        Icon::Record => {
            painter.circle_filled(c, 6.0, egui::Color32::from_rgb(220, 60, 60));
        }
        Icon::RecordStop => {
            let sq = egui::Rect::from_center_size(c, egui::vec2(11.0, 11.0));
            painter.rect_filled(sq, 2.0, egui::Color32::from_rgb(220, 60, 60));
        }
        Icon::Close => {
            painter.line_segment(
                [egui::pos2(c.x - 5.0, c.y - 5.0), egui::pos2(c.x + 5.0, c.y + 5.0)],
                stroke,
            );
            painter.line_segment(
                [egui::pos2(c.x + 5.0, c.y - 5.0), egui::pos2(c.x - 5.0, c.y + 5.0)],
                stroke,
            );
        }
    }
    response.on_hover_text(tooltip)
}

fn draw_video(ui: &mut egui::Ui, tex: &egui::TextureHandle) {
    // Whole frame, never cropped (Council feedback M-043: cover-fill
    // cut the left side). Fit inside the area, aspect preserved.
    let rect = ui.max_rect();
    ui.allocate_exact_size(rect.size(), egui::Sense::hover());
    let [tw, th] = tex.size();
    let scale = (rect.width() / tw as f32).min(rect.height() / th as f32);
    let size = egui::vec2(tw as f32 * scale, th as f32 * scale);
    // Bottom-aligned: the control bar sits immediately under the
    // video even while a window resize is still in flight (M-044).
    let img_rect = egui::Rect::from_min_size(
        egui::pos2(rect.center().x - size.x / 2.0, rect.bottom() - size.y),
        size,
    );
    let painter = ui.painter().with_clip_rect(rect);
    painter.image(tex.id(), img_rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
}

fn ui_escape(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::F11))
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll(ctx);
        match self.screen {
            Screen::Login => self.login_ui(ctx),
            Screen::Main => self.main_ui(ctx),
        }
    }
}

