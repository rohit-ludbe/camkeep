//! Colours, fonts and small building blocks. The colours are Catppuccin Latte and Mocha.

use gpui::prelude::*;
use gpui::{div, px, rgb, rgba, svg, App, Div, FontWeight, Hsla, Pixels, Rgba, SharedString, Svg, Window};
use gpui_component::scroll::ScrollbarMode;
use gpui_component::theme::Theme;
use gpui_component::ActiveTheme;
use std::borrow::Cow;

pub const TEXT: &str = "Geist";
pub const MONO: &str = "Geist Mono";
pub const TITLE: &str = "IBM Plex Serif";

/// Text and icons drawn on top of the video, which is always dark.
pub const ON_VIDEO: u32 = 0xf5f5f7;

#[derive(Clone, Copy)]
pub struct Look {
    pub text: Rgba,
    /// For less important text.
    pub dim: Rgba,
    pub page: Rgba,
    /// See-through, so the desktop shows blurred behind the sidebar.
    pub sidebar: Rgba,
    pub card: Rgba,
    pub line: Rgba,
    /// Behind the selected item, a pressed button or an icon.
    pub fill: Rgba,
    /// The raised part of a segmented control.
    pub knob: Rgba,
    /// Buttons and links.
    pub accent: Rgba,
    pub red: Rgba,
    pub green: Rgba,
    pub orange: Rgba,
}

pub fn look(cx: &App) -> Look {
    if cx.theme().is_dark() {
        Look {
            text: rgb(0xcdd6f4),
            dim: rgb(0x9399b2),
            page: rgb(0x1e1e2e),
            sidebar: rgba(0x181825d9),
            card: rgb(0x181825),
            line: rgb(0x313244),
            fill: rgb(0x2b2d45),
            knob: rgb(0x45475a),
            accent: rgb(0xcdd6f4),
            red: rgb(0xf38ba8),
            green: rgb(0xa6e3a1),
            orange: rgb(0xf9e2af),
        }
    } else {
        Look {
            text: rgb(0x4c4f69),
            dim: rgb(0x65687d),
            page: rgb(0xeff1f5),
            sidebar: rgba(0xe6e9efd9),
            card: rgb(0xe6e9ef),
            line: rgb(0xdce0e8),
            fill: rgb(0xdce3f5),
            knob: rgb(0xeff1f5),
            accent: rgb(0x4c4f69),
            red: rgb(0xd20f39),
            green: rgb(0x40a02b),
            orange: rgb(0xdf8e1d),
        }
    }
}

pub fn load_fonts(cx: &mut App) {
    let fonts: Vec<Cow<'static, [u8]>> = vec![
        Cow::Borrowed(include_bytes!("fonts/Geist-Regular.ttf")),
        Cow::Borrowed(include_bytes!("fonts/Geist-Medium.ttf")),
        Cow::Borrowed(include_bytes!("fonts/Geist-SemiBold.ttf")),
        Cow::Borrowed(include_bytes!("fonts/GeistMono-Regular.ttf")),
        Cow::Borrowed(include_bytes!("fonts/IBMPlexSerif-Regular.ttf")),
    ];
    if let Err(e) = cx.text_system().add_fonts(fonts) {
        eprintln!("can't load the fonts: {e:#}");
    }
}

/// Follows the system's light or dark setting, and gives the ready-made controls the same colours.
pub fn follow_system(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
    let l = look(cx);
    let on_accent: Hsla = l.page.into();
    let theme = Theme::global_mut(cx);
    // Long lists need a bar that can be found and dragged.
    theme.scrollbar_mode = ScrollbarMode::Always;
    theme.radius = px(7.);
    theme.font_family = TEXT.into();
    theme.mono_font_family = MONO.into();
    theme.primary = l.accent.into();
    theme.primary_foreground = on_accent;
    theme.button_primary = l.accent.into();
    theme.button_primary_hover = Hsla::from(l.accent).opacity(0.88);
    theme.button_primary_active = Hsla::from(l.accent).opacity(0.75);
    theme.button_primary_foreground = on_accent;
    // Buttons take their background from here, and the label from above.
    theme.tokens.button_primary = theme.button_primary.into();
    theme.tokens.button_primary_hover = theme.button_primary_hover.into();
    theme.tokens.button_primary_active = theme.button_primary_active.into();
    theme.ring = Hsla::from(l.accent).opacity(0.6);
    theme.background = l.card.into();
    theme.foreground = l.text.into();
    theme.border = l.line.into();
    Theme::sync_base(cx);
    window.refresh();
}

/// `name` is a Lucide icon: https://lucide.dev/icons
pub fn icon(name: &str, size: f32, color: Rgba) -> Svg {
    svg().path(SharedString::from(format!("icons/{name}.svg"))).flex_none().size(px(size)).text_color(color)
}

pub fn dot(color: Rgba) -> Div {
    div().flex_none().size(px(8.)).rounded_full().bg(color)
}

pub fn large_title(text: &'static str) -> Div {
    div().font_family(TITLE).text_size(px(28.)).line_height(px(36.)).child(text)
}

/// A see-through capsule for the top of the video.
pub fn pill() -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .h(px(28.))
        .px_3()
        .rounded_full()
        .bg(rgba(0x1c1c1eb8))
        .border_1()
        .border_color(rgba(0xffffff1f))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(ON_VIDEO))
}

/// A rounded box of rows, as in System Settings.
pub fn card(l: Look) -> Div {
    div().flex().flex_col().w_full().rounded(px(10.)).bg(l.card).border_1().border_color(l.line).overflow_hidden()
}

/// One line of a [`card`]: a label on the left, and the control added by the caller on the right.
pub fn row(l: Look, first: bool, label: &'static str, help: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .min_h(px(46.))
        .px_4()
        .py_2()
        .when(!first, |d| d.border_t_1().border_color(l.line))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .max_w(px(270.))
                .child(label)
                .when(!help.is_empty(), |d| d.child(small(l, help))),
        )
}

pub fn small(l: Look, text: impl Into<SharedString>) -> Div {
    div().text_size(px(11.5)).line_height(px(16.)).text_color(l.dim).child(text.into())
}

/// Room at the top. Only on a Mac is the window's title bar part of the page.
pub const TITLE_BAR: Pixels = px(if cfg!(target_os = "macos") { 52. } else { 24. });
