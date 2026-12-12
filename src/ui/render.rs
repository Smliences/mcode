//! TUI 渲染：Winc 风格三浮岛布局（浅灰画布 + 半块实心圆角白卡片，彻底消除直角背景毛刺），支持 K 实时切主题。

use chrono::{Local, TimeZone};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::app::{AccountStatus, App, ConfirmAction, Focus, FolderView, PreviewCache, PreviewCacheKey, SidebarItem};
use super::theme::{Palette, ThemeMode};
use crate::engine::IdleStatus;
use crate::mail::Mail;

pub fn draw(f: &mut Frame, app: &mut App) {
    let size = f.area();
    let p = app.theme.palette();

    // 铺满底层画布色（Winc 浅灰 #f1f3f6 / 深石板 #141720 / 终端透明）
    f.render_widget(Block::default().style(p.canvas()), size);

    // 浮岛模式在左右两侧留出 1 列画布呼吸边距
    let stage = if app.theme.is_islands() && size.width >= 60 {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(1), Constraint::Min(10), Constraint::Length(1)])
            .split(size)[1]
    } else {
        size
    };

    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(5), Constraint::Length(1)])
        .split(stage);

    draw_topbar(f, app, &p, root[0]);
    draw_main(f, app, &p, root[1]);
    draw_bottombar(f, app, &p, root[2]);

    if app.show_help {
        draw_help(f, app.theme, &p, size);
    } else if app.confirm_send.is_some() {
        draw_confirm_send(f, app, &p, size);
    } else if app.confirm_action.is_some() {
        draw_confirm_action(f, app, &p, size);
    } else if app.folder_picker.is_some() {
        draw_folder_picker(f, app, &p, size);
    } else if app.drafts_picker.is_some() {
        draw_drafts_picker(f, app, &p, size);
    }
}

/// 绘制实心圆角浮岛背景块，并返回内部内容区域 `Rect`。
/// - 浮岛模式（islands-light / islands-dark）：用 `▄` / `▀` / `▐` / `▌` 画出真正切掉四角的圆角卡片块（四角纯画布色，绝无白色直角毛刺）；
/// - 终端原生模式（terminal）：使用透明圆角细边框 `BorderType::Rounded`。
fn render_card(
    f: &mut Frame,
    area: Rect,
    title: &str,
    focused: bool,
    theme: ThemeMode,
    p: &Palette,
    bg: Color,
) -> Rect {
    if !theme.is_islands() {
        let label = if focused { format!(" ● {title} ") } else { format!(" {title} ") };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(p.border_type(focused))
            .border_style(p.border(focused))
            .padding(Padding::horizontal(1))
            .style(Style::default().bg(bg).fg(p.text))
            .title(Span::styled(label, p.pane_title(focused)));
        let inner = block.inner(area);
        f.render_widget(block, area);
        return inner;
    }

    if area.width < 4 || area.height < 4 {
        return area;
    }

    let buf = f.buffer_mut();
    let x0 = area.x;
    let x1 = area.x + area.width - 1;
    let y0 = area.y;
    let y1 = area.y + area.height - 1;

    let edge_style = Style::default().fg(bg).bg(p.canvas_bg);
    let corner_style = Style::default().fg(p.canvas_bg).bg(p.canvas_bg);
    let fill_style = Style::default().fg(p.text).bg(bg);

    // 1. 顶边与底边：四角保持纯画布色（切角形成视觉圆角），中间用半块 ▄ / ▀ 画出平滑上下边缘
    for x in x0..=x1 {
        if x == x0 || x == x1 {
            buf[(x, y0)].set_symbol(" ").set_style(corner_style);
            buf[(x, y1)].set_symbol(" ").set_style(corner_style);
        } else {
            buf[(x, y0)].set_symbol("▄").set_style(edge_style);
            buf[(x, y1)].set_symbol("▀").set_style(edge_style);
        }
    }

    // 2. 中间行：左右各用半块 ▐ / ▌ 收缩半列（与顶底切角形成 45° 圆角弧度），内部填充卡片底色
    for y in (y0 + 1)..y1 {
        buf[(x0, y)].set_symbol("▐").set_style(edge_style);
        buf[(x1, y)].set_symbol("▌").set_style(edge_style);
        for x in (x0 + 1)..x1 {
            buf[(x, y)].set_symbol(" ").set_style(fill_style);
        }
    }

    // 3. 标题下方一条极淡的卡片内分隔细线（留出呼吸感）
    let body_top = if area.height >= 6 {
        let sep_y = y0 + 2;
        let sep_style = Style::default().fg(if focused { p.border_focus } else { p.border_idle }).bg(bg);
        for x in (x0 + 2)..(x1.saturating_sub(1)) {
            buf[(x, sep_y)].set_symbol("─").set_style(sep_style);
        }
        y0 + 3
    } else {
        y0 + 2
    };

    // 4. 卡片内顶栏标题（紧贴卡片顶部，聚焦时带清透蓝指示点与加粗）
    let header_area = Rect::new(x0 + 2, y0 + 1, area.width.saturating_sub(4), 1);
    let header_line = if focused {
        Line::from(vec![
            Span::styled("● ", Style::default().fg(p.border_focus).bg(bg)),
            Span::styled(title.to_string(), Style::default().fg(p.border_focus).bg(bg).add_modifier(Modifier::BOLD)),
        ])
    } else {
        Line::from(vec![
            Span::styled("○ ", Style::default().fg(p.subtle).bg(bg)),
            Span::styled(title.to_string(), Style::default().fg(p.muted).bg(bg)),
        ])
    };
    f.render_widget(Paragraph::new(header_line).style(fill_style), header_area);

    Rect::new(
        x0 + 2,
        body_top,
        area.width.saturating_sub(4),
        y1.saturating_sub(body_top),
    )
}

fn draw_topbar(f: &mut Frame, app: &App, p: &Palette, area: Rect) {
    let (ok, total, syncing) = app.summary_counts();
    let mut spans = vec![
        Span::styled(
            " mcode ",
            Style::default().bg(p.brand_bg).fg(p.brand_fg).add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
    ];
    if syncing > 0 {
        spans.push(Span::styled(
            format!("{} 同步中 {ok}/{total}", app.spinner_char()),
            p.warn(),
        ));
    } else {
        let st = if ok == total { p.ok() } else if ok == 0 { p.err() } else { p.warn() };
        spans.push(Span::styled(format!("{ok}/{total} ok"), st));
    }
    if app.showing_cached {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(" 缓存 ", p.badge()));
    }
    let idle_cnt = app.idle_active_count();
    if idle_cnt > 0 {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(format!("⚡{idle_cnt}"), p.accent()));
    }
    if app.sending_pending > 0 {
        spans.push(Span::styled(
            format!("  {} 发送中", app.spinner_char()),
            p.ok().add_modifier(Modifier::BOLD),
        ));
    } else if app.searching_server {
        spans.push(Span::styled(format!("  {} 搜索服务器", app.spinner_char()), p.accent()));
    } else if app.op_pending > 0 {
        spans.push(Span::styled(format!("  {} 执行操作", app.spinner_char()), p.accent()));
    } else if app.loading_more_pending > 0 {
        spans.push(Span::styled(format!("  {} 加载邮件", app.spinner_char()), p.accent()));
    } else if let Some(el) = app.last_sync_elapsed {
        spans.push(Span::styled(format!("  {:.1}s", el.as_secs_f32()), p.subtle()));
    }

    if app.folder_view != FolderView::DefaultInboxSpam {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(format!(" {} ", app.folder_view.label()), p.badge()));
    }
    if app.threaded {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(" 会话 ", p.badge()));
    }
    if !app.selected_keys.is_empty() {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(format!(" 已选 {} ", app.selected_keys.len()), p.code_highlight()));
    }
    if app.write_enabled {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(" 可写 ", Style::default().bg(p.badge_bg).fg(p.ok).add_modifier(Modifier::BOLD)));
    }
    if app.watching {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(" 等待新码 ", p.code_highlight()));
    }
    if app.unread_only {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(" 未读 ", p.badge()));
    }
    if app.code_only {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(" 仅验证码 ", p.badge()));
    }
    if !app.search_input.is_empty() && !app.searching {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(format!(" /{} ", app.search_input), p.badge()));
    }

    f.render_widget(Paragraph::new(Line::from(spans)).style(p.canvas()), area);
}

fn draw_main(f: &mut Frame, app: &mut App, p: &Palette, area: Rect) {
    if app.preview_zoom {
        app.pane_areas.sidebar = None;
        app.pane_areas.list = None;
        draw_preview(f, app, p, area);
        return;
    }
    // 浮岛模式下左右半块已自带半格画布边，间距 0 已有整 1 格画布呼吸，宽屏下给 1 格更舒展
    let gap = if app.theme.is_islands() && area.width >= 110 { 1 } else { 0 };
    let show_side = app.show_sidebar && area.width >= 95;
    if show_side {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .spacing(gap)
            .constraints([Constraint::Length(25), Constraint::Percentage(45), Constraint::Min(30)])
            .split(area);
        draw_sidebar(f, app, p, cols[0]);
        draw_list(f, app, p, cols[1]);
        draw_preview(f, app, p, cols[2]);
    } else if area.width >= 70 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .spacing(gap)
            .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
            .split(area);
        app.pane_areas.sidebar = None;
        draw_list(f, app, p, cols[0]);
        draw_preview(f, app, p, cols[1]);
    } else {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .spacing(gap)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(area);
        app.pane_areas.sidebar = None;
        draw_list(f, app, p, rows[0]);
        draw_preview(f, app, p, rows[1]);
    }
}

fn draw_sidebar(f: &mut Frame, app: &mut App, p: &Palette, area: Rect) {
    let focused = app.focus == Focus::Sidebar;
    let inner = render_card(f, area, "账号", focused, app.theme, p, p.card_bg);
    app.pane_areas.sidebar = Some(inner);

    let spinner = app.spinner_char();
    let items: Vec<ListItem> = app
        .sidebar_items
        .iter()
        .map(|item| match item {
            SidebarItem::All => {
                let total_unread: usize = app.accounts.iter().map(|a| app.unread_count_for(&a.id)).sum();
                let u = if total_unread > 0 { format!(" {total_unread}") } else { String::new() };
                ListItem::new(Line::from(vec![
                    Span::styled("▾ 全部", p.title()),
                    Span::styled(format!(" ({})", app.accounts.len()), p.muted()),
                    Span::styled(u, p.accent().add_modifier(Modifier::BOLD)),
                ]))
            }
            SidebarItem::Group(g) => {
                let arrow = if app.collapsed_groups.contains(g) { "▸" } else { "▾" };
                let cnt = app.accounts.iter().filter(|a| a.groups.contains(g)).count();
                let unread = app.unread_count_group(g);
                let u = if unread > 0 { format!(" {unread}") } else { String::new() };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{arrow} {g}"), p.title()),
                    Span::styled(format!(" {cnt}"), p.subtle()),
                    Span::styled(u, p.accent()),
                ]))
            }
            SidebarItem::Account { id, .. } => {
                let acct = app.accounts.iter().find(|a| &a.id == id);
                let name_style = p.account_style(acct.and_then(|a| a.color.as_deref()));
                let is_idle = app.idle_states.get(id) == Some(&IdleStatus::Active);
                let (sym, sym_style) = match app.statuses.get(id) {
                    Some(AccountStatus::Ok { .. }) if is_idle => ("⚡", p.accent()),
                    Some(AccountStatus::Ok { .. }) => ("✓", p.subtle()),
                    Some(AccountStatus::Err { .. }) => ("✗", p.err()),
                    Some(AccountStatus::Syncing) => (spinner, p.warn()),
                    _ => ("·", p.subtle()),
                };
                let unread = app.unread_count_for(id);
                let u = if unread > 0 { format!(" {unread}") } else { String::new() };
                ListItem::new(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(sym, sym_style),
                    Span::raw(" "),
                    Span::styled(truncate_width(id, 11), name_style),
                    Span::styled(u, p.accent().add_modifier(Modifier::BOLD)),
                ]))
            }
        })
        .collect();

    let list = List::new(items)
        .style(p.card())
        .highlight_style(p.selected(focused))
        .highlight_symbol(if focused { "▸ " } else { "  " });
    f.render_stateful_widget(list, inner, &mut app.sidebar_state);
}

fn draw_list(f: &mut Frame, app: &mut App, p: &Palette, area: Rect) {
    let focused = app.focus == Focus::List;
    let vis_len = app.visible_len();

    let scope = match &app.active_filter {
        SidebarItem::All => app.folder_view.label(),
        SidebarItem::Group(g) => format!("{g} · {}", app.folder_view.label()),
        SidebarItem::Account { id, .. } => format!("{id} · {}", app.folder_view.label()),
    };
    let inner = render_card(f, area, &format!("{scope} ({vis_len})"), focused, app.theme, p, p.card_bg);
    app.pane_areas.list = Some(inner);

    let inner_w = inner.width.saturating_sub(2) as usize;
    let mut err_lines: Vec<(String, String)> = vec![];
    for a in &app.accounts {
        if app.account_in_active_filter(a) {
            if let Some(AccountStatus::Err { short, .. }) = app.statuses.get(&a.id) {
                err_lines.push((a.id.clone(), short.clone()));
            }
        }
    }

    if vis_len == 0 && err_lines.is_empty() {
        let msg = if app.summary_counts().2 > 0 || app.loading_more_pending > 0 || app.searching_server {
            format!("{} 正在拉取邮件...", app.spinner_char())
        } else {
            "没有匹配的邮件（按 F 切文件夹，或 / 后 Ctrl-s 搜服务器）".into()
        };
        f.render_widget(Paragraph::new(msg).style(p.muted().bg(p.card_bg)), inner);
        return;
    }

    let view_h = inner.height.max(1) as usize;
    let footer_rows: usize = usize::from(app.loading_more_pending > 0 || (vis_len > 0 && app.folder_view == FolderView::DefaultInboxSpam));
    let total_rows = vis_len + footer_rows + err_lines.len();

    let mut offset = app.list_scroll_offset;
    if vis_len > 0 {
        if app.list_idx < offset {
            offset = app.list_idx;
        } else if app.list_idx >= offset + view_h {
            offset = app.list_idx + 1 - view_h;
        }
    } else {
        offset = 0;
    }
    if total_rows > view_h {
        offset = offset.min(total_rows - view_h);
    } else {
        offset = 0;
    }
    app.list_scroll_offset = offset;

    let end = (offset + view_h).min(total_rows);
    let now = Local::now();
    let today = now.date_naive();
    let code_cutoff = now - chrono::Duration::minutes(app.cfg.code_max_age_mins);

    let mut items: Vec<ListItem> = Vec::with_capacity(end.saturating_sub(offset));
    for row_i in offset..end {
        if row_i < vis_len {
            let prefix = app.visible_row_at(row_i).map(|r| r.thread_prefix.as_str()).unwrap_or("");
            if let Some(m) = app.visible_mail_at(row_i) {
                items.push(mail_row(app, p, m, prefix, inner_w, today, code_cutoff));
            }
        } else if footer_rows > 0 && row_i == vis_len {
            if app.loading_more_pending > 0 {
                items.push(ListItem::new(Line::from(Span::styled(
                    format!("  {} 正在加载更多邮件...", app.spinner_char()),
                    p.accent(),
                ))));
            } else {
                let more_accts = app.more_available_accounts();
                if more_accts > 0 {
                    items.push(ListItem::new(Line::from(Span::styled(
                        format!("  ↓ 继续下拉或按 + 加载更早邮件（{more_accts} 个账号还有更早邮件）"),
                        p.subtle(),
                    ))));
                } else if app.summary_counts().2 == 0 {
                    items.push(ListItem::new(Line::from(Span::styled("  ── 已加载全部邮件 ──", p.subtle()))));
                }
            }
        } else {
            let err_idx = row_i.saturating_sub(vis_len + footer_rows);
            if let Some((id, reason)) = err_lines.get(err_idx) {
                items.push(ListItem::new(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(pad_width(id, 8), p.err()),
                    Span::styled(format!(" ✗ {reason}"), p.err()),
                ])));
            }
        }
    }

    let mut view_state = ListState::default();
    if vis_len > 0 && app.list_idx >= offset && app.list_idx < end {
        view_state.select(Some(app.list_idx - offset));
    }
    let list = List::new(items)
        .style(p.card())
        .highlight_style(p.selected(focused))
        .highlight_symbol(if focused { "▸ " } else { "  " });
    f.render_stateful_widget(list, inner, &mut view_state);
}

fn mail_row(
    app: &App,
    p: &Palette,
    m: &Mail,
    thread_prefix: &str,
    width: usize,
    today: chrono::NaiveDate,
    code_cutoff: chrono::DateTime<Local>,
) -> ListItem<'static> {
    let checked = app.is_checked(m);
    let dot = if checked {
        Span::styled("✓", p.warn().add_modifier(Modifier::BOLD))
    } else if m.flagged {
        Span::styled("★", p.warn())
    } else if m.unread {
        Span::styled("●", p.accent())
    } else {
        Span::raw(" ")
    };

    let acct = app.accounts.iter().find(|a| a.id == m.account);
    let acct_style = p.account_tag_style(acct.and_then(|a| a.color.as_deref()));

    let time_str = if m.date.date_naive() == today {
        m.date.format("%H:%M").to_string()
    } else {
        m.date.format("%m-%d").to_string()
    };

    let sender = pad_width(m.display_sender(), 11);
    let acct_s = pad_width(&m.account, 7);

    let code_str = m.top_code().unwrap_or("");
    let has_link = code_str.is_empty() && m.verify_link.is_some();
    let has_att = !m.attachments.is_empty();
    let right_w = if !code_str.is_empty() {
        code_str.len() + 3
    } else if has_link {
        3
    } else {
        0
    } + if has_att { 2 } else { 0 };

    let folder_tag = m.folder.short_tag().map(|t| format!("[{t}] ")).unwrap_or_default();
    let subj_w = width.saturating_sub(28 + right_w);
    let subj_full = format!("{thread_prefix}{folder_tag}{}", m.subject);
    let subj_s = pad_width(&subj_full, subj_w);

    let subj_style = if m.folder.is_spam() {
        p.subtle()
    } else if m.unread {
        p.title()
    } else {
        p.text_style()
    };

    let mut spans = vec![
        dot,
        Span::raw(" "),
        Span::styled(acct_s, acct_style),
        Span::raw(" "),
        Span::styled(time_str, p.subtle()),
        Span::raw(" "),
        Span::styled(sender, p.muted()),
        Span::raw(" "),
        Span::styled(subj_s, subj_style),
    ];

    if has_att {
        spans.push(Span::styled("📎", p.subtle()));
    }
    if !code_str.is_empty() {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(format!(" {code_str} "), p.code_style(m.date < code_cutoff)));
    } else if has_link {
        spans.push(Span::raw(" "));
        spans.push(Span::styled("🔗", p.link_style()));
    }

    ListItem::new(Line::from(spans))
}

fn draw_preview(f: &mut Frame, app: &mut App, p: &Palette, area: Rect) {
    let focused = app.focus == Focus::Preview;
    // 预估内部宽高用于构建缓存（与 render_card 一致：宽 -4，高在浮岛下 -4，原生下 -2）
    let inner_w = area.width.saturating_sub(4).max(10) as usize;
    let inner_h = if app.theme.is_islands() && area.height >= 6 {
        area.height.saturating_sub(4) as usize
    } else {
        area.height.saturating_sub(2) as usize
    };

    let cache_key = {
        let Some(mail) = app.selected_mail() else {
            app.preview_max_scroll = 0;
            let inner = render_card(f, area, "正文", focused, app.theme, p, p.card_bg);
            app.pane_areas.preview = Some(inner);
            f.render_widget(Paragraph::new("未选中邮件").style(p.muted().bg(p.card_bg)), inner);
            return;
        };
        PreviewCacheKey {
            mail_key: App::mail_key(mail),
            inner_w,
            show_raw_headers: app.show_raw_headers,
            code_candidate_idx: app.code_candidate_idx,
            flagged: mail.flagged,
            truncated: mail.truncated,
            body_len: mail.body.len(),
            theme: app.theme,
        }
    };

    let cache_hit = app.preview_cache.as_ref().is_some_and(|c| c.key == cache_key);
    if !cache_hit {
        if let Some(mail) = app.selected_mail() {
            let headers_owned = if app.show_raw_headers { Some(app.load_headers_for(mail)) } else { None };
            let (lines, wrapped_rows) = build_preview_lines(mail, p, inner_w, app.code_candidate_idx, headers_owned.as_deref());
            app.preview_cache = Some(PreviewCache { key: cache_key, lines, wrapped_rows });
        }
    }

    let Some(cached) = app.preview_cache.as_ref() else { return };
    let max_scroll = cached.wrapped_rows.saturating_sub(inner_h) as u16;
    app.preview_max_scroll = max_scroll;
    if app.preview_scroll > max_scroll {
        app.preview_scroll = max_scroll;
    }

    let pct = if max_scroll == 0 {
        String::new()
    } else {
        format!(" {}%", ((app.preview_scroll as usize) * 100 / (max_scroll as usize)).min(100))
    };
    let title = if app.preview_zoom {
        format!("正文{pct} · 全屏 [z/Esc 返回]")
    } else {
        format!("正文{pct}")
    };

    let inner = render_card(f, area, &title, focused, app.theme, p, p.card_bg);
    app.pane_areas.preview = Some(inner);

    let view_lines: Vec<Line<'_>> = cached
        .lines
        .iter()
        .map(|l| {
            let spans: Vec<Span<'_>> = l.spans.iter().map(|s| Span::styled(s.content.as_ref(), s.style)).collect();
            Line::from(spans)
        })
        .collect();
    let para = Paragraph::new(view_lines)
        .style(p.card())
        .wrap(Wrap { trim: false })
        .scroll((app.preview_scroll, 0));
    f.render_widget(para, inner);
}

fn build_preview_lines(
    mail: &Mail,
    p: &Palette,
    inner_w: usize,
    code_candidate_idx: usize,
    raw_headers_view: Option<&str>,
) -> (Vec<Line<'static>>, usize) {
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled("From  ", p.subtle()),
        Span::styled(mail.from.display(), p.title()),
    ]));
    if !mail.to.is_empty() {
        let to_s: Vec<String> = mail.to.iter().map(|a| a.email.clone()).collect();
        lines.push(Line::from(vec![
            Span::styled("To    ", p.subtle()),
            Span::styled(to_s.join(", "), p.muted()),
        ]));
    }
    lines.push(Line::from(vec![
        Span::styled("Subj  ", p.subtle()),
        Span::styled(mail.subject.clone(), p.title()),
    ]));
    let star_str = if mail.flagged { " ★" } else { "" };
    lines.push(Line::from(vec![
        Span::styled("Date  ", p.subtle()),
        Span::styled(mail.date.format("%Y-%m-%d %H:%M:%S").to_string(), p.muted()),
        Span::styled(format!("  [{} · {}]{star_str}", mail.account, mail.folder.label()), p.subtle()),
    ]));

    if !mail.codes.is_empty() {
        let active_idx = code_candidate_idx.min(mail.codes.len() - 1);
        let mut spans = vec![Span::styled("Code  ", p.subtle())];
        for (i, c) in mail.codes.iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw("  "));
            }
            if i == active_idx {
                spans.push(Span::styled(format!(" {} ", c.value), p.code_highlight()));
            } else {
                spans.push(Span::styled(c.value.clone(), p.muted()));
            }
        }
        if mail.codes.len() > 1 {
            spans.push(Span::styled("  (Tab 切换)", p.subtle()));
        }
        lines.push(Line::from(spans));
    }

    if let Some(vl) = &mail.verify_link {
        lines.push(Line::from(vec![
            Span::styled("Link  ", p.subtle()),
            Span::styled(vl.value.url.clone(), p.link_style()),
        ]));
    }

    if !mail.attachments.is_empty() {
        let names: Vec<String> = mail.attachments.iter().map(|a| format!("{} ({}B)", a.filename, a.size)).collect();
        lines.push(Line::from(vec![
            Span::styled("附件  ", p.subtle()),
            Span::styled(names.join(", "), p.text_style()),
            Span::styled("  (按 S 下载)", p.accent()),
        ]));
    }

    lines.push(Line::from(Span::styled("─".repeat(inner_w.saturating_sub(1)), p.border(false))));

    if let Some(hdrs) = raw_headers_view {
        if hdrs.is_empty() {
            lines.push(Line::from(Span::styled("(无原始邮件头)", p.muted())));
        } else {
            for l in hdrs.lines() {
                lines.push(Line::from(Span::styled(l.to_string(), p.muted())));
            }
        }
    } else {
        let active_code = mail
            .codes
            .get(code_candidate_idx)
            .or_else(|| mail.codes.first())
            .map(|c| c.value.as_str());

        for l in mail.body.lines() {
            if let Some(code) = active_code {
                if let Some(pos) = l.find(code) {
                    lines.push(Line::from(vec![
                        Span::styled(l[..pos].to_string(), p.text_style()),
                        Span::styled(format!(" {code} "), p.code_highlight()),
                        Span::styled(l[pos + code.len()..].to_string(), p.text_style()),
                    ]));
                    continue;
                }
            }
            lines.push(Line::from(Span::styled(l.to_string(), p.text_style())));
        }

        if !mail.links.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled("── 链接（正文焦点按 1-9 打开）──", p.subtle())));
            for (i, link) in mail.links.iter().take(9).enumerate() {
                let label = if link.text.is_empty() {
                    link.url.clone()
                } else {
                    format!("{} → {}", truncate_width(&link.text, 24), link.url)
                };
                lines.push(Line::from(vec![
                    Span::styled(format!("[{}] ", i + 1), p.subtle()),
                    Span::styled(label, p.link_style()),
                ]));
            }
        }
    }

    if mail.truncated {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "── 正文超过 128KB 已截断，按 L 拉取完整正文 ──",
            p.warn().add_modifier(Modifier::BOLD),
        )));
    }

    let wrapped_rows: usize = lines
        .iter()
        .map(|l| {
            let w = l.width();
            if w == 0 { 1 } else { w.div_ceil(inner_w) }
        })
        .sum();
    (lines, wrapped_rows)
}

fn draw_bottombar(f: &mut Frame, app: &App, p: &Palette, area: Rect) {
    if app.searching {
        let line = Line::from(vec![
            Span::styled(" /", p.accent().add_modifier(Modifier::BOLD)),
            Span::styled(&app.search_input, p.title()),
            Span::styled("█", p.accent()),
            Span::styled("   (Enter 本地/FTS5搜  Ctrl-s 搜服务器旧信  Esc 清空)", p.muted()),
        ]);
        f.render_widget(Paragraph::new(line).style(p.canvas()), area);
        return;
    }

    let line = if let Some(toast) = app.current_toast() {
        Line::from(vec![Span::styled(format!(" {toast}"), p.ok().add_modifier(Modifier::BOLD))])
    } else if app.focus == Focus::Preview {
        Line::from(Span::styled(
            " j/k 滚动  1-9 链接  z 全屏  L 拉全文  S 附件  c 复制码  m/a/f 写/回/转  K 切主题  h/Esc 回列表",
            p.muted(),
        ))
    } else {
        Line::from(Span::styled(
            " h/l 切岛  Space 多选  T 会话  F 文件夹  D 草稿  m/a/f 写/回/转  t/*/d(W开写)  K 切主题  / 搜  ? 帮助",
            p.muted(),
        ))
    };
    f.render_widget(Paragraph::new(line).style(p.canvas()), area);
}

fn draw_help(f: &mut Frame, theme: ThemeMode, p: &Palette, area: Rect) {
    let w = 80u16.min(area.width.saturating_sub(4));
    let h = 29u16.min(area.height.saturating_sub(2));
    let rect = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    f.render_widget(Clear, rect);
    let inner = render_card(f, rect, "快捷键帮助", true, theme, p, p.popup_bg);

    let lines = vec![
        Line::from(Span::styled("导航、视图与主题（支持鼠标滚轮与点击，拖选复制按住 Option/Shift）", p.title())),
        Line::from("  h / l / ← / →     左岛 ↔ 中岛 ↔ 右岛     \\    隐藏/显示左岛"),
        Line::from("  j / k / ↑ / ↓     移动 / 正文滚动         g/G  顶部 / 底部"),
        Line::from("  z / T / K         正文全屏 / 会话串 / 切换主题（浅浮岛/深浮岛/原生）"),
        Line::from("  Ctrl-d / Ctrl-u   正文翻页                F    切换文件夹(已发送/废纸篓等)"),
        Line::from("  1-9               列表切分组 / 正文开编号链接"),
        Line::from(""),
        Line::from(Span::styled("取码、发信与完整内容", p.title())),
        Line::from("  Enter / c         复制验证码(Tab换候选)   v/V  复制 / 打开验证链接"),
        Line::from("  m / a / f         写新邮件 / 回复 / 转发  D    本地草稿箱(确认页按p暂存)"),
        Line::from("  L / S             拉完整正文 / 下附件     o/y  浏览器看HTML / 复制正文"),
        Line::from(""),
        Line::from(Span::styled("邮件管理（按 W 开关写权限；Space 多选批量操作，Esc 清空多选）", p.title())),
        Line::from("  t / *             切换已读未读 / 标星★    d    删除到废纸篓(支持多选)"),
        Line::from("  A / I             归档 / 移回收件箱       M    当前列表全部标已读"),
        Line::from(""),
        Line::from(Span::styled("搜索与同步", p.title())),
        Line::from("  /                 本地 + FTS5 瞬搜        Ctrl-s 服务端 IMAP SEARCH 搜旧信"),
        Line::from("  下拉到底 / +      加载更早邮件            r/R  增量刷新 / 强制全量刷新"),
        Line::from("  u / C / w         仅未读 / 仅验证码 / 等新码  s 原始头  ? 帮助  q 退出"),
        Line::from("  侧栏图标          ⚡ IDLE实时推送在线  ✓ 定时刷新  ✗ 同步失败"),
    ];

    f.render_widget(Paragraph::new(lines).style(p.popup()).wrap(Wrap { trim: false }), inner);
}

fn draw_confirm_send(f: &mut Frame, app: &App, p: &Palette, area: Rect) {
    let Some(cs) = &app.confirm_send else { return };
    let acct = &app.accounts[cs.account_idx];
    let w = 76u16.min(area.width.saturating_sub(4));
    let h = 22u16.min(area.height.saturating_sub(2));
    let rect = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    f.render_widget(Clear, rect);
    let inner = render_card(f, rect, "确认发送邮件", true, app.theme, p, p.popup_bg);

    let mut lines = vec![
        Line::from(vec![
            Span::styled("发件账号  ", p.subtle()),
            Span::styled(format!("{} <{}>", acct.id, acct.email), p.accent().add_modifier(Modifier::BOLD)),
            Span::styled("  (Tab 切换)", p.subtle()),
        ]),
        Line::from(vec![Span::styled("收件人    ", p.subtle()), Span::styled(cs.mail.to.join(", "), p.text_style())]),
    ];
    if !cs.mail.cc.is_empty() {
        lines.push(Line::from(vec![Span::styled("抄  送    ", p.subtle()), Span::styled(cs.mail.cc.join(", "), p.text_style())]));
    }
    if !cs.mail.bcc.is_empty() {
        lines.push(Line::from(vec![Span::styled("密  送    ", p.subtle()), Span::styled(cs.mail.bcc.join(", "), p.text_style())]));
    }
    lines.push(Line::from(vec![
        Span::styled("主  题    ", p.subtle()),
        Span::styled(
            if cs.mail.subject.is_empty() { "(无主题)".into() } else { cs.mail.subject.clone() },
            p.title(),
        ),
    ]));
    if !cs.mail.attachments.is_empty() {
        let att: Vec<String> = cs.mail.attachments.iter().map(|x| x.display().to_string()).collect();
        lines.push(Line::from(vec![Span::styled("附  件    ", p.subtle()), Span::styled(att.join(", "), p.text_style())]));
    }
    lines.push(Line::from(Span::styled("─".repeat(inner.width.saturating_sub(1) as usize), p.border(false))));
    for l in cs.mail.body.lines().take(7) {
        lines.push(Line::from(Span::styled(l.to_string(), p.text_style())));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled(" Enter/y 发送 ", Style::default().bg(p.ok).fg(p.brand_fg).add_modifier(Modifier::BOLD)),
        Span::raw("  "),
        Span::styled(" p 存草稿 ", p.badge()),
        Span::raw("  "),
        Span::styled(" e 继续编辑 ", p.code_highlight()),
        Span::raw("  "),
        Span::styled(" Tab 换号 ", p.accent()),
        Span::raw("  "),
        Span::styled(" Esc 取消 ", p.muted()),
    ]));

    f.render_widget(Paragraph::new(lines).style(p.popup()).wrap(Wrap { trim: false }), inner);
}

fn draw_confirm_action(f: &mut Frame, app: &App, p: &Palette, area: Rect) {
    let Some(act) = &app.confirm_action else { return };
    let w = 66u16.min(area.width.saturating_sub(4));
    let h = 9u16;
    let rect = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    f.render_widget(Clear, rect);

    let (title, msg) = match act {
        ConfirmAction::Delete { items } if items.len() == 1 => {
            let (account, _, _, subject) = &items[0];
            (
                "确认删除邮件",
                format!("将 [{account}] 的「{}」移到废纸篓？", truncate_width(subject, 36)),
            )
        }
        ConfirmAction::Delete { items } => (
            "确认批量删除邮件",
            format!("将已选中的 {} 封邮件移到废纸篓？", items.len()),
        ),
        ConfirmAction::MarkAllRead { items } => ("确认全部标为已读", format!("将当前列表中的 {} 封未读邮件全部标为已读？", items.len())),
    };

    let inner = render_card(f, rect, title, true, app.theme, p, p.popup_bg);
    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(format!("  {msg}"), p.text_style())),
        Line::from(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(" Enter / y 确认 ", Style::default().bg(p.err).fg(p.brand_fg).add_modifier(Modifier::BOLD)),
            Span::raw("    "),
            Span::styled(" Esc / n 取消 ", p.muted()),
        ]),
    ];

    f.render_widget(Paragraph::new(lines).style(p.popup()).wrap(Wrap { trim: false }), inner);
}

fn draw_folder_picker(f: &mut Frame, app: &App, p: &Palette, area: Rect) {
    let Some((choices, idx)) = &app.folder_picker else { return };
    let w = 52u16.min(area.width.saturating_sub(4));
    let h = (choices.len() as u16 + 5).min(area.height.saturating_sub(4)).max(9);
    let rect = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    f.render_widget(Clear, rect);
    let inner = render_card(f, rect, "切换文件夹（Enter 确认 / Esc 取消）", true, app.theme, p, p.popup_bg);

    let items: Vec<ListItem> = choices
        .iter()
        .map(|c| ListItem::new(Span::styled(format!(" {}", c.label), p.text_style())))
        .collect();
    let mut state = ListState::default();
    state.select(Some(*idx));
    let list = List::new(items)
        .style(p.popup())
        .highlight_style(p.selected(true))
        .highlight_symbol("▸ ");
    f.render_stateful_widget(list, inner, &mut state);
}

fn draw_drafts_picker(f: &mut Frame, app: &App, p: &Palette, area: Rect) {
    let Some((drafts, idx)) = &app.drafts_picker else { return };
    let w = 72u16.min(area.width.saturating_sub(4));
    let h = (drafts.len() as u16 + 6).min(area.height.saturating_sub(4)).max(9);
    let rect = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    f.render_widget(Clear, rect);
    let inner = render_card(f, rect, "本地草稿箱（Enter 续写 / d 删除 / Esc 取消）", true, app.theme, p, p.popup_bg);

    let items: Vec<ListItem> = drafts
        .iter()
        .map(|d| {
            let dt = Local
                .timestamp_opt(d.updated_at, 0)
                .single()
                .map(|t| t.format("%m-%d %H:%M").to_string())
                .unwrap_or_default();
            let to = if d.mail.to.is_empty() { "(未填收件人)".into() } else { d.mail.to.join(",") };
            let subj = if d.mail.subject.is_empty() { "(无主题)" } else { d.mail.subject.as_str() };
            ListItem::new(Span::styled(
                format!(" {} {:<8} → {} | {}", dt, d.account, truncate_width(&to, 18), truncate_width(subj, 24)),
                p.text_style(),
            ))
        })
        .collect();
    let mut state = ListState::default();
    state.select(Some(*idx));
    let list = List::new(items)
        .style(p.popup())
        .highlight_style(p.selected(true))
        .highlight_symbol("▸ ");
    f.render_stateful_widget(list, inner, &mut state);
}

fn truncate_width(s: &str, max_w: usize) -> String {
    if max_w == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut w = 0usize;
    for ch in s.chars() {
        let cw = UnicodeWidthStr::width(ch.encode_utf8(&mut [0; 4]));
        if w + cw > max_w {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out
}

fn pad_width(s: &str, target: usize) -> String {
    let t = truncate_width(s, target);
    let w = UnicodeWidthStr::width(t.as_str());
    if w >= target {
        t
    } else {
        format!("{t}{}", " ".repeat(target - w))
    }
}
