//! 主题与配色：支持 Winc 风格浅色三浮岛（islands-light）、深色三浮岛（islands-dark）与终端原生（terminal）。

use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::BorderType;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    /// Winc / JetBrains Islands 浅色三浮岛：浅灰画布 #f1f3f6 托三块纯白圆角卡片 #ffffff
    IslandsLight,
    /// 深色三浮岛：深石板画布 #141720 托三块深蓝灰圆角卡片 #1d212e
    IslandsDark,
    /// 跟随终端默认背景的极简透明样式
    Terminal,
}

impl ThemeMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "islands-light" | "light" | "winc" | "islands" => ThemeMode::IslandsLight,
            "islands-dark" | "dark" => ThemeMode::IslandsDark,
            "terminal" | "ansi" | "transparent" => ThemeMode::Terminal,
            _ => ThemeMode::IslandsLight,
        }
    }

    pub fn next(self) -> Self {
        match self {
            ThemeMode::IslandsLight => ThemeMode::IslandsDark,
            ThemeMode::IslandsDark => ThemeMode::Terminal,
            ThemeMode::Terminal => ThemeMode::IslandsLight,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::IslandsLight => "浅色三浮岛 (Winc)",
            ThemeMode::IslandsDark => "深色三浮岛",
            ThemeMode::Terminal => "终端原生",
        }
    }

    pub fn is_islands(self) -> bool {
        !matches!(self, ThemeMode::Terminal)
    }

    pub fn palette(self) -> Palette {
        match self {
            ThemeMode::IslandsLight => Palette {
                canvas_bg: Color::Rgb(241, 243, 246),       // #f1f3f6 柔和浅灰画布
                card_bg: Color::Rgb(255, 255, 255),         // #ffffff 纯白浮岛卡片
                popup_bg: Color::Rgb(255, 255, 255),        // #ffffff 浮层白卡
                border_idle: Color::Rgb(221, 227, 236),     // #dde3ec 极细冷灰描边
                border_focus: Color::Rgb(59, 130, 246),     // #3b82f6 清透蓝聚焦描边
                text: Color::Rgb(31, 41, 55),               // #1f2937 主文字
                muted: Color::Rgb(107, 114, 128),           // #6b7280 次要文字
                subtle: Color::Rgb(156, 163, 175),          // #9ca3af 淡辅助线/标签
                sel_focus_bg: Color::Rgb(235, 243, 255),    // #ebf3ff 柔蓝选中胶囊
                sel_focus_fg: Color::Rgb(29, 78, 216),      // #1d4ed8 聚焦选中字
                sel_blur_bg: Color::Rgb(243, 245, 249),     // #f3f5f9 失焦微灰选中
                sel_blur_fg: Color::Rgb(31, 41, 55),        // #1f2937
                accent: Color::Rgb(37, 99, 235),            // #2563eb 强调蓝（未读/⚡/链接）
                ok: Color::Rgb(22, 163, 74),                // #16a34a 柔绿
                warn: Color::Rgb(217, 119, 6),              // #d97706 琥珀
                err: Color::Rgb(220, 38, 38),               // #dc2626 柔红
                code_bg: Color::Rgb(254, 243, 199),         // #fef3c7 浅琥珀验证码胶囊
                code_fg: Color::Rgb(180, 83, 9),            // #b45309 深琥珀验证码
                brand_bg: Color::Rgb(37, 99, 235),          // #2563eb 品牌小胶囊
                brand_fg: Color::Rgb(255, 255, 255),
                badge_bg: Color::Rgb(229, 235, 244),        // #e5ebf4 画布上状态小胶囊
                badge_fg: Color::Rgb(55, 65, 81),
            },
            ThemeMode::IslandsDark => Palette {
                canvas_bg: Color::Rgb(20, 23, 32),          // #141720 深石板画布（呼应 WezTerm）
                card_bg: Color::Rgb(29, 33, 46),            // #1d212e 浮岛深蓝灰卡片
                popup_bg: Color::Rgb(34, 39, 54),           // #222736 浮层提亮一级
                border_idle: Color::Rgb(46, 53, 72),        // #2e3548 细描边
                border_focus: Color::Rgb(96, 165, 250),     // #60a5fa 清透天蓝聚焦
                text: Color::Rgb(226, 232, 240),            // #e2e8f0 柔和白字
                muted: Color::Rgb(139, 149, 168),           // #8b95a8 次要灰蓝
                subtle: Color::Rgb(92, 100, 120),           // #5c6478 淡分隔线
                sel_focus_bg: Color::Rgb(36, 52, 77),       // #24344d 深海蓝选中胶囊
                sel_focus_fg: Color::Rgb(248, 250, 252),    // #f8fafc
                sel_blur_bg: Color::Rgb(38, 44, 60),        // #262c3c 失焦微亮选中
                sel_blur_fg: Color::Rgb(203, 213, 225),     // #cbd5e1
                accent: Color::Rgb(96, 165, 250),           // #60a5fa
                ok: Color::Rgb(74, 222, 128),               // #4ade80
                warn: Color::Rgb(251, 191, 36),             // #fbbf24
                err: Color::Rgb(248, 113, 113),             // #f87171
                code_bg: Color::Rgb(62, 48, 20),            // #3e3014 暖金胶囊
                code_fg: Color::Rgb(251, 191, 36),          // #fbbf24
                brand_bg: Color::Rgb(59, 130, 246),
                brand_fg: Color::Rgb(255, 255, 255),
                badge_bg: Color::Rgb(35, 41, 58),
                badge_fg: Color::Rgb(186, 196, 214),
            },
            ThemeMode::Terminal => Palette {
                canvas_bg: Color::Reset,
                card_bg: Color::Reset,
                popup_bg: Color::Reset,
                border_idle: Color::DarkGray,
                border_focus: Color::LightCyan,
                text: Color::Reset,
                muted: Color::DarkGray,
                subtle: Color::DarkGray,
                sel_focus_bg: Color::Cyan,
                sel_focus_fg: Color::Black,
                sel_blur_bg: Color::Reset,
                sel_blur_fg: Color::Reset,
                accent: Color::Cyan,
                ok: Color::Green,
                warn: Color::Yellow,
                err: Color::Red,
                code_bg: Color::Yellow,
                code_fg: Color::Black,
                brand_bg: Color::Reset,
                brand_fg: Color::Cyan,
                badge_bg: Color::Reset,
                badge_fg: Color::DarkGray,
            },
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub canvas_bg: Color,
    pub card_bg: Color,
    pub popup_bg: Color,
    pub border_idle: Color,
    pub border_focus: Color,
    pub text: Color,
    pub muted: Color,
    pub subtle: Color,
    pub sel_focus_bg: Color,
    pub sel_focus_fg: Color,
    pub sel_blur_bg: Color,
    pub sel_blur_fg: Color,
    pub accent: Color,
    pub ok: Color,
    pub warn: Color,
    pub err: Color,
    pub code_bg: Color,
    pub code_fg: Color,
    pub brand_bg: Color,
    pub brand_fg: Color,
    pub badge_bg: Color,
    pub badge_fg: Color,
}

impl Palette {
    pub fn canvas(&self) -> Style {
        Style::default().bg(self.canvas_bg).fg(self.text)
    }

    pub fn card(&self) -> Style {
        Style::default().bg(self.card_bg).fg(self.text)
    }

    pub fn popup(&self) -> Style {
        Style::default().bg(self.popup_bg).fg(self.text)
    }

    pub fn border(&self, focused: bool) -> Style {
        if focused {
            Style::default().fg(self.border_focus)
        } else {
            Style::default().fg(self.border_idle)
        }
    }

    pub fn border_type(&self, _focused: bool) -> BorderType {
        BorderType::Rounded
    }

    pub fn pane_title(&self, focused: bool) -> Style {
        if focused {
            Style::default().fg(self.border_focus).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(self.muted)
        }
    }

    pub fn selected(&self, focused: bool) -> Style {
        if focused {
            Style::default().bg(self.sel_focus_bg).fg(self.sel_focus_fg).add_modifier(Modifier::BOLD)
        } else if self.sel_blur_bg == Color::Reset {
            Style::default().add_modifier(Modifier::UNDERLINED | Modifier::BOLD)
        } else {
            Style::default().bg(self.sel_blur_bg).fg(self.sel_blur_fg).add_modifier(Modifier::BOLD)
        }
    }

    pub fn text_style(&self) -> Style {
        Style::default().fg(self.text)
    }

    pub fn title(&self) -> Style {
        Style::default().fg(self.text).add_modifier(Modifier::BOLD)
    }

    pub fn muted(&self) -> Style {
        Style::default().fg(self.muted)
    }

    pub fn subtle(&self) -> Style {
        Style::default().fg(self.subtle)
    }

    pub fn accent(&self) -> Style {
        Style::default().fg(self.accent)
    }

    pub fn ok(&self) -> Style {
        Style::default().fg(self.ok)
    }

    pub fn warn(&self) -> Style {
        Style::default().fg(self.warn)
    }

    pub fn err(&self) -> Style {
        Style::default().fg(self.err)
    }

    pub fn code_style(&self, expired: bool) -> Style {
        if expired {
            self.subtle()
        } else {
            Style::default().fg(self.code_fg).bg(self.code_bg).add_modifier(Modifier::BOLD)
        }
    }

    pub fn code_highlight(&self) -> Style {
        Style::default().fg(self.code_fg).bg(self.code_bg).add_modifier(Modifier::BOLD)
    }

    pub fn link_style(&self) -> Style {
        Style::default().fg(self.accent)
    }

    pub fn badge(&self) -> Style {
        Style::default().bg(self.badge_bg).fg(self.badge_fg)
    }

    /// 侧边栏账号名样式：默认克制主文字色，仅在用户手动配 color 时染色
    pub fn account_style(&self, configured: Option<&str>) -> Style {
        match configured.and_then(parse_color) {
            Some(c) => Style::default().fg(c),
            None => self.text_style(),
        }
    }

    /// 邮件列表中的账号短标签样式：默认次要灰不抢正文视觉，手动配 color 时染色
    pub fn account_tag_style(&self, configured: Option<&str>) -> Style {
        match configured.and_then(parse_color) {
            Some(c) => Style::default().fg(c),
            None => self.muted(),
        }
    }
}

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
