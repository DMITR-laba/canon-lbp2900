pub mod bridge_client;
pub mod theme;

use crate::tray;
use crate::win_shell::{self, APP_WINDOW_TITLE};
use bridge_client::{BridgeClient, UiSnapshot};
use canon_view_logic::{
    filter_commands, filter_history, filter_logs, normalize_bars, Page, PaletteAction, ThemeMode,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use theme::UiTheme;

actions!(canon_studio, [TogglePalette, CloseOverlay, QuitApp]);

pub struct CanonStudioView {
    bridge: Arc<BridgeClient>,
    snapshot: UiSnapshot,
    page: Page,
    theme_mode: ThemeMode,
    palette_open: bool,
    palette_query: String,
    hist_filter: &'static str,
    log_level: &'static str,
    selected_file: Option<PathBuf>,
    copies: u32,
    n_up: i32,
    preset: i32,
    toner_save: bool,
    manual_duplex: bool,
    toast_enabled: bool,
    taskbar_progress: bool,
    mica_applied: bool,
    focus_handle: FocusHandle,
}

impl CanonStudioView {
    pub fn new(
        bridge: Arc<BridgeClient>,
        initial_theme: ThemeMode,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let snap = bridge.snapshot.lock().unwrap().clone();

        // Poll bridge snapshot in a background task and refresh UI every second
        let bg_bridge = Arc::clone(&bridge);
        cx.spawn(async move |this, cx| {
            let taskbar = win_shell::TaskbarProgress::new();
            loop {
                let (tb_pct, toast) = bg_bridge.refresh_once();
                let updated = bg_bridge.snapshot.lock().unwrap().clone();
                let keep_going = this
                    .update(cx, |view, cx| {
                        view.snapshot = updated;
                        if let Some(hwnd) = win_shell::find_app_hwnd(APP_WINDOW_TITLE) {
                            if !view.mica_applied {
                                win_shell::apply_win11_backdrop(hwnd, view.theme_mode == ThemeMode::Dark);
                                view.mica_applied = true;
                            }
                            if view.taskbar_progress {
                                taskbar.set(hwnd, tb_pct);
                            } else {
                                taskbar.set(hwnd, None);
                            }
                        }
                        if view.toast_enabled {
                            if let Some((t, b)) = toast {
                                tray::show_balloon_toast(&t, &b);
                            }
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(1000))
                    .await;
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
            hist_filter: "all",
            log_level: "ALL",
            selected_file: None,
            copies: 1,
            n_up: 1,
            preset: 0,
            toner_save: false,
            manual_duplex: true,
            toast_enabled: true,
            taskbar_progress: true,
            mica_applied: false,
            focus_handle,
        }
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.theme_mode = self.theme_mode.toggle();
        if let Some(hwnd) = win_shell::find_app_hwnd(APP_WINDOW_TITLE) {
            win_shell::apply_win11_backdrop(hwnd, self.theme_mode == ThemeMode::Dark);
        }
        let b = Arc::clone(&self.bridge);
        let th = self.theme_mode.as_str().to_string();
        let te = self.toast_enabled;
        let tp = self.taskbar_progress;
        std::thread::spawn(move || {
            let _ = b.save_ui_prefs(&th, te, tp);
        });
        cx.notify();
    }

    fn save_profile_async(&self) {
        let b = Arc::clone(&self.bridge);
        let (pr, ts, md, nup) = (self.preset, self.toner_save, self.manual_duplex, self.n_up);
        std::thread::spawn(move || {
            let _ = b.save_profile(pr, ts, md, nup);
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

    fn pick_file_and_open_print(&mut self, cx: &mut Context<Self>) {
        let picked = rfd::FileDialog::new()
            .add_filter("Документы и фото", &["pdf", "png", "jpg", "jpeg", "bmp", "docx"])
            .pick_file();
        if let Some(path) = picked {
            self.selected_file = Some(path);
            self.page = Page::QuickPrint;
            cx.notify();
        }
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
        let md = self.manual_duplex;
        let ts = self.toner_save;
        self.page = Page::Queue;
        std::thread::spawn(move || {
            if let Err(e) = b.print_file(&path, copies, "", n_up, preset, md, ts) {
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
                win_shell::open_url_in_default_browser(self.bridge.base_url());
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
            .h(px(30.0))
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

    fn render_titlebar(&self, t: UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.snapshot.online && self.snapshot.status.health == "Ready";
        let status_label = if !self.snapshot.online {
            "Подключение к :16310...".to_string()
        } else if let Some(ref ip) = self.snapshot.status.remote_ip {
            format!("{} · LAN {ip}", self.snapshot.status.message)
        } else {
            self.snapshot.status.message.clone()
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
                            .id("tb-cmd")
                            .h(px(25.0))
                            .px_2()
                            .rounded(px(6.0))
                            .bg(t.bg_subtle)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.palette_open = !this.palette_open;
                                cx.notify();
                            }))
                            .child("Команды  Ctrl+K"),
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
                            .w(px(36.0))
                            .h(px(36.0))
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
                            .w(px(36.0))
                            .h(px(36.0))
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
                            .w(px(36.0))
                            .h(px(36.0))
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
                    .child(
                        div()
                            .px_2()
                            .pt_2()
                            .pb_1()
                            .text_xs()
                            .text_color(t.text_muted)
                            .child("УПРАВЛЕНИЕ"),
                    )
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
                                el.bg(t.bg_card)
                                    .border_1()
                                    .border_color(t.border)
                                    .text_color(t.text)
                            })
                            .when(!selected, |el| el.text_color(t.text_secondary))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.page = p;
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
                            .child(div().text_xs().text_color(t.text_muted).child("v3.0.0")),
                    )
                    .child(div().text_xs().text_color(t.text_secondary).child(host_label))
                    .child(
                        div()
                            .text_xs()
                            .text_color(t.text_muted)
                            .child(if self.snapshot.online { "HTTP/IPP :16310 активен" } else { "Ожидание моста..." }),
                    ),
            )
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

        div()
            .flex()
            .flex_col()
            .gap_3()
            // Hero card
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
                                    .child(self.pill(st.role.clone(), t.accent_soft, t.accent_bg)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(t.text_secondary)
                                    .child(format!(
                                        "Хост: {} · USB VID_04A9 / PID_2676 · Профиль A4 600 DPI",
                                        st.remote_host_name.as_deref().unwrap_or(&st.host_name)
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(self.btn(
                                t,
                                "ov-test",
                                "Пробная страница",
                                false,
                                |this, cx| {
                                    let b = Arc::clone(&this.bridge);
                                    std::thread::spawn(move || {
                                        let _ = b.print_test_page();
                                        tray::show_balloon_toast("Canon LBP2900", "Пробная страница отправлена");
                                    });
                                    cx.notify();
                                },
                                cx,
                            ))
                            .child(self.btn(
                                t,
                                "ov-print",
                                "Быстрая печать",
                                true,
                                |this, cx| {
                                    this.page = Page::QuickPrint;
                                    cx.notify();
                                },
                                cx,
                            )),
                    ),
            )
            // 4 KPI Cards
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
                        if st.server_online || health_ok { "Онлайн".to_string() } else { "Офлайн".to_string() },
                        st.remote_url.clone().filter(|u| !u.is_empty()).unwrap_or_else(|| "Локальный USB".into()),
                        if st.server_online || health_ok { t.accent_soft } else { t.warn },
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
            // Drag & Drop + Win11 Integration switches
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
                                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Мгновенная печать (Drag & Drop)"))
                                    .child(div().text_xs().text_color(t.text_secondary).child("Перетащите PDF, DOCX, PNG или JPG прямо в это окно")),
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
                                    .child(div().text_xs().text_color(t.text_muted).child("Автоматическая подгонка под A4 CAPT")),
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
                            .child(self.switch_row(
                                t,
                                "sw-toner",
                                "Экономия тонера",
                                "Снижает плотность заливки на ~25%",
                                self.toner_save,
                                |this, cx| {
                                    this.toner_save = !this.toner_save;
                                    this.save_profile_async();
                                    cx.notify();
                                },
                                cx,
                            ))
                            .child(self.switch_row(
                                t,
                                "sw-duplex",
                                "Мастер ручного дуплекса",
                                "Пауза и подсказка переворота бумаги",
                                self.manual_duplex,
                                |this, cx| {
                                    this.manual_duplex = !this.manual_duplex;
                                    this.save_profile_async();
                                    cx.notify();
                                },
                                cx,
                            ))
                            .child(self.switch_row(
                                t,
                                "sw-toast",
                                "Уведомления Windows 11",
                                "Нет бумаги, открыта крышка, дуплекс",
                                self.toast_enabled,
                                |this, cx| {
                                    this.toast_enabled = !this.toast_enabled;
                                    this.save_ui_prefs_async();
                                    cx.notify();
                                },
                                cx,
                            ))
                            .child(self.switch_row(
                                t,
                                "sw-taskbar",
                                "Прогресс в панели задач",
                                "ITaskbarList3 на иконке приложения",
                                self.taskbar_progress,
                                |this, cx| {
                                    this.taskbar_progress = !this.taskbar_progress;
                                    this.save_ui_prefs_async();
                                    cx.notify();
                                },
                                cx,
                            )),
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
            .child(
                div()
                    .w_full()
                    .h(px(5.0))
                    .rounded_full()
                    .bg(t.bg_input)
                    .child(div().h_full().rounded_full().bg(accent).w(relative(fill_ratio.clamp(0.02, 1.0)))),
            )
            .child(div().text_xs().text_color(t.text_muted).child(footer))
    }

    fn render_queue(&self, t: UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let jobs = self.snapshot.jobs.clone();
        let waiting_duplex = jobs.iter().any(|j| j.status == "WaitingDuplexFlip");

        div()
            .flex()
            .flex_col()
            .gap_3()
            .when(waiting_duplex, |el| {
                el.child(
                    div()
                        .p_4()
                        .rounded(px(10.0))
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
                                .gap(px(2.0))
                                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Ожидание ручного переворота бумаги"))
                                .child(div().text_xs().text_color(t.text_secondary).child("Переверните стопку по длинному краю и вставьте в лоток подачи")),
                        )
                        .child(self.btn(
                            t,
                            "dup-cont",
                            "Продолжить печать оборота",
                            true,
                            |this, cx| {
                                let b = Arc::clone(&this.bridge);
                                std::thread::spawn(move || {
                                    let _ = b.continue_duplex();
                                });
                                cx.notify();
                            },
                            cx,
                        )),
                )
            })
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
                        el.child(
                            div()
                                .py_8()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_sm()
                                .text_color(t.text_muted)
                                .child("Очередь печати пуста. Выберите файл во вкладке «Быстрая печать» или нажмите «Пробная страница»."),
                        )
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
                                    .child(
                                        div()
                                            .w(px(220.0))
                                            .h(px(5.0))
                                            .rounded_full()
                                            .bg(t.bg_input)
                                            .child(div().h_full().rounded_full().bg(fg).w(relative(ratio))),
                                    ),
                            )
                            .child(self.btn(
                                t,
                                ("cancel-job", id as usize),
                                "Отменить",
                                false,
                                move |this, cx| {
                                    let b = Arc::clone(&this.bridge);
                                    std::thread::spawn(move || {
                                        let _ = b.cancel_job(id);
                                    });
                                    cx.notify();
                                },
                                cx,
                            ))
                    })),
            )
    }

    fn render_quick_print(&self, t: UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let sel_label = self
            .selected_file
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(|s| format!("Выбран файл: {s}"))
            .unwrap_or_else(|| "Файл не выбран (нажмите кнопку ниже или перетащите файл в окно)".into());

        div()
            .grid()
            .grid_cols(2)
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
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Выбор документа и параметры"))
                    .child(
                        div()
                            .id("qp-pick")
                            .p_5()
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
                            .gap_2()
                            .child(div().text_xs().text_color(t.text_secondary).child("Страниц на листе (N-Up):"))
                            .children([1, 2, 4].into_iter().map(|n| {
                                self.btn(
                                    t,
                                    ("nup", n as usize),
                                    format!("{n}-Up"),
                                    self.n_up == n,
                                    move |this, cx| {
                                        this.n_up = n;
                                        this.save_profile_async();
                                        cx.notify();
                                    },
                                    cx,
                                )
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_xs().text_color(t.text_secondary).child("Копий:"))
                            .child(self.btn(t, "cp-minus", "−", false, |this, cx| { this.copies = this.copies.saturating_sub(1).max(1); cx.notify(); }, cx))
                            .child(div().px_2().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(format!("{}", self.copies)))
                            .child(self.btn(t, "cp-plus", "+", false, |this, cx| { this.copies = (this.copies + 1).min(99); cx.notify(); }, cx)),
                    )
                    .child(self.btn(t, "qp-send", "Отправить в печать", true, |this, cx| this.submit_selected_file(cx), cx)),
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
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Профиль качества (CAPT)"))
                    .children([
                        (0, "Документ", "Чёткий текст, порог 135"),
                        (1, "Чертёж / Миллиметровка", "Усиление тонких линий"),
                        (2, "Фото / Графика", "Дизеринг полутонов"),
                        (3, "Эконом", "Минимум тонера для черновиков"),
                    ].into_iter().map(|(code, title, desc)| {
                        let active = self.preset == code;
                        div()
                            .id(("preset", code as usize))
                            .p_3()
                            .rounded(px(8.0))
                            .cursor_pointer()
                            .when(active, |el| el.bg(t.accent_bg).border_1().border_color(t.accent))
                            .when(!active, |el| el.bg(t.bg_subtle).border_1().border_color(t.border))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.preset = code;
                                this.save_profile_async();
                                cx.notify();
                            }))
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                            .child(div().text_xs().text_color(t.text_muted).child(desc))
                    })),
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
                            .pt_2()
                            .children(bars.into_iter().enumerate().map(|(i, h)| {
                                let v = counts.get(i).copied().unwrap_or(0);
                                div()
                                    .flex_1()
                                    .h(px(h))
                                    .rounded_t(px(3.0))
                                    .bg(if v == 0 { t.border } else { t.accent })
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
                        el.child(div().py_4().text_xs().text_color(t.text_muted).child("Записей за выбранный фильтр пока нет."))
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
        div()
            .grid()
            .grid_cols(2)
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
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Подключение телефона и Tuna HTTPS"))
                    .child(
                        div()
                            .p_3()
                            .rounded(px(8.0))
                            .bg(t.bg_subtle)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(t.text_muted).child("PIN привязки (15 мин)"))
                            .child(div().text_xl().font_weight(FontWeight::BOLD).text_color(t.accent_soft).child(qr.pin.clone().unwrap_or_else(|| "Откройте Smart QR".into())))
                            .child(div().text_xs().text_color(t.text_secondary).child(format!("LAN: {}", st.remote_ip.as_deref().unwrap_or("—"))))
                            .child(div().text_xs().text_color(t.text_secondary).child(format!("HTTPS: {}", st.remote_url.as_deref().unwrap_or("не задан")))),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(self.btn(t, "net-qr", "Открыть Smart QR", true, |this, _| {
                                win_shell::open_url_in_default_browser(this.bridge.base_url());
                            }, cx))
                            .child(self.btn(t, "net-wol", "Разбудить сервер (WoL)", false, |this, cx| {
                                let b = Arc::clone(&this.bridge);
                                std::thread::spawn(move || { let _ = b.wake_server(); });
                                cx.notify();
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
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Узлы и буфер Offline Spool"))
                    .child(div().p_3().rounded(px(7.0)).bg(t.bg_subtle).border_1().border_color(t.border).text_xs().text_color(t.text).child(format!("Роль: {} · Локальный хост: {}", st.role, st.host_name)))
                    .child(div().p_3().rounded(px(7.0)).bg(t.bg_subtle).border_1().border_color(t.border).text_xs().text_color(t.text).child(format!("Удалённый сервер: {} ({})", st.remote_host_name.as_deref().unwrap_or("—"), if st.server_online { "В сети" } else { "Не в сети" })))
                    .child(div().p_3().rounded(px(7.0)).bg(t.bg_subtle).border_1().border_color(t.border).text_xs().text_color(t.text).child(format!("Offline Spool: {} заданий ожидают отправки", st.buffered_count))),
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
            // 4 subsystem tiles
            .child(
                div()
                    .grid()
                    .grid_cols(4)
                    .gap_3()
                    .child(self.health_tile(t, "USB CAPT", "VID_04A9 / PID_2676", true))
                    .child(self.health_tile(t, "IPP / HTTP мост", "127.0.0.1:16310", self.snapshot.online))
                    .child(self.health_tile(t, "UDP Discovery", "Порт :16311", self.snapshot.online))
                    .child(self.health_tile(t, "Tuna HTTPS", self.snapshot.status.remote_url.as_deref().unwrap_or("Локально"), self.snapshot.status.remote_url.is_some())),
            )
            // Built-in GitHub updater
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
                        el.child(
                            div()
                                .text_xs()
                                .text_color(t.text_secondary)
                                .child(format!(
                                    "Текущая: v{} · GitHub: {} · exe={} apk={} SHA256={}",
                                    c.current_version,
                                    c.tag_name,
                                    if c.has_exe_asset { "да" } else { "нет" },
                                    if c.has_apk_asset { "да" } else { "нет" },
                                    if c.has_sha256_sums { "да" } else { "нет" },
                                )),
                        )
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
            // Log viewer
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
                    .w(px(500.0))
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
                            .border_b_1()
                            .border_color(t.border)
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Командная палитра"))
                            .child(div().text_xs().text_color(t.text_muted).child("ESC закрыть")),
                    )
                    .children(cmds.into_iter().enumerate().map(|(i, c)| {
                        let action = c.action;
                        div()
                            .id(("pal", i))
                            .px_3()
                            .py_2()
                            .rounded(px(7.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .hover(|s| s.bg(t.accent_bg))
                            .on_click(cx.listener(move |this, _, _, cx| this.run_palette_action(action, cx)))
                            .child(div().text_sm().text_color(t.text).child(c.label))
                            .child(div().text_xs().text_color(t.text_muted).child(c.hint))
                    })),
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
            .on_action(cx.listener(|this, _: &TogglePalette, _, cx| {
                this.palette_open = !this.palette_open;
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
                    this.page = Page::QuickPrint;
                    cx.notify();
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
                                        el.child(self.pill(note, t.accent_soft, t.accent_bg))
                                    }),
                            )
                            .child(content),
                    ),
            )
            .when(self.palette_open, |el| el.child(self.render_palette(t, cx)))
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
