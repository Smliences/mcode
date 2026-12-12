//! 配色：跟随终端默认背景，焦点框使用粗边框 + 反色标题胶囊，一眼区分当前窗口。

use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::BorderType;

const PALETTE: &[Color] = &[
    Color::Cyan,
    Color::Green,
    Color::Magenta,
    Color::Blue,
    Color::Yellow,
    Color::LightCyan,
    Color::LightGreen,
    Color::LightMagenta,
    Color::LightBlue,
];

pub fn account_color(id: &str, configured: Option<&str>) -> Color {
    if let Some(c) = configured {
        match c.to_ascii_lowercase().as_str() {
            "red" => return Color::Red,
            "green" => return Color::Green,
            "yellow" => return Color::Yellow,
            "blue" => return Color::Blue,
            "magenta" | "purple" => return Color::Magenta,
            "cyan" => return Color::Cyan,
            "white" => return Color::White,
            "gray" | "grey" => return Color::DarkGray,
            _ => {}
        }
    }
    let mut h = 5381usize;
    for b in id.as_bytes() {
        h = h.wrapping_mul(33).wrapping_add(*b as usize);
    }
    PALETTE[h % PALETTE.len()]
}

pub fn border(focused: bool) -> Style {
    if focused {
        Style::default().fg(Color::LightCyan).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    }
}

pub fn border_type(focused: bool) -> BorderType {
    if focused {
        BorderType::Thick
    } else {
        BorderType::Plain
    }
}

pub fn pane_title(focused: bool) -> Style {
    if focused {
        Style::default().fg(Color::Black).bg(Color::LightCyan).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    }
}

pub fn selected(focused: bool) -> Style {
    if focused {
        Style::default().bg(Color::Cyan).fg(Color::Black).add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::UNDERLINED | Modifier::BOLD)
    }
}

pub fn code_style(expired: bool) -> Style {
    if expired {
        Style::default().fg(Color::DarkGray)
    } else {
        Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
    }
}

pub fn code_highlight() -> Style {
    Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD)
}

pub fn link_style() -> Style {
    Style::default().fg(Color::Cyan)
}

pub fn muted() -> Style {
    Style::default().fg(Color::DarkGray)
}

pub fn ok() -> Style {
    Style::default().fg(Color::Green)
}

pub fn err() -> Style {
    Style::default().fg(Color::Red)
}

pub fn title() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}
