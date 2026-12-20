#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Overview,
    Queue,
    QuickPrint,
    Analytics,
    Network,
    Diagnostics,
}

impl Page {
    pub const ALL: [Page; 6] = [
        Page::Overview,
        Page::Queue,
        Page::QuickPrint,
        Page::Analytics,
        Page::Network,
        Page::Diagnostics,
    ];

    pub fn title_ru(self) -> &'static str {
        match self {
            Page::Overview => "Обзор и статус",
            Page::Queue => "Очередь и дуплекс",
            Page::QuickPrint => "Быстрая печать",
            Page::Analytics => "Аналитика (30 дней)",
            Page::Network => "Сеть, Wi-Fi и QR",
            Page::Diagnostics => "Диагностика и логи",
        }
    }

    pub fn subtitle_ru(self) -> &'static str {
        match self {
            Page::Overview => "Нативный рендер GPUI + Direct3D 11 · фоновый HTTP/IPP-сервер на :16310",
            Page::Queue => "Активные задания печати и мастер ручного дуплекса",
            Page::QuickPrint => "Выбор файла через диалог rfd или Drag & Drop, профили CAPT",
            Page::Analytics => "Персистентная история заданий (JSONL) и прогноз ресурса тонера",
            Page::Network => "Режим моста, Smart QR для Android, Tuna HTTPS и Wake-on-LAN",
            Page::Diagnostics => "Состояние подсистем, автообновление GitHub Releases и ротация логов",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    pub fn from_str_lossy(s: &str) -> Self {
        if s.eq_ignore_ascii_case("light") {
            Self::Light
        } else {
            Self::Dark
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PaletteHex {
    pub bg_window: u32,
    pub bg_sidebar: u32,
    pub bg_titlebar: u32,
    pub bg_card: u32,
    pub bg_subtle: u32,
    pub bg_input: u32,
    pub border: u32,
    pub border_strong: u32,
    pub text: u32,
    pub text_secondary: u32,
    pub text_muted: u32,
    pub accent: u32,
    pub accent_soft: u32,
    pub ok: u32,
    pub warn: u32,
    pub err: u32,
}

impl PaletteHex {
    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self {
                bg_window: 0x1c1c1e,
                bg_sidebar: 0x18191d,
                bg_titlebar: 0x141518,
                bg_card: 0x25262b,
                bg_subtle: 0x1f2025,
                bg_input: 0x141519,
                border: 0x33353c,
                border_strong: 0x454852,
                text: 0xf3f3f5,
                text_secondary: 0xa0a4ae,
                text_muted: 0x707582,
                accent: 0x3b82f6,
                accent_soft: 0x60a5fa,
                ok: 0x22c55e,
                warn: 0xf59e0b,
                err: 0xef4444,
            },
            ThemeMode::Light => Self {
                bg_window: 0xf3f4f6,
                bg_sidebar: 0xebedf2,
                bg_titlebar: 0xf6f7f9,
                bg_card: 0xffffff,
                bg_subtle: 0xf0f2f6,
                bg_input: 0xf8fafc,
                border: 0xdfe3ea,
                border_strong: 0xcbd2dd,
                text: 0x18181b,
                text_secondary: 0x525866,
                text_muted: 0x7b8494,
                accent: 0x2563eb,
                accent_soft: 0x1d4ed8,
                ok: 0x16a34a,
                warn: 0xd97706,
                err: 0xdc2626,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteAction {
    Navigate(Page),
    ToggleTheme,
    PrintTestPage,
    CheckUpdates,
    PickAndPrintFile,
    OpenQrInBrowser,
    WakeServer,
}

#[derive(Debug, Clone, Copy)]
pub struct PaletteCommand {
    pub label: &'static str,
    pub hint: &'static str,
    pub action: PaletteAction,
}

pub const PALETTE_COMMANDS: &[PaletteCommand] = &[
    PaletteCommand { label: "Перейти: Обзор и статус", hint: "Вкладка", action: PaletteAction::Navigate(Page::Overview) },
    PaletteCommand { label: "Перейти: Очередь и дуплекс", hint: "Вкладка", action: PaletteAction::Navigate(Page::Queue) },
    PaletteCommand { label: "Перейти: Быстрая печать", hint: "Вкладка", action: PaletteAction::Navigate(Page::QuickPrint) },
    PaletteCommand { label: "Перейти: Аналитика (30 дней)", hint: "Вкладка", action: PaletteAction::Navigate(Page::Analytics) },
    PaletteCommand { label: "Перейти: Сеть, Wi-Fi и QR", hint: "Вкладка", action: PaletteAction::Navigate(Page::Network) },
    PaletteCommand { label: "Перейти: Диагностика и логи", hint: "Вкладка", action: PaletteAction::Navigate(Page::Diagnostics) },
    PaletteCommand { label: "Переключить тему Dark / Light Mica", hint: "Вид", action: PaletteAction::ToggleTheme },
    PaletteCommand { label: "Отправить пробную страницу", hint: "Действие", action: PaletteAction::PrintTestPage },
    PaletteCommand { label: "Выбрать файл и распечатать (rfd)", hint: "Печать", action: PaletteAction::PickAndPrintFile },
    PaletteCommand { label: "Проверить обновления GitHub", hint: "DMITR-laba/canon-lbp2900", action: PaletteAction::CheckUpdates },
    PaletteCommand { label: "Открыть Smart QR в браузере", hint: "Android", action: PaletteAction::OpenQrInBrowser },
    PaletteCommand { label: "Разбудить сервер (Wake-on-LAN)", hint: "Сеть", action: PaletteAction::WakeServer },
];

pub fn filter_commands(query: &str) -> Vec<PaletteCommand> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return PALETTE_COMMANDS.to_vec();
    }
    PALETTE_COMMANDS
        .iter()
        .copied()
        .filter(|c| c.label.to_lowercase().contains(&q) || c.hint.to_lowercase().contains(&q))
        .collect()
}

pub fn filter_history<T>(items: &[T], status_filter: &str, query: &str, mut doc_fn: impl FnMut(&T) -> (&str, &str, &str)) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            let (doc, src, st) = doc_fn(item);
            let status_ok = match status_filter {
                "ok" => st.eq_ignore_ascii_case("Completed"),
                "err" => st.eq_ignore_ascii_case("Error"),
                _ => true,
            };
            let query_ok = q.is_empty() || doc.to_lowercase().contains(&q) || src.to_lowercase().contains(&q);
            status_ok && query_ok
        })
        .map(|(idx, _)| idx)
        .collect()
}

pub fn filter_logs<T>(items: &[T], level_filter: &str, query: &str, mut extract: impl FnMut(&T) -> (&str, &str)) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    let lvl = level_filter.trim().to_ascii_uppercase();
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            let (entry_lvl, msg) = extract(item);
            let lvl_ok = lvl == "ALL" || lvl.is_empty() || entry_lvl.eq_ignore_ascii_case(&lvl);
            let q_ok = q.is_empty() || msg.to_lowercase().contains(&q);
            lvl_ok && q_ok
        })
        .map(|(idx, _)| idx)
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RttSample {
    pub lan_ms: Option<u32>,
    pub tuna_ms: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteState {
    LocalUsb,
    Lan,
    TunaFailover,
    OfflineSpool,
}

impl RouteState {
    pub fn label_ru(self) -> &'static str {
        match self {
            RouteState::LocalUsb => "Прямой USB CAPT",
            RouteState::Lan => "LAN Wi-Fi",
            RouteState::TunaFailover => "Failover: Tuna HTTPS",
            RouteState::OfflineSpool => "Offline Spool (буфер)",
        }
    }
}

pub fn select_route(role: &str, lan_ms: Option<u32>, tuna_ms: Option<u32>) -> RouteState {
    if !role.eq_ignore_ascii_case("WifiClient") {
        return RouteState::LocalUsb;
    }
    if lan_ms.is_some() {
        RouteState::Lan
    } else if tuna_ms.is_some() {
        RouteState::TunaFailover
    } else {
        RouteState::OfflineSpool
    }
}

pub fn format_selected_pages(pages: &[u32]) -> String {
    let mut sorted = pages.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    sorted
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn normalize_bars(values: &[u32], max_height_px: f32, min_height_px: f32) -> Vec<f32> {
    let max_val = values.iter().copied().max().unwrap_or(0).max(1) as f32;
    values
        .iter()
        .map(|&v| {
            if v == 0 {
                min_height_px
            } else {
                ((v as f32) / max_val * max_height_px).max(min_height_px)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_metadata_and_theme_toggle() {
        assert_eq!(Page::ALL.len(), 6);
        assert_eq!(Page::Overview.title_ru(), "Обзор и статус");
        assert_eq!(ThemeMode::Dark.toggle(), ThemeMode::Light);
        assert_eq!(ThemeMode::from_str_lossy("light"), ThemeMode::Light);
        assert_eq!(PaletteHex::for_mode(ThemeMode::Dark).bg_window, 0x1c1c1e);
        assert_eq!(PaletteHex::for_mode(ThemeMode::Light).bg_window, 0xf3f4f6);
    }

    #[test]
    fn palette_history_logs_and_bars_work() {
        let cmds = filter_commands("обновлен");
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].action, PaletteAction::CheckUpdates);
        assert_eq!(filter_commands("").len(), PALETTE_COMMANDS.len());

        let hist = vec![
            ("doc1.pdf", "IPP", "Completed"),
            ("bad.pdf", "Quick", "Error"),
        ];
        assert_eq!(filter_history(&hist, "ok", "", |x| *x), vec![0]);
        assert_eq!(filter_history(&hist, "all", "bad", |x| *x), vec![1]);

        let logs = vec![("INFO", "ready"), ("ERROR", "Win32=5")];
        assert_eq!(filter_logs(&logs, "ERROR", "", |x| *x), vec![1]);
        assert_eq!(filter_logs(&logs, "ALL", "ready", |x| *x), vec![0]);

        let bars = normalize_bars(&[0, 5, 10], 100.0, 4.0);
        assert_eq!(bars, vec![4.0, 50.0, 100.0]);

        assert_eq!(select_route("WifiClient", Some(2), Some(28)), RouteState::Lan);
        assert_eq!(select_route("WifiClient", None, Some(28)), RouteState::TunaFailover);
        assert_eq!(select_route("WifiClient", None, None), RouteState::OfflineSpool);
        assert_eq!(select_route("WifiServer", None, None), RouteState::LocalUsb);
        assert_eq!(format_selected_pages(&[5, 1, 3, 1]), "1, 3, 5");
    }
}
