pub mod bridge_client;
pub mod theme;

use crate::tray;
use crate::win_shell::{self, APP_WINDOW_TITLE};
use bridge_client::{encode_qr_png, BridgeClient, UiSnapshot};
use canon_view_logic::{
    filter_commands, filter_history, filter_logs, format_selected_pages, normalize_bars, Page,
    PaletteAction, RouteState, ThemeMode,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use theme::UiTheme;

actions!(canon_studio, [TogglePalette, CloseOverlay, QuitApp]);

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct CanonStudioView {
    bridge: Arc<BridgeClient>,
    snapshot: UiSnapshot,
    page: Page,
    theme_mode: ThemeMode,
    palette_open: bool,
    palette_query: String,
    palette_selected: usize,
    hist_filter: &'static str,
    log_level: &'static str,
    selected_file: Option<PathBuf>,
    copies: u32,
    n_up: i32,
    preset: i32,
    threshold: i32,
    grid_boost: bool,
    preview_page: u32,
    preview_total_pages: u32,
    page_window_start: u32,
    selected_pages: Vec<u32>,
    preview_image: Option<Arc<Image>>,
    preview_toner_est: Option<f64>,
    preview_loading: bool,
    qr_image: Option<Arc<Image>>,
    qr_last_url: String,
    qr_mode: &'static str,
    duplex_step: u8,
    toner_save: bool,
    manual_duplex: bool,
    toast_enabled: bool,
    taskbar_progress: bool,
    toast_flag: Arc<AtomicBool>,
    taskbar_flag: Arc<AtomicBool>,
    stop_poll: Arc<AtomicBool>,
    compact_mode: bool,
    focus_handle: FocusHandle,
}

impl Drop for CanonStudioView {
    fn drop(&mut self) {
        self.stop_poll.store(true, Ordering::SeqCst);
    }
}

impl CanonStudioView {
    pub fn new(
        bridge: Arc<BridgeClient>,
        initial_theme: ThemeMode,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let snap = bridge
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        let toast_flag = Arc::new(AtomicBool::new(true));
        let taskbar_flag = Arc::new(AtomicBool::new(true));
        let stop_poll = Arc::new(AtomicBool::new(false));

        // Dedicated OS thread for ALL blocking HTTP, COM (ITaskbarList3), Shell_NotifyIconW, and DWM calls.
        // Never invoke Win32/COM calls inside GPUI's `this.update(cx, ...)` — STA message pumping causes
        // re-entrant `handle.update` panics (0xc0000409 / BorrowMutError in gpui window.rs:2586).
        let poll_bridge = Arc::clone(&bridge);
        let poll_toast = Arc::clone(&toast_flag);
        let poll_taskbar = Arc::clone(&taskbar_flag);
        let poll_stop = Arc::clone(&stop_poll);
        let initial_dark = initial_theme == ThemeMode::Dark;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            let taskbar = win_shell::TaskbarProgress::new();
            let mut mica_applied = false;
            while !poll_stop.load(Ordering::SeqCst) {
                let (tb_pct, toast) = poll_bridge.refresh_once();
                if let Some(hwnd) = win_shell::find_app_hwnd(APP_WINDOW_TITLE) {
                    if !mica_applied {
                        win_shell::apply_win11_backdrop(hwnd, initial_dark);
                        mica_applied = true;
                    }
                    if poll_taskbar.load(Ordering::SeqCst) {
                        taskbar.set(hwnd, tb_pct);
                    } else {
                        taskbar.set(hwnd, None);
                    }
                }
                if poll_toast.load(Ordering::SeqCst) {
                    if let Some((t, b)) = toast {
                        tray::show_balloon_toast(&t, &b);
                    }
                }
                std::thread::sleep(Duration::from_millis(1000));
            }
        });

        // Pure, non-blocking UI snapshot sync task on GPUI executor.
        let ui_bridge = Arc::clone(&bridge);
        let ui_stop = Arc::clone(&stop_poll);
        cx.spawn(async move |this, cx| {
            while !ui_stop.load(Ordering::SeqCst) {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let updated = ui_bridge
                    .snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let keep_going = this
                    .update(cx, |view, cx| {
                        view.snapshot = updated;
                        view.ensure_qr_image();
                        cx.notify();
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        Self {
            bridge,
            snapshot: snap,
            page: Page::Overview,
            theme_mode: initial_theme,
            palette_open: false,
            palette_query: String::new(),
            palette_selected: 0,
            hist_filter: "all",
            log_level: "ALL",
            selected_file: None,
            copies: 1,
            n_up: 1,
            preset: 0,
            threshold: 135,
            grid_boost: false,
            preview_page: 1,
            preview_total_pages: 1,
            page_window_start: 1,
            selected_pages: vec![1],
            preview_image: None,
            preview_toner_est: None,
            preview_loading: false,
            qr_image: None,
            qr_last_url: String::new(),
            qr_mode: "remote",
            duplex_step: 2,
            toner_save: false,
            manual_duplex: true,
            toast_enabled: true,
            taskbar_progress: true,
            toast_flag,
            taskbar_flag,
            stop_poll,
            compact_mode: false,
            focus_handle,
        }
    }

    fn ensure_qr_image(&mut self) {
        let url = self
            .snapshot
            .qr_info
            .connect_url
            .clone()
            .filter(|u| !u.trim().is_empty())
            .unwrap_or_default();
        if url.is_empty() || url == self.qr_last_url {
            return;
        }
        if let Ok(png) = encode_qr_png(&url, 4) {
            self.qr_image = Some(Arc::new(Image::from_bytes(ImageFormat::Png, png)));
            self.qr_last_url = url;
        }
    }

    fn toggle_compact_widget(&mut self, cx: &mut Context<Self>) {
        self.compact_mode = !self.compact_mode;
        let compact = self.compact_mode;
        std::thread::spawn(move || {
            if let Some(hwnd) = win_shell::find_app_hwnd(APP_WINDOW_TITLE) {
                if compact {
                    win_shell::resize_window(hwnd, 340, 238);
                    win_shell::set_always_on_top(hwnd, true);
                } else {
                    win_shell::set_always_on_top(hwnd, false);
                    win_shell::resize_window(hwnd, 1240, 820);
                }
            }
        });
        cx.notify();
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.theme_mode = self.theme_mode.toggle();
        let dark = self.theme_mode == ThemeMode::Dark;
        let b = Arc::clone(&self.bridge);
        let th = self.theme_mode.as_str().to_string();
        let te = self.toast_enabled;
        let tp = self.taskbar_progress;
        std::thread::spawn(move || {
            if let Some(hwnd) = win_shell::find_app_hwnd(APP_WINDOW_TITLE) {
                win_shell::apply_win11_backdrop(hwnd, dark);
            }
            let _ = b.save_ui_prefs(&th, te, tp);
        });
        cx.notify();
    }

    fn save_profile_async(&self) {
        let b = Arc::clone(&self.bridge);
        let (pr, ts, md, nup, thr) = (
            self.preset,
            self.toner_save,
            self.manual_duplex,
            self.n_up,
            self.threshold,
        );
        std::thread::spawn(move || {
            let _ = b.save_profile(pr, ts, md, nup, thr);
        });
    }

    fn save_ui_prefs_async(&self) {
        let b = Arc::clone(&self.bridge);
        let th = self.theme_mode.as_str().to_string();
        let (te, tp) = (self.toast_enabled, self.taskbar_progress);
        std::thread::spawn(move || {
            let _ = b.save_ui_prefs(&th, te, tp);
        });
    }

    fn trigger_capt_preview(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.selected_file.clone() else {
            return;
        };
        let b = Arc::clone(&self.bridge);
        let page = self.preview_page.max(1);
        let thresh = self.threshold;
        let boost = self.grid_boost;
        let preset = self.preset;
        self.preview_loading = true;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { b.fetch_capt_preview(&path, page, thresh, boost, preset) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.preview_loading = false;
                match res {
                    Ok((png_bytes, toner, total_pages)) => {
                        let tp = total_pages.max(1);
                        view.preview_total_pages = tp;
                        view.preview_page = view.preview_page.clamp(1, tp);
                        view.selected_pages.retain(|&p| p >= 1 && p <= tp);
                        if view.selected_pages.is_empty() {
                            view.selected_pages.push(1);
                        }
                        if view.page_window_start > tp {
                            view.page_window_start = 1;
                        }
                        view.preview_image = Some(Arc::new(Image::from_bytes(ImageFormat::Png, png_bytes)));
                        view.preview_toner_est = Some(toner);
                        view.bridge.clear_notice();
                        view.snapshot.last_notice = None;
                    }
                    Err(e) => {
                        view.bridge.set_notice(e.clone());
                        view.snapshot.last_notice = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn pick_file_and_open_print(&mut self, cx: &mut Context<Self>) {
        // Run native modal file dialog off GPUI's UI thread to prevent re-entrant message pumping.
        cx.spawn(async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    rfd::FileDialog::new()
                        .add_filter("Документы и фото", &["pdf", "png", "jpg", "jpeg", "bmp", "docx"])
                        .pick_file()
                })
                .await;
            if let Some(path) = picked {
                let _ = this.update(cx, |view, cx| {
                    view.selected_file = Some(path);
                    view.preview_page = 1;
                    view.preview_total_pages = 1;
                    view.page_window_start = 1;
                    view.selected_pages = vec![1];
                    view.page = Page::QuickPrint;
                    view.trigger_capt_preview(cx);
                });
            }
        })
        .detach();
    }

    fn submit_selected_file(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.selected_file.clone() else {
            self.pick_file_and_open_print(cx);
            return;
        };
        let b = Arc::clone(&self.bridge);
        let copies = self.copies;
        let n_up = self.n_up;
        let preset = self.preset;
        let thresh = if self.grid_boost {
            self.threshold.max(195)
        } else {
            self.threshold
        };
        let md = self.manual_duplex;
        let ts = self.toner_save;
        let ranges = if self.selected_pages.is_empty() {
            String::new()
        } else {
            format_selected_pages(&self.selected_pages)
        };
        self.page = Page::Queue;
        std::thread::spawn(move || {
            if let Err(e) = b.print_file(&path, copies, &ranges, n_up, preset, thresh, md, ts) {
                b.set_notice(format!("Ошибка печати: {e}"));
                tray::show_balloon_toast("Ошибка печати", &e);
            } else {
                tray::show_balloon_toast("Canon LBP2900", "Файл отправлен в очередь печати");
            }
        });
        cx.notify();
    }

    fn run_palette_action(&mut self, action: PaletteAction, cx: &mut Context<Self>) {
        self.palette_open = false;
        self.palette_query.clear();
        self.palette_selected = 0;
        match action {
            PaletteAction::Navigate(p) => self.page = p,
            PaletteAction::ToggleTheme => self.toggle_theme(cx),
            PaletteAction::PrintTestPage => {
                let b = Arc::clone(&self.bridge);
                std::thread::spawn(move || {
                    let _ = b.print_test_page();
                    tray::show_balloon_toast("Canon LBP2900", "Пробная страница отправлена");
                });
            }
            PaletteAction::PickAndPrintFile => self.pick_file_and_open_print(cx),
            PaletteAction::CheckUpdates => {
                self.page = Page::Diagnostics;
                let b = Arc::clone(&self.bridge);
                std::thread::spawn(move || {
                    let _ = b.check_updates();
                });
            }
            PaletteAction::OpenQrInBrowser => {
                self.page = Page::Network;
                self.ensure_qr_image();
            }
            PaletteAction::WakeServer => {
                let b = Arc::clone(&self.bridge);
                std::thread::spawn(move || {
                    let _ = b.wake_server();
                });
            }
        }
        cx.notify();
    }

    fn handle_palette_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        if !self.palette_open {
            return;
        }
        let key = ev.keystroke.key.as_str();
        let cmds = filter_commands(&self.palette_query);
        match key {
            "escape" => {
                self.palette_open = false;
                self.palette_query.clear();
                self.palette_selected = 0;
                cx.notify();
            }
            "down" => {
                if !cmds.is_empty() {
                    self.palette_selected = (self.palette_selected + 1) % cmds.len();
                    cx.notify();
                }
            }
            "up" => {
                if !cmds.is_empty() {
                    self.palette_selected = (self.palette_selected + cmds.len() - 1) % cmds.len();
                    cx.notify();
                }
            }
            "enter" => {
                if let Some(cmd) = cmds.get(self.palette_selected) {
                    let action = cmd.action;
                    self.run_palette_action(action, cx);
                }
            }
            "backspace" => {
                self.palette_query.pop();
                self.palette_selected = 0;
                cx.notify();
            }
            "space" => {
                self.palette_query.push(' ');
                self.palette_selected = 0;
                cx.notify();
            }
            _ => {
                if !ev.keystroke.modifiers.control && !ev.keystroke.modifiers.alt {
                    if let Some(ref ch) = ev.keystroke.key_char {
                        self.palette_query.push_str(ch);
                        self.palette_selected = 0;
                        cx.notify();
                    } else if key.chars().count() == 1 {
                        self.palette_query.push_str(key);
                        self.palette_selected = 0;
                        cx.notify();
                    }
                }
            }
        }
    }

    fn pill(&self, label: impl Into<SharedString>, fg: Hsla, bg: Hsla) -> impl IntoElement {
        div()
            .px_2()
            .py(px(2.0))
            .rounded_full()
            .bg(bg)
            .text_color(fg)
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .child(label.into())
    }

    fn btn(
        &self,
        t: UiTheme,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        primary: bool,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .px_3()
            .h(px(28.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .when(primary, |el| el.bg(t.accent).text_color(rgb(0xffffff)))
            .when(!primary, |el| {
                el.bg(t.bg_subtle)
                    .border_1()
                    .border_color(t.border_strong)
                    .text_color(t.text)
            })
            .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
            .child(label.into())
    }

    fn switch_row(
        &self,
        t: UiTheme,
        id: impl Into<ElementId>,
        title: &'static str,
        subtitle: &'static str,
        on: bool,
        on_toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .w_full()
            .px_3()
            .py_2()
            .rounded(px(7.0))
            .bg(t.bg_subtle)
            .border_1()
            .border_color(t.border)
            .flex()
            .items_center()
            .justify_between()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| on_toggle(this, cx)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
                    .child(div().text_xs().text_color(t.text_muted).child(subtitle)),
            )
            .child(
                div()
                    .w(px(36.0))
                    .h(px(20.0))
                    .rounded_full()
                    .p(px(2.0))
                    .flex()
                    .items_center()
                    .when(on, |el| el.bg(t.accent).justify_end())
                    .when(!on, |el| el.bg(t.bg_input).border_1().border_color(t.border_strong).justify_start())
                    .child(
                        div()
                            .w(px(14.0))
                            .h(px(14.0))
                            .rounded_full()
                            .bg(if on { rgb(0xffffff).into() } else { t.text_secondary }),
                    ),
            )
    }

    fn render_compact_widget(&self, t: UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let st = &self.snapshot.status;
        let ready = self.snapshot.online && st.health == "Ready";
        let active_job = self.snapshot.jobs.iter().find(|j| j.status == "Printing");
        let pct = active_job.map(|j| j.progress_percent.clamp(0, 100) as f32 / 100.0).unwrap_or(0.0);
        let status_line = if let Some(j) = active_job {
            format!("Печать: {} ({}%)", j.name, j.progress_percent)
        } else {
            format!("{} · {}", self.snapshot.active_route.label_ru(), st.message)
        };

        div()
            .id("compact-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .p_3()
            .bg(t.bg_window)
            .text_color(t.text)
            .flex()
            .flex_col()
            .justify_between()
            .gap_2()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(first) = paths.paths().first() {
                    this.selected_file = Some(first.clone());
                    this.toggle_compact_widget(cx);
                    this.page = Page::QuickPrint;
                    this.trigger_capt_preview(cx);
                }
            }))
            .child(
                div()
                    .id("cw-drag")
                    .flex()
                    .items_center()
                    .justify_between()
                    .window_control_area(WindowControlArea::Drag)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(if ready { t.ok } else { t.warn }))
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Canon LBP2900")),
                    )
                    .child(self.pill(format!("{}% тонера", st.toner_remaining_percent), t.ok, t.ok_bg)),
            )
            .child(div().text_xs().text_color(t.text_secondary).child(status_line))
            .child(
                div()
                    .w_full()
                    .h(px(6.0))
                    .rounded_full()
                    .bg(t.bg_input)
                    .child(div().h_full().rounded_full().bg(t.ok).w(relative(pct))),
            )
            .child(
                div()
                    .id("cw-drop")
                    .py_3()
                    .px_2()
                    .rounded(px(8.0))
                    .bg(t.bg_subtle)
                    .border_1()
                    .border_dashed()
                    .border_color(t.border_strong)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(t.text_secondary)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| this.pick_file_and_open_print(cx)))
                    .child("Перетащите PDF или нажмите для выбора"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(self.btn(t, "cw-test", "Тест A4", false, |this, cx| {
                        let b = Arc::clone(&this.bridge);
                        std::thread::spawn(move || { let _ = b.print_test_page(); });
                        cx.notify();
                    }, cx))
                    .child(self.btn(t, "cw-expand", "Развернуть", true, |this, cx| {
                        this.toggle_compact_widget(cx);
                    }, cx)),
            )
    }

    fn render_titlebar(&self, t: UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.snapshot.online && self.snapshot.status.health == "Ready";
        let route_txt = self.snapshot.active_route.label_ru();
        let status_label = if !self.snapshot.online {
            "Подключение к :16310...".to_string()
        } else if let Some(ms) = self.snapshot.last_lan_ms {
            format!("{} · {route_txt} ({ms} мс)", self.snapshot.status.message)
        } else if let Some(ms) = self.snapshot.last_tuna_ms {
            format!("{} · {route_txt} ({ms} мс)", self.snapshot.status.message)
        } else {
            format!("{} · {route_txt}", self.snapshot.status.message)
        };

        div()
            .h(px(38.0))
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .pl_3()
            .bg(t.bg_titlebar)
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .id("tb-drag")
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .window_control_area(WindowControlArea::Drag)
                    .child(
                        div()
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded(px(5.0))
                            .bg(t.accent)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(rgb(0xffffff))
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .child("C"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(APP_WINDOW_TITLE),
                    )
                    .child(div().w(px(1.0)).h(px(14.0)).bg(t.border_strong))
                    .child(
                        div()
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .bg(if ready { t.ok } else { t.warn }),
                    )
                    .child(div().text_xs().text_color(t.text_secondary).child(status_label)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pr_1()
                    .child(
                        div()
                            .id("tb-widget")
                            .h(px(25.0))
                            .px_2()
                            .rounded(px(6.0))
                            .bg(t.bg_subtle)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .items_center()
                            .text_xs()
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_compact_widget(cx)))
                            .child("Виджет"),
                    )
                    .child(
                        div()
                            .id("tb-cmd")
                            .h(px(25.0))
                            .px_2()
                            .rounded(px(6.0))
                            .bg(t.bg_subtle)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .items_center()
                            .text_xs()
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.palette_open = !this.palette_open;
                                this.palette_query.clear();
                                this.palette_selected = 0;
                                cx.notify();
                            }))
                            .child("Ctrl+K"),
                    )
                    .child(
                        div()
                            .id("tb-theme")
                            .h(px(25.0))
                            .px_2()
                            .rounded(px(6.0))
                            .bg(t.bg_subtle)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .items_center()
                            .text_xs()
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_theme(cx)))
                            .child(if t.dark { "Светлая" } else { "Тёмная" }),
                    )
                    .child(
                        div()
                            .id("win-min")
                            .w(px(34.0))
                            .h(px(34.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .on_click(|_, window, _| window.minimize_window())
                            .child("—"),
                    )
                    .child(
                        div()
                            .id("win-max")
                            .w(px(34.0))
                            .h(px(34.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .on_click(|_, window, _| window.zoom_window())
                            .child("□"),
                    )
                    .child(
                        div()
                            .id("win-close")
                            .w(px(34.0))
                            .h(px(34.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .on_click(|_, window, _| window.remove_window())
                            .child("×"),
                    ),
            )
    }

    fn render_sidebar(&self, t: UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let active_jobs = self
            .snapshot
            .jobs
            .iter()
            .filter(|j| j.status == "Printing" || j.status == "Pending" || j.status == "WaitingDuplexFlip")
            .count();

        let host_label = self
            .snapshot
            .status
            .remote_host_name
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.snapshot.status.host_name.clone());

        div()
            .w(px(224.0))
            .h_full()
            .bg(t.bg_sidebar)
            .border_r_1()
            .border_color(t.border)
            .p_2()
            .flex()
            .flex_col()
            .justify_between()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().px_2().pt_2().pb_1().text_xs().text_color(t.text_muted).child("УПРАВЛЕНИЕ"))
                    .children(Page::ALL.into_iter().map(|p| {
                        let selected = self.page == p;
                        div()
                            .id(("nav", p as usize))
                            .w_full()
                            .px_3()
                            .py(px(7.0))
                            .rounded(px(7.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .when(selected, |el| {
                                el.bg(t.bg_card).border_1().border_color(t.border).text_color(t.text)
                            })
                            .when(!selected, |el| el.text_color(t.text_secondary))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.page = p;
                                if p == Page::Network {
                                    this.ensure_qr_image();
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .w(px(3.0))
                                            .h(px(14.0))
                                            .rounded_full()
                                            .bg(if selected { t.accent } else { rgba(0x00000000).into() }),
                                    )
                                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(p.title_ru())),
                            )
                            .when(p == Page::Queue && active_jobs > 0, |el| {
                                el.child(self.pill(format!("{active_jobs}"), t.accent_soft, t.accent_bg))
                            })
                    })),
            )
            .child(
                div()
                    .p_3()
                    .rounded(px(9.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(t.ok))
                                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("GPUI · D3D11")),
                            )
                            .child(div().text_xs().text_color(t.text_muted).child(format!("v{APP_VERSION}"))),
                    )
                    .child(div().text_xs().text_color(t.text_secondary).child(host_label))
                    .child(div().text_xs().text_color(t.text_muted).child("Вызов: Ctrl+Alt+P")),
            )
    }

    fn render_update_banner(&self, t: UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(ref chk) = self.snapshot.update_check else {
            return div().into_any_element();
        };
        if !chk.update_available {
            return div().into_any_element();
        }
        let tag = chk.tag_name.clone();
        div()
            .px_4()
            .py_3()
            .rounded(px(9.0))
            .bg(t.accent_bg)
            .border_1()
            .border_color(t.accent)
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(format!("Доступно обновление {tag} на GitHub")))
                    .child(div().text_xs().text_color(t.text_secondary).child("Проверка SHA-256, бэкап .bak и автоматический перезапуск")),
            )
            .child(self.btn(t, "banner-upd", "Обновить и перезапустить", true, |this, cx| {
                let b = Arc::clone(&this.bridge);
                std::thread::spawn(move || {
                    if let Err(e) = b.apply_update() {
                        b.set_notice(format!("Ошибка обновления: {e}"));
                    }
                });
                cx.notify();
            }, cx))
            .into_any_element()
    }

    fn render_overview(&self, t: UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let st = &self.snapshot.status;
        let active_jobs = self
            .snapshot
            .jobs
            .iter()
            .filter(|j| j.status == "Printing" || j.status == "Pending")
            .count();
        let total_30d: u32 = self.snapshot.history.daily30d.iter().map(|d| d.pages).sum();
        let health_ok = self.snapshot.online && st.health == "Ready";
        let route_val = match (self.snapshot.last_lan_ms, self.snapshot.last_tuna_ms) {
            (Some(ms), _) => format!("LAN {ms} мс"),
            (None, Some(ms)) => format!("Tuna {ms} мс"),
            _ => if st.server_online || health_ok { "Онлайн".into() } else { "Офлайн".into() },
        };

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .p_4()
                    .rounded(px(10.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Canon LBP2900"))
                                    .child(self.pill(
                                        if health_ok { "Готов к печати" } else { st.message.as_str() },
                                        if health_ok { t.ok } else { t.warn },
                                        if health_ok { t.ok_bg } else { t.warn_bg },
                                    ))
                                    .child(self.pill(self.snapshot.active_route.label_ru(), t.accent_soft, t.accent_bg)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(t.text_secondary)
                                    .child(format!(
                                        "Хост: {} · USB VID_04A9 / PID_2676 · Порог CAPT: {}",
                                        st.remote_host_name.as_deref().unwrap_or(&st.host_name),
                                        self.threshold
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(self.btn(t, "ov-test", "Пробная страница", false, |this, cx| {
                                let b = Arc::clone(&this.bridge);
                                std::thread::spawn(move || {
                                    let _ = b.print_test_page();
                                    tray::show_balloon_toast("Canon LBP2900", "Пробная страница отправлена");
                                });
                                cx.notify();
                            }, cx))
                            .child(self.btn(t, "ov-print", "DirectLook печать", true, |this, cx| {
                                this.page = Page::QuickPrint;
                                cx.notify();
                            }, cx)),
                    ),
            )
            .child(
                div()
                    .grid()
                    .grid_cols(4)
                    .gap_3()
                    .child(self.kpi_card(
                        t,
                        "Картридж 703",
                        format!("{}%", st.toner_remaining_percent),
                        format!("Остаток ~{} стр. · {} отп.", st.toner_remaining_pages, st.toner_physical_pages),
                        t.ok,
                        (st.toner_remaining_percent.clamp(0, 100) as f32) / 100.0,
                    ))
                    .child(self.kpi_card(
                        t,
                        "Сегодня / 30 дн.",
                        format!("{} / {}", st.pages_today, total_30d),
                        format!("За сессию: {} стр.", st.pages_session),
                        t.accent,
                        0.62,
                    ))
                    .child(self.kpi_card(
                        t,
                        "Канал связи",
                        route_val,
                        self.snapshot.active_route.label_ru().to_string(),
                        if self.snapshot.active_route == RouteState::TunaFailover { t.warn } else { t.accent_soft },
                        if st.server_online || health_ok { 1.0 } else { 0.2 },
                    ))
                    .child(self.kpi_card(
                        t,
                        "Очередь / Spool",
                        format!("{} / {}", active_jobs, st.buffered_count),
                        "Активных / буфер офлайн".to_string(),
                        if active_jobs > 0 { t.accent } else { t.text_muted },
                        if active_jobs > 0 { 0.7 } else { 0.08 },
                    )),
            )
            .child(
                div()
                    .grid()
                    .grid_cols(2)
                    .gap_3()
                    .child(
                        div()
                            .id("ov-drop")
                            .p_4()
                            .rounded(px(10.0))
                            .bg(t.bg_card)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("DirectLook: мгновенная печать"))
                                    .child(div().text_xs().text_color(t.text_secondary).child("Перетащите PDF, DOCX, PNG или JPG — покажем 1-битное превью")),
                            )
                            .child(
                                div()
                                    .id("ov-drop-btn")
                                    .py_8()
                                    .px_4()
                                    .rounded(px(8.0))
                                    .bg(t.bg_subtle)
                                    .border_1()
                                    .border_dashed()
                                    .border_color(t.border_strong)
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .gap_2()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| this.pick_file_and_open_print(cx)))
                                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.accent_soft).child("Выбрать файл для печати (rfd)"))
                                    .child(div().text_xs().text_color(t.text_muted).child("Проверка миллиметровки и тонких линий до печати")),
                            ),
                    )
                    .child(
                        div()
                            .p_4()
                            .rounded(px(10.0))
                            .bg(t.bg_card)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Интеграция Windows 11 и режимы"))
                            .child(self.switch_row(t, "sw-toner", "Экономия тонера", "Снижает плотность заливки на ~25%", self.toner_save, |this, cx| {
                                this.toner_save = !this.toner_save;
                                this.save_profile_async();
                                cx.notify();
                            }, cx))
                            .child(self.switch_row(t, "sw-duplex", "Мастер ручного дуплекса", "3-шаговая пауза и переворот пачки", self.manual_duplex, |this, cx| {
                                this.manual_duplex = !this.manual_duplex;
                                this.save_profile_async();
                                cx.notify();
                            }, cx))
                            .child(self.switch_row(t, "sw-toast", "Уведомления Windows 11", "Нет бумаги, крышка, Auto-Failover", self.toast_enabled, |this, cx| {
                                this.toast_enabled = !this.toast_enabled;
                                this.toast_flag.store(this.toast_enabled, Ordering::SeqCst);
                                this.save_ui_prefs_async();
                                cx.notify();
                            }, cx))
                            .child(self.switch_row(t, "sw-taskbar", "Прогресс в панели задач", "ITaskbarList3 на иконке приложения", self.taskbar_progress, |this, cx| {
                                this.taskbar_progress = !this.taskbar_progress;
                                this.taskbar_flag.store(this.taskbar_progress, Ordering::SeqCst);
                                this.save_ui_prefs_async();
                                cx.notify();
                            }, cx)),
                    ),
            )
    }

    fn kpi_card(&self, t: UiTheme, title: &'static str, value: String, footer: String, accent: Hsla, fill_ratio: f32) -> impl IntoElement {
        div()
            .p_3()
            .rounded(px(10.0))
            .bg(t.bg_card)
            .border_1()
            .border_color(t.border)
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_xs().text_color(t.text_secondary).child(title))
            .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(value))
            .child(div().w_full().h(px(5.0)).rounded_full().bg(t.bg_input).child(div().h_full().rounded_full().bg(accent).w(relative(fill_ratio.clamp(0.02, 1.0)))))
            .child(div().text_xs().text_color(t.text_muted).child(footer))
    }

    fn render_queue(&self, t: UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let jobs = self.snapshot.jobs.clone();
        let waiting_duplex = jobs.iter().any(|j| j.status == "WaitingDuplexFlip");

        div()
            .flex()
            .flex_col()
            .gap_3()
            // 3-step manual duplex guide card
            .child(
                div()
                    .p_4()
                    .rounded(px(10.0))
                    .bg(if waiting_duplex { t.accent_bg } else { t.bg_card })
                    .border_1()
                    .border_color(if waiting_duplex { t.accent } else { t.border })
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Пошаговый мастер ручного дуплекса"))
                            .child(self.pill(format!("Шаг {} из 3", self.duplex_step), t.accent_soft, t.accent_bg)),
                    )
                    .child(
                        div()
                            .grid()
                            .grid_cols(3)
                            .gap_2()
                            .children([
                                (1u8, "1. Лицевые стороны", "Печатаются нечётные страницы стопки"),
                                (2u8, "2. Переворот по длинному краю", "Поверните пачку лицом вниз и верхом вперёд"),
                                (3u8, "3. Оборотные стороны", "Вставьте в лоток и нажмите «Продолжить»"),
                            ].into_iter().map(|(s, title, desc)| {
                                let act = self.duplex_step == s;
                                div()
                                    .id(("dup-s", s as usize))
                                    .p_3()
                                    .rounded(px(8.0))
                                    .cursor_pointer()
                                    .when(act, |el| el.bg(t.accent_bg).border_1().border_color(t.accent))
                                    .when(!act, |el| el.bg(t.bg_subtle).border_1().border_color(t.border))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.duplex_step = s;
                                        cx.notify();
                                    }))
                                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                                    .child(div().text_xs().text_color(t.text_muted).child(desc))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .when(waiting_duplex, |el| {
                                el.child(self.btn(t, "dup-cont", "Продолжить печать оборота", true, |this, cx| {
                                    this.duplex_step = 3;
                                    let b = Arc::clone(&this.bridge);
                                    std::thread::spawn(move || { let _ = b.continue_duplex(); });
                                    cx.notify();
                                }, cx))
                            })
                            .when(!waiting_duplex, |el| {
                                el.child(self.btn(t, "dup-next", "Следующий шаг", false, |this, cx| {
                                    this.duplex_step = if this.duplex_step >= 3 { 1 } else { this.duplex_step + 1 };
                                    cx.notify();
                                }, cx))
                            }),
                    ),
            )
            // Jobs list
            .child(
                div()
                    .p_4()
                    .rounded(px(10.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when(jobs.is_empty(), |el| {
                        el.child(div().py_6().flex().items_center().justify_center().text_sm().text_color(t.text_muted).child("Очередь печати пуста."))
                    })
                    .children(jobs.into_iter().map(|j| {
                        let id = j.id;
                        let ratio = (j.progress_percent.clamp(0, 100) as f32) / 100.0;
                        let (fg, bg) = match j.status.as_str() {
                            "Completed" => (t.ok, t.ok_bg),
                            "Error" => (t.err, t.err_bg),
                            "WaitingDuplexFlip" => (t.warn, t.warn_bg),
                            _ => (t.accent_soft, t.accent_bg),
                        };
                        div()
                            .p_3()
                            .rounded(px(8.0))
                            .bg(t.bg_subtle)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(j.name))
                                            .child(self.pill(j.status, fg, bg)),
                                    )
                                    .child(div().text_xs().text_color(t.text_muted).child(format!("{} · {}/{} стр.", j.message, j.current_page, j.total_pages)))
                                    .child(div().w(px(220.0)).h(px(5.0)).rounded_full().bg(t.bg_input).child(div().h_full().rounded_full().bg(fg).w(relative(ratio)))),
                            )
                            .child(self.btn(t, ("cancel-job", id as usize), "Отменить", false, move |this, cx| {
                                let b = Arc::clone(&this.bridge);
                                std::thread::spawn(move || { let _ = b.cancel_job(id); });
                                cx.notify();
                            }, cx))
                    })),
            )
    }

    fn render_quick_print(&self, t: UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let sel_label = self
            .selected_file
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(|s| format!("Файл: {s}"))
            .unwrap_or_else(|| "Выберите PDF / PNG / DOCX для DirectLook превью".into());
        let pages_txt = if self.preview_total_pages <= 1 {
            "1 стр.".into()
        } else if self.selected_pages.is_empty()
            || self.selected_pages.len() == self.preview_total_pages as usize
        {
            format!("все {} стр.", self.preview_total_pages)
        } else {
            format!("стр.: {}", format_selected_pages(&self.selected_pages))
        };
        let win_end = (self.page_window_start + 7).min(self.preview_total_pages);
        let has_prev_win = self.page_window_start > 1;
        let has_next_win = win_end < self.preview_total_pages;

        div()
            .grid()
            .grid_cols(2)
            .gap_3()
            // Left: DirectLook 1-bit CAPT live preview
            .child(
                div()
                    .p_4()
                    .rounded(px(10.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("DirectLook: 1-битное превью CAPT"))
                            .when_some(self.preview_toner_est, |el, te| {
                                el.child(self.pill(format!("Тонер: ~{te:.2}%"), t.ok, t.ok_bg))
                            }),
                    )
                    .child(
                        div()
                            .h(px(330.0))
                            .w_full()
                            .rounded(px(8.0))
                            .bg(t.bg_subtle)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .p_2()
                            .when_some(self.preview_image.clone(), |el, im| {
                                el.child(img(im).h(px(310.0)).rounded(px(3.0)))
                            })
                            .when(self.preview_image.is_none(), |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(t.text_muted)
                                        .child(if self.preview_loading {
                                            "Рендеринг 1-битного превью..."
                                        } else {
                                            "Выберите файл справа — здесь появится точный 1-битный отпечаток"
                                        }),
                                )
                            }),
                    )
                    .when(self.selected_file.is_some(), |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .when(self.preview_total_pages <= 1, |row| {
                                    row.child(self.pill("1 стр. (весь документ)", t.accent_soft, t.accent_bg))
                                })
                                .when(self.preview_total_pages > 1, |row| {
                                    row.child(div().text_xs().text_color(t.text_secondary).child(format!("Стр. (всего {}):", self.preview_total_pages)))
                                        .when(has_prev_win, |r| {
                                            r.child(self.btn(t, "pg-prev", "‹", false, |this, cx| {
                                                this.page_window_start = this.page_window_start.saturating_sub(8).max(1);
                                                cx.notify();
                                            }, cx))
                                        })
                                        .children((self.page_window_start..=win_end).map(|n| {
                                            let chosen = self.selected_pages.contains(&n);
                                            self.btn(t, ("pg", n as usize), format!("{n}"), chosen, move |this, cx| {
                                                this.preview_page = n;
                                                if let Some(pos) = this.selected_pages.iter().position(|&x| x == n) {
                                                    if this.selected_pages.len() > 1 {
                                                        this.selected_pages.remove(pos);
                                                    }
                                                } else {
                                                    this.selected_pages.push(n);
                                                }
                                                this.trigger_capt_preview(cx);
                                            }, cx)
                                        }))
                                        .when(has_next_win, |r| {
                                            r.child(self.btn(t, "pg-next", "›", false, |this, cx| {
                                                this.page_window_start = (this.page_window_start + 8).min(this.preview_total_pages);
                                                cx.notify();
                                            }, cx))
                                        })
                                        .child(self.btn(t, "pg-all", "Все", self.selected_pages.len() == self.preview_total_pages as usize, |this, cx| {
                                            this.selected_pages = (1..=this.preview_total_pages).collect();
                                            cx.notify();
                                        }, cx))
                                }),
                        )
                    }),
            )
            // Right: Controls
            .child(
                div()
                    .p_4()
                    .rounded(px(10.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .id("qp-pick")
                            .p_3()
                            .rounded(px(8.0))
                            .bg(t.bg_subtle)
                            .border_1()
                            .border_dashed()
                            .border_color(t.border_strong)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.pick_file_and_open_print(cx)))
                            .child(div().text_sm().text_color(t.accent_soft).font_weight(FontWeight::MEDIUM).child(sel_label)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(t.text_secondary).child(format!("Порог чёрного: {}", self.threshold)))
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(self.btn(t, "thr-m", "−15", false, |this, cx| {
                                        this.threshold = (this.threshold - 15).max(60);
                                        this.trigger_capt_preview(cx);
                                    }, cx))
                                    .child(self.btn(t, "thr-p", "+15", false, |this, cx| {
                                        this.threshold = (this.threshold + 15).min(225);
                                        this.trigger_capt_preview(cx);
                                    }, cx)),
                            ),
                    )
                    .child(self.switch_row(t, "qp-grid", "Усиление тонких линий (Миллиметровка)", "Автопорог ≥ 195 для бледных сеток", self.grid_boost, |this, cx| {
                        this.grid_boost = !this.grid_boost;
                        if this.grid_boost {
                            this.threshold = this.threshold.max(195);
                        }
                        this.trigger_capt_preview(cx);
                    }, cx))
                    .child(
                        div()
                            .grid()
                            .grid_cols(2)
                            .gap_2()
                            .children([
                                (0, "Документ", "Порог 135"),
                                (3, "Чертёж / Сетка", "Порог 195"),
                                (1, "Фото / Графика", "Полутона"),
                                (2, "Эконом", "Порог 105"),
                            ].into_iter().map(|(code, title, desc)| {
                                let active = self.preset == code;
                                div()
                                    .id(("preset", code as usize))
                                    .p_2()
                                    .rounded(px(7.0))
                                    .cursor_pointer()
                                    .when(active, |el| el.bg(t.accent_bg).border_1().border_color(t.accent))
                                    .when(!active, |el| el.bg(t.bg_subtle).border_1().border_color(t.border))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.preset = code;
                                        match code {
                                            3 => { this.threshold = 195; this.grid_boost = true; }
                                            2 => { this.threshold = 105; this.grid_boost = false; }
                                            _ => { this.threshold = 135; this.grid_boost = false; }
                                        }
                                        this.save_profile_async();
                                        this.trigger_capt_preview(cx);
                                    }))
                                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                                    .child(div().text_xs().text_color(t.text_muted).child(desc))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .children([1, 2, 4].into_iter().map(|n| {
                                        self.btn(t, ("nup", n as usize), format!("{n}-Up"), self.n_up == n, move |this, cx| {
                                            this.n_up = n;
                                            this.save_profile_async();
                                            cx.notify();
                                        }, cx)
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(self.btn(t, "cp-m", "−", false, |this, cx| { this.copies = this.copies.saturating_sub(1).max(1); cx.notify(); }, cx))
                                    .child(div().px_2().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(format!("×{}", self.copies)))
                                    .child(self.btn(t, "cp-p", "+", false, |this, cx| { this.copies = (this.copies + 1).min(99); cx.notify(); }, cx)),
                            ),
                    )
                    .child(self.btn(t, "qp-send", format!("Печатать ({pages_txt})"), true, |this, cx| this.submit_selected_file(cx), cx)),
            )
    }

    fn render_analytics(&self, t: UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let counts: Vec<u32> = self.snapshot.history.daily30d.iter().map(|d| d.pages).collect();
        let bars = normalize_bars(&counts, 128.0, 4.0);
        let total_30d: u32 = counts.iter().sum();
        let fc = &self.snapshot.history.forecast;
        let days_left_txt = fc
            .estimated_days_left
            .map(|d| format!("~{d} дн."))
            .unwrap_or_else(|| "недостаточно данных".into());

        let indices = filter_history(&self.snapshot.history.records, self.hist_filter, "", |r| {
            (r.document_name.as_str(), r.source.as_str(), r.status.as_str())
        });

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .p_4()
                    .rounded(px(10.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Печать по дням (30 дней)"))
                            .child(self.pill(format!("Всего: {total_30d} стр. · Прогноз тонера: {days_left_txt}"), t.ok, t.ok_bg)),
                    )
                    .child(
                        div()
                            .h(px(140.0))
                            .w_full()
                            .flex()
                            .items_end()
                            .gap(px(4.0))
                            .children(bars.into_iter().enumerate().map(|(i, h)| {
                                let v = counts.get(i).copied().unwrap_or(0);
                                div().flex_1().h(px(h)).rounded_t(px(3.0)).bg(if v == 0 { t.border } else { t.accent })
                            })),
                    ),
            )
            .child(
                div()
                    .p_4()
                    .rounded(px(10.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("История заданий (JSONL)"))
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(self.btn(t, "hf-all", "Все", self.hist_filter == "all", |this, cx| { this.hist_filter = "all"; cx.notify(); }, cx))
                                    .child(self.btn(t, "hf-ok", "Успешно", self.hist_filter == "ok", |this, cx| { this.hist_filter = "ok"; cx.notify(); }, cx))
                                    .child(self.btn(t, "hf-err", "Ошибки", self.hist_filter == "err", |this, cx| { this.hist_filter = "err"; cx.notify(); }, cx)),
                            ),
                    )
                    .when(indices.is_empty(), |el| {
                        el.child(div().py_4().text_xs().text_color(t.text_muted).child("Записей по выбранному фильтру пока нет."))
                    })
                    .children(indices.into_iter().take(25).map(|idx| {
                        let r = &self.snapshot.history.records[idx];
                        let ok = r.status == "Completed";
                        div()
                            .px_3()
                            .py_2()
                            .rounded(px(7.0))
                            .bg(t.bg_subtle)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(t.text).child(r.document_name.clone()))
                                    .child(div().text_xs().text_color(t.text_muted).child(format!("{} · {} · {} стр.", r.source, &r.timestamp_utc[..r.timestamp_utc.len().min(16)], r.pages))),
                            )
                            .child(self.pill(if ok { "Успешно" } else { "Ошибка" }, if ok { t.ok } else { t.err }, if ok { t.ok_bg } else { t.err_bg }))
                    })),
            )
    }

    fn render_network(&self, t: UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let st = &self.snapshot.status;
        let qr = &self.snapshot.qr_info;
        let samples = &self.snapshot.rtt_history;
        let route_ok = self.snapshot.active_route == RouteState::Lan || self.snapshot.active_route == RouteState::LocalUsb;

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .grid()
                    .grid_cols(2)
                    .gap_3()
                    // Native QR Card
                    .child(
                        div()
                            .p_4()
                            .rounded(px(10.0))
                            .bg(t.bg_card)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .gap_4()
                            .items_center()
                            .child(
                                div()
                                    .w(px(164.0))
                                    .h(px(164.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(0xffffff))
                                    .p_2()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when_some(self.qr_image.clone(), |el, im| {
                                        el.child(img(im).size(px(156.0)))
                                    })
                                    .when(self.qr_image.is_none(), |el| {
                                        el.child(div().text_xs().text_color(rgb(0x64748b)).child("Загрузка QR..."))
                                    }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Умный QR-код (приложение + APK)"))
                                    .child(div().text_xs().text_color(t.text_muted).child("Есть приложение → подключит · Нет → скачает APK"))
                                    .child(div().text_xs().text_color(t.text_muted).child("PIN привязки (15 мин):"))
                                    .child(div().text_xl().font_weight(FontWeight::BOLD).text_color(t.accent_soft).child(qr.pin.clone().unwrap_or_else(|| "—".into())))
                                    .child(div().text_xs().text_color(t.text_secondary).child(format!(
                                        "Маршрут: {} · LAN: {}",
                                        if self.qr_mode == "lan" { "LAN /connect" } else { "HTTPS /connect" },
                                        st.remote_ip.as_deref().unwrap_or("—")
                                    )))
                                    .child(
                                        div()
                                            .flex()
                                            .gap_2()
                                            .child(self.btn(t, "qr-mode-rem", "HTTPS (любой Wi-Fi)", self.qr_mode == "remote", |this, cx| {
                                                this.qr_mode = "remote";
                                                let b = Arc::clone(&this.bridge);
                                                std::thread::spawn(move || b.set_qr_mode("remote"));
                                                cx.notify();
                                            }, cx))
                                            .child(self.btn(t, "qr-mode-lan", "Только LAN", self.qr_mode == "lan", |this, cx| {
                                                this.qr_mode = "lan";
                                                let b = Arc::clone(&this.bridge);
                                                std::thread::spawn(move || b.set_qr_mode("lan"));
                                                cx.notify();
                                            }, cx)),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .gap_2()
                                            .child(self.btn(t, "qr-regen", "Обновить PIN и QR", true, |this, cx| {
                                                let b = Arc::clone(&this.bridge);
                                                std::thread::spawn(move || { let _ = b.generate_new_pin(); });
                                                cx.notify();
                                            }, cx))
                                            .child(self.btn(t, "net-wol", "Wake-on-LAN", false, |this, cx| {
                                                let b = Arc::clone(&this.bridge);
                                                std::thread::spawn(move || { let _ = b.wake_server(); });
                                                cx.notify();
                                            }, cx)),
                                    ),
                            ),
                    )
                    // Auto-Failover Priority Card
                    .child(
                        div()
                            .p_4()
                            .rounded(px(10.0))
                            .bg(t.bg_card)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Auto-Failover маршрутизация"))
                                    .child(self.pill(self.snapshot.active_route.label_ru(), if route_ok { t.ok } else { t.warn }, if route_ok { t.ok_bg } else { t.warn_bg })),
                            )
                            .child(div().p_2().rounded(px(7.0)).bg(t.bg_subtle).border_1().border_color(t.border).text_xs().text_color(t.text).child(format!(
                                "1. LAN Wi-Fi ({}) — {}",
                                st.remote_ip.as_deref().unwrap_or("—"),
                                self.snapshot.last_lan_ms.map(|m| format!("{m} мс")).unwrap_or_else(|| "недоступен".into())
                            )))
                            .child(div().p_2().rounded(px(7.0)).bg(t.bg_subtle).border_1().border_color(t.border).text_xs().text_color(t.text).child(format!(
                                "2. Tuna HTTPS — {}",
                                self.snapshot.last_tuna_ms.map(|m| format!("{m} мс")).unwrap_or_else(|| "ожидание".into())
                            )))
                            .child(div().p_2().rounded(px(7.0)).bg(t.bg_subtle).border_1().border_color(t.border).text_xs().text_color(t.text).child(format!(
                                "3. Offline Spool — {} / 20 заданий в буфере",
                                st.buffered_count
                            ))),
                    ),
            )
            // 60s RTT Telemetry Bar Chart
            .child(
                div()
                    .p_4()
                    .rounded(px(10.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Телеметрия задержек (последние 60 сек)"))
                            .child(div().text_xs().text_color(t.text_muted).child("Синий — LAN · Зелёный — Tuna HTTPS · Красный — обрыв")),
                    )
                    .child(
                        div()
                            .h(px(110.0))
                            .w_full()
                            .flex()
                            .items_end()
                            .gap(px(2.0))
                            .when(samples.is_empty(), |el| {
                                el.child(div().text_xs().text_color(t.text_muted).child("Сбор первых точек RTT..."))
                            })
                            .children(samples.iter().map(|s| {
                                let (h, col) = if let Some(ms) = s.lan_ms {
                                    (((ms as f32) * 1.4).clamp(6.0, 100.0), t.accent)
                                } else if let Some(ms) = s.tuna_ms {
                                    (((ms as f32) * 1.1).clamp(10.0, 100.0), t.ok)
                                } else {
                                    (16.0, t.err)
                                };
                                div().flex_1().h(px(h)).rounded_t(px(2.0)).bg(col)
                            })),
                    ),
            )
    }

    fn render_diagnostics(&self, t: UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let upd = &self.snapshot.update_cfg;
        let chk = &self.snapshot.update_check;
        let log_indices = filter_logs(&self.snapshot.logs.entries, self.log_level, "", |e| {
            (e.level.as_str(), e.message.as_str())
        });

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .grid()
                    .grid_cols(4)
                    .gap_3()
                    .child(self.health_tile(t, "USB CAPT", "VID_04A9 / PID_2676", true))
                    .child(self.health_tile(t, "IPP / HTTP мост", "127.0.0.1:16310", self.snapshot.online))
                    .child(self.health_tile(t, "UDP Discovery", "Порт :16311", self.snapshot.online))
                    .child(self.health_tile(t, "Tuna HTTPS", self.snapshot.last_tuna_ms.map(|m| format!("{m} мс")).as_deref().unwrap_or("Локально"), self.snapshot.last_tuna_ms.is_some())),
            )
            .child(
                div()
                    .p_4()
                    .rounded(px(10.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Автообновление через GitHub Releases"))
                            .child(self.pill(
                                format!("{} · Встроен", if upd.github_repo.is_empty() { "DMITR-laba/canon-lbp2900" } else { &upd.github_repo }),
                                t.ok,
                                t.ok_bg,
                            )),
                    )
                    .when_some(chk.clone(), |el, c| {
                        el.child(div().text_xs().text_color(t.text_secondary).child(format!(
                            "Текущая: v{} · GitHub: {} · exe={} apk={} SHA256={}",
                            c.current_version,
                            c.tag_name,
                            if c.has_exe_asset { "да" } else { "нет" },
                            if c.has_apk_asset { "да" } else { "нет" },
                            if c.has_sha256_sums { "да" } else { "нет" },
                        )))
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(self.btn(t, "upd-check", "Проверить обновления", true, |this, cx| {
                                let b = Arc::clone(&this.bridge);
                                std::thread::spawn(move || { let _ = b.check_updates(); });
                                cx.notify();
                            }, cx))
                            .child(self.btn(t, "upd-open", "Релизы на GitHub", false, |_, _| {
                                win_shell::open_url_in_default_browser("https://github.com/DMITR-laba/canon-lbp2900/releases");
                            }, cx)),
                    ),
            )
            .child(
                div()
                    .p_4()
                    .rounded(px(10.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Живые логи (ротация 5 × 2 МБ)"))
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .children(["ALL", "INFO", "WARN", "ERROR"].into_iter().enumerate().map(|(i, lvl)| {
                                        self.btn(t, ("lvl", i), lvl, self.log_level == lvl, move |this, cx| {
                                            this.log_level = lvl;
                                            cx.notify();
                                        }, cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .p_3()
                            .rounded(px(8.0))
                            .bg(t.bg_input)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .when(log_indices.is_empty(), |el| {
                                el.child(div().text_xs().text_color(t.text_muted).child("Логов по фильтру нет."))
                            })
                            .children(log_indices.into_iter().take(20).map(|idx| {
                                let entry = &self.snapshot.logs.entries[idx];
                                let lvl_color = match entry.level.as_str() {
                                    "ERROR" => t.err,
                                    "WARN" => t.warn,
                                    _ => t.accent_soft,
                                };
                                div()
                                    .flex()
                                    .gap_2()
                                    .text_xs()
                                    .child(div().text_color(t.text_muted).child(entry.timestamp.clone()))
                                    .child(div().w(px(42.0)).font_weight(FontWeight::SEMIBOLD).text_color(lvl_color).child(entry.level.clone()))
                                    .child(div().text_color(t.text).child(entry.message.clone()))
                            })),
                    ),
            )
    }

    fn health_tile(&self, t: UiTheme, title: &'static str, meta: &str, ok: bool) -> impl IntoElement {
        div()
            .p_3()
            .rounded(px(8.0))
            .bg(t.bg_card)
            .border_1()
            .border_color(t.border)
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                    .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(if ok { t.ok } else { t.warn })),
            )
            .child(div().text_xs().text_color(t.text_muted).child(meta.to_string()))
    }

    fn render_palette(&self, t: UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let cmds = filter_commands(&self.palette_query);
        let q_display = if self.palette_query.is_empty() {
            "Начните вводить команду (↑/↓/Enter)...".to_string()
        } else {
            self.palette_query.clone()
        };
        let q_color = if self.palette_query.is_empty() { t.text_muted } else { t.text };

        div()
            .id("pal-overlay")
            .absolute()
            .inset_0()
            .bg(rgba(0x00000088))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|this, _, _, cx| {
                this.palette_open = false;
                cx.notify();
            }))
            .child(
                div()
                    .id("pal-box")
                    .w(px(540.0))
                    .rounded(px(12.0))
                    .bg(t.bg_card)
                    .border_1()
                    .border_color(t.border_strong)
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded(px(7.0))
                            .bg(t.bg_input)
                            .border_1()
                            .border_color(t.accent)
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().text_color(q_color).child(q_display))
                            .child(div().text_xs().text_color(t.text_muted).child("ESC · Ctrl+Alt+P")),
                    )
                    .when(cmds.is_empty(), |el| {
                        el.child(div().py_4().text_center().text_xs().text_color(t.text_muted).child("Команды не найдены"))
                    })
                    .children(cmds.into_iter().enumerate().map(|(i, c)| {
                        let action = c.action;
                        let sel = i == self.palette_selected;
                        div()
                            .id(("pal", i))
                            .px_3()
                            .py_2()
                            .rounded(px(7.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .when(sel, |el| el.bg(t.accent_bg))
                            .on_click(cx.listener(move |this, _, _, cx| this.run_palette_action(action, cx)))
                            .child(div().text_sm().text_color(if sel { t.accent_soft } else { t.text }).child(c.label))
                            .child(div().text_xs().text_color(t.text_muted).child(c.hint))
                    }))
                    .when(!self.snapshot.history.records.is_empty(), |el| {
                        el.child(div().px_3().pt_2().text_xs().text_color(t.text_muted).child("НЕДАВНИЕ ФАЙЛЫ (ИЗ ИСТОРИИ)"))
                            .children(self.snapshot.history.records.iter().take(3).enumerate().map(|(i, r)| {
                                div()
                                    .id(("pal-rec", i))
                                    .px_3()
                                    .py_1()
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_xs()
                                    .text_color(t.text_secondary)
                                    .child(r.document_name.clone())
                                    .child(format!("{} стр.", r.pages))
                            }))
                    }),
            )
    }
}

impl Focusable for CanonStudioView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for CanonStudioView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = UiTheme::from_mode(self.theme_mode);
        if self.compact_mode {
            return self.render_compact_widget(t, cx).into_any_element();
        }

        let content = match self.page {
            Page::Overview => self.render_overview(t, cx).into_any_element(),
            Page::Queue => self.render_queue(t, cx).into_any_element(),
            Page::QuickPrint => self.render_quick_print(t, cx).into_any_element(),
            Page::Analytics => self.render_analytics(t, cx).into_any_element(),
            Page::Network => self.render_network(t, cx).into_any_element(),
            Page::Diagnostics => self.render_diagnostics(t, cx).into_any_element(),
        };

        div()
            .id("root-studio")
            .track_focus(&self.focus_handle)
            .key_context("CanonStudio")
            .on_key_down(cx.listener(|this, ev, _, cx| this.handle_palette_key_down(ev, cx)))
            .on_action(cx.listener(|this, _: &TogglePalette, _, cx| {
                this.palette_open = !this.palette_open;
                this.palette_query.clear();
                this.palette_selected = 0;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CloseOverlay, _, cx| {
                this.palette_open = false;
                cx.notify();
            }))
            .on_action(|_: &QuitApp, _, cx| cx.quit())
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(first) = paths.paths().first() {
                    this.selected_file = Some(first.clone());
                    this.preview_page = 1;
                    this.preview_total_pages = 1;
                    this.page_window_start = 1;
                    this.selected_pages = vec![1];
                    this.page = Page::QuickPrint;
                    this.trigger_capt_preview(cx);
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg_window)
            .text_color(t.text)
            .child(self.render_titlebar(t, cx))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .overflow_hidden()
                    .child(self.render_sidebar(t, cx))
                    .child(
                        div()
                            .id("main-scroll")
                            .flex_1()
                            .h_full()
                            .overflow_y_scroll()
                            .p_5()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(self.render_update_banner(t, cx))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(self.page.title_ru()))
                                            .child(div().text_xs().text_color(t.text_secondary).child(self.page.subtitle_ru())),
                                    )
                                    .when_some(self.snapshot.last_notice.clone(), |el, note| {
                                        el.child(
                                            div()
                                                .id("notice-dismiss")
                                                .cursor_pointer()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.bridge.clear_notice();
                                                    this.snapshot.last_notice = None;
                                                    cx.notify();
                                                }))
                                                .child(self.pill(format!("{note}  ×"), t.accent_soft, t.accent_bg)),
                                        )
                                    }),
                            )
                            .child(content),
                    ),
            )
            .when(self.palette_open, |el| el.child(self.render_palette(t, cx)))
            .into_any_element()
    }
}

pub fn run_native_window(bridge: Arc<BridgeClient>, initial_theme: ThemeMode, quit_flag: Arc<AtomicBool>) {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.bind_keys([
                KeyBinding::new("ctrl-k", TogglePalette, Some("CanonStudio")),
                KeyBinding::new("escape", CloseOverlay, Some("CanonStudio")),
                KeyBinding::new("ctrl-q", QuitApp, Some("CanonStudio")),
            ]);

            let opts = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some(APP_WINDOW_TITLE.into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::centered(None, size(px(1240.0), px(820.0)), cx)),
                window_background: WindowBackgroundAppearance::MicaBackdrop,
                ..Default::default()
            };

            let b = Arc::clone(&bridge);
            let _ = gpui_kit::open_window(opts, cx, move |window, cx| {
                window.set_window_title(APP_WINDOW_TITLE);
                cx.new(|cx| CanonStudioView::new(b, initial_theme, cx))
            });

            let qf = Arc::clone(&quit_flag);
            cx.on_window_closed(move |cx, _| {
                if qf.load(Ordering::SeqCst) {
                    cx.quit();
                }
            })
            .detach();
        });
}
