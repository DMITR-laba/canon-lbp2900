use canon_view_logic::{PaletteHex, ThemeMode};
use gpui_kit::{rgb, rgba, Hsla};

#[derive(Clone, Copy)]
pub struct UiTheme {
    pub dark: bool,
    pub bg_window: Hsla,
    pub bg_sidebar: Hsla,
    pub bg_titlebar: Hsla,
    pub bg_card: Hsla,
    pub bg_subtle: Hsla,
    pub bg_input: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub text: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub accent: Hsla,
    pub accent_soft: Hsla,
    pub accent_bg: Hsla,
    pub ok: Hsla,
    pub ok_bg: Hsla,
    pub warn: Hsla,
    pub warn_bg: Hsla,
    pub err: Hsla,
    pub err_bg: Hsla,
}

impl UiTheme {
    pub fn from_mode(mode: ThemeMode) -> Self {
        let p = PaletteHex::for_mode(mode);
        let dark = mode == ThemeMode::Dark;
        Self {
            dark,
            // Slightly translucent window surface so Win11 Mica backdrop breathes through
            bg_window: if dark { rgba(0x1b1c20e0).into() } else { rgba(0xf3f4f6e6).into() },
            bg_sidebar: if dark { rgba(0x16171be6).into() } else { rgba(0xeceef3e8).into() },
            bg_titlebar: if dark { rgba(0x141518e8).into() } else { rgba(0xf6f7f9eb).into() },
            bg_card: rgb(p.bg_card).into(),
            bg_subtle: rgb(p.bg_subtle).into(),
            bg_input: rgb(p.bg_input).into(),
            border: rgb(p.border).into(),
            border_strong: rgb(p.border_strong).into(),
            text: rgb(p.text).into(),
            text_secondary: rgb(p.text_secondary).into(),
            text_muted: rgb(p.text_muted).into(),
            accent: rgb(p.accent).into(),
            accent_soft: rgb(p.accent_soft).into(),
            accent_bg: if dark { rgba(0x3b82f626).into() } else { rgba(0x2563eb1a).into() },
            ok: rgb(p.ok).into(),
            ok_bg: if dark { rgba(0x22c55e24).into() } else { rgba(0x16a34a1f).into() },
            warn: rgb(p.warn).into(),
            warn_bg: if dark { rgba(0xf59e0b24).into() } else { rgba(0xd977061f).into() },
            err: rgb(p.err).into(),
            err_bg: if dark { rgba(0xef444424).into() } else { rgba(0xdc26261f).into() },
        }
    }
}
