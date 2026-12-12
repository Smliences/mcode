//! 配色：克制中性，跟随终端默认背景；焦点框使用粗边框 + 反色标题胶囊。

use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::BorderType;

fn parse_color(name: &str) -> Option<Color> {
    match name.to_ascii_lowercase().as_str() {
        "red" => Some(Color::Red),
        "green" => Some(Color::Green),
        "yellow" => Some(Color::Yellow),
        "blue" => Some(Color::Blue),
        "magenta" | "purple" => Some(Color::Magenta),
        "cyan" => Some(Color::Cyan),
        "white" => Some(Color::White),
        "gray" | "grey" => Some(Color::DarkGray),
        _ => None,
    }
}

/// 侧边栏账号名样式：默认用终端默认前景色，仅当用户在 config.toml 手动指定 color 时染色。
pub fn account_style(configured: Option<&str>) -> Style {
    match configured.and_then(parse_color) {
        Some(c) => Style::default().fg(c),
        None => Style::default(),
    }
}

/// 邮件列表中的账号短标签样式：默认柔和暗灰不抢正文视觉，手动指定 color 时染色。
pub fn account_tag_style(configured: Option<&str>) -> Style {
    match configured.and_then(parse_color) {
        Some(c) => Style::default().fg(c),
        None => muted(),
    }
}

pub fn idle_active() -> Style {
    Style::default().fg(Color::Cyan)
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
