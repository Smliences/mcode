//! TUI 渲染：三栏焦点（粗边框 + 反色标题胶囊）、星标、文件夹选择器、草稿箱、删除/发送确认弹窗。

use chrono::{Local, TimeZone};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::app::{AccountStatus, App, ConfirmAction, Focus, FolderView, PreviewCache, PreviewCacheKey, SidebarItem};
use super::theme;
use crate::engine::IdleStatus;
use crate::mail::Mail;

pub fn draw(f: &mut Frame, app: &mut App) {
    let size = f.area();
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(5), Constraint::Length(1)])
        .split(size);

    draw_topbar(f, app, root[0]);
    draw_main(f, app, root[1]);
    draw_bottombar(f, app, root[2]);

    if app.show_help {
        draw_help(f, size);
    } else if app.confirm_send.is_some() {
        draw_confirm_send(f, app, size);
    } else if app.confirm_action.is_some() {
        draw_confirm_action(f, app, size);
    } else if app.folder_picker.is_some() {
        draw_folder_picker(f, app, size);
    } else if app.drafts_picker.is_some() {
        draw_drafts_picker(f, app, size);
    }
}

fn pane_block(title: String, focused: bool) -> Block<'static> {
    let label = if focused { format!(" ▶ {title} ") } else { format!(" {title} ") };
    Block::default()
        .borders(Borders::ALL)
        .border_type(theme::border_type(focused))
        .border_style(theme::border(focused))
        .title(Span::styled(label, theme::pane_title(focused)))
}

fn draw_topbar(f: &mut Frame, app: &App, area: Rect) {
    let (ok, total, syncing) = app.summary_counts();
    let mut spans = vec![
        Span::styled(" mcode ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        Span::raw("─ "),
    ];
    if syncing > 0 {
        spans.push(Span::styled(
            format!("{} 同步中 ({ok}/{total})", app.spinner_char()),
            Style::default().fg(Color::Yellow),
        ));
    } else {
        let color = if ok == total { Color::Green } else if ok == 0 { Color::Red } else { Color::Yellow };
        spans.push(Span::styled(format!("{ok}/{total} ok"), Style::default().fg(color)));
    }
    if app.showing_cached {
        spans.push(Span::styled(" [缓存]", Style::default().fg(Color::Cyan)));
    }
    let idle_cnt = app.idle_active_count();
    if idle_cnt > 0 {
        spans.push(Span::styled(format!(" ⚡{idle_cnt}"), theme::idle_active()));
    }
    if app.sending_pending > 0 {
        spans.push(Span::styled(
            format!(" ─ {} 发送中", app.spinner_char()),
            Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
        ));
    } else if app.searching_server {
        spans.push(Span::styled(
            format!(" ─ {} 搜索服务器", app.spinner_char()),
            Style::default().fg(Color::Magenta),
        ));
    } else if app.op_pending > 0 {
        spans.push(Span::styled(
            format!(" ─ {} 执行操作", app.spinner_char()),
            Style::default().fg(Color::Cyan),
        ));
    } else if app.loading_more_pending > 0 {
        spans.push(Span::styled(
            format!(" ─ {} 加载邮件", app.spinner_char()),
            Style::default().fg(Color::Cyan),
        ));
    } else if let Some(el) = app.last_sync_elapsed {
        spans.push(Span::styled(format!(" ─ {:.1}s", el.as_secs_f32()), theme::muted()));
    }

    if app.folder_view != FolderView::DefaultInboxSpam {
        spans.push(Span::styled(format!(" [文件夹:{}]", app.folder_view.label()), Style::default().fg(Color::LightCyan)));
    }
    if app.threaded {
        spans.push(Span::styled(" [会话]", Style::default().fg(Color::Cyan)));
    }
    if !app.selected_keys.is_empty() {
        spans.push(Span::styled(
            format!(" [已选 {}]", app.selected_keys.len()),
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ));
    }
    if app.write_enabled {
        spans.push(Span::styled(" [可写]", Style::default().fg(Color::Green)));
    }
    if app.watching {
        spans.push(Span::styled(" [等待新码]", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)));
    }
    if app.unread_only {
        spans.push(Span::styled(" [未读]", Style::default().fg(Color::Cyan)));
    }
    if app.code_only {
        spans.push(Span::styled(" [仅验证码]", Style::default().fg(Color::Yellow)));
    }
    if !app.search_input.is_empty() && !app.searching {
        spans.push(Span::styled(format!(" [/{}]", app.search_input), Style::default().fg(Color::Magenta)));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_main(f: &mut Frame, app: &mut App, area: Rect) {
    if app.preview_zoom {
        app.pane_areas.sidebar = None;
        app.pane_areas.list = None;
        app.pane_areas.preview = Some(area);
        draw_preview(f, app, area);
        return;
    }
    let show_side = app.show_sidebar && area.width >= 95;
    if show_side {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(22), Constraint::Percentage(46), Constraint::Min(30)])
            .split(area);
        app.pane_areas.sidebar = Some(cols[0]);
        app.pane_areas.list = Some(cols[1]);
        app.pane_areas.preview = Some(cols[2]);
        draw_sidebar(f, app, cols[0]);
        draw_list(f, app, cols[1]);
        draw_preview(f, app, cols[2]);
    } else if area.width >= 70 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
            .split(area);
        app.pane_areas.sidebar = None;
        app.pane_areas.list = Some(cols[0]);
        app.pane_areas.preview = Some(cols[1]);
        draw_list(f, app, cols[0]);
        draw_preview(f, app, cols[1]);
    } else {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(area);
        app.pane_areas.sidebar = None;
        app.pane_areas.list = Some(rows[0]);
        app.pane_areas.preview = Some(rows[1]);
        draw_list(f, app, rows[0]);
        draw_preview(f, app, rows[1]);
    }
}

fn draw_sidebar(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::Sidebar;
    let spinner = app.spinner_char();
    let items: Vec<ListItem> = app
        .sidebar_items
        .iter()
        .map(|item| match item {
            SidebarItem::All => {
                let total_unread: usize = app.accounts.iter().map(|a| app.unread_count_for(&a.id)).sum();
                let u = if total_unread > 0 { format!(" {total_unread}") } else { String::new() };
                ListItem::new(Line::from(vec![
                    Span::styled("▾ 全部", theme::title()),
                    Span::styled(format!(" ({}){u}", app.accounts.len()), theme::muted()),
                ]))
            }
            SidebarItem::Group(g) => {
                let arrow = if app.collapsed_groups.contains(g) { "▸" } else { "▾" };
                let cnt = app.accounts.iter().filter(|a| a.groups.contains(g)).count();
                let unread = app.unread_count_group(g);
                let u = if unread > 0 { format!(" {unread}") } else { String::new() };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{arrow} {g}"), theme::title()),
                    Span::styled(format!(" {cnt}{u}"), theme::muted()),
                ]))
            }
            SidebarItem::Account { id, .. } => {
                let acct = app.accounts.iter().find(|a| &a.id == id);
                let name_style = theme::account_style(acct.and_then(|a| a.color.as_deref()));
                let is_idle = app.idle_states.get(id) == Some(&IdleStatus::Active);
                let (sym, sym_style) = match app.statuses.get(id) {
                    Some(AccountStatus::Ok { .. }) if is_idle => ("⚡", theme::idle_active()),
                    Some(AccountStatus::Ok { .. }) => ("✓", theme::muted()),
                    Some(AccountStatus::Err { .. }) => ("✗", theme::err()),
                    Some(AccountStatus::Syncing) => (spinner, Style::default().fg(Color::Yellow)),
                    _ => ("·", theme::muted()),
                };
                let unread = app.unread_count_for(id);
                let u = if unread > 0 { format!(" {unread}") } else { String::new() };
                ListItem::new(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(sym, sym_style),
                    Span::raw(" "),
                    Span::styled(truncate_width(id, 11), name_style),
                    Span::styled(u, Style::default().fg(Color::Cyan)),
                ]))
            }
        })
        .collect();

    let list = List::new(items)
        .block(pane_block("账号".into(), focused))
        .highlight_style(theme::selected(focused))
        .highlight_symbol(if focused { "▸" } else { " " });
    f.render_stateful_widget(list, area, &mut app.sidebar_state);
}

fn draw_list(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::List;
    let vis_len = app.visible_len();
    let inner_w = area.width.saturating_sub(3) as usize;

    let mut err_lines: Vec<(String, String)> = vec![];
    for a in &app.accounts {
        if app.account_in_active_filter(a) {
            if let Some(AccountStatus::Err { short, .. }) = app.statuses.get(&a.id) {
                err_lines.push((a.id.clone(), short.clone()));
            }
        }
    }

    let scope = match &app.active_filter {
        SidebarItem::All => app.folder_view.label(),
        SidebarItem::Group(g) => format!("{g} · {}", app.folder_view.label()),
        SidebarItem::Account { id, .. } => format!("{id} · {}", app.folder_view.label()),
    };
    let block = pane_block(format!("{scope} ({vis_len})"), focused);

    if vis_len == 0 && err_lines.is_empty() {
        let msg = if app.summary_counts().2 > 0 || app.loading_more_pending > 0 || app.searching_server {
            format!("{} 正在拉取邮件...", app.spinner_char())
        } else {
            "没有匹配的邮件（按 F 切文件夹，或 / 后 Ctrl-s 搜服务器）".into()
        };
        f.render_widget(Paragraph::new(msg).style(theme::muted()).block(block), area);
        return;
    }

    let view_h = area.height.saturating_sub(2).max(1) as usize;
    let footer_rows: usize = usize::from(app.loading_more_pending > 0 || (vis_len > 0 && app.folder_view == FolderView::DefaultInboxSpam));
    let total_rows = vis_len + footer_rows + err_lines.len();

    // 可视窗口虚拟化：无论列表有几百还是上万封邮件，每帧仅排版屏幕可见的 ~30 行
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
                items.push(mail_row(app, m, prefix, inner_w, today, code_cutoff));
            }
        } else if footer_rows > 0 && row_i == vis_len {
            if app.loading_more_pending > 0 {
                items.push(ListItem::new(Line::from(Span::styled(
                    format!("  {} 正在加载更多邮件...", app.spinner_char()),
                    Style::default().fg(Color::Cyan),
                ))));
            } else {
                let more_accts = app.more_available_accounts();
                if more_accts > 0 {
                    items.push(ListItem::new(Line::from(Span::styled(
                        format!("  ↓ 继续下拉或按 + 加载更早邮件（{more_accts} 个账号还有更早邮件）"),
                        theme::muted(),
                    ))));
                } else if app.summary_counts().2 == 0 {
                    items.push(ListItem::new(Line::from(Span::styled("  ── 已加载全部邮件 ──", theme::muted()))));
                }
            }
        } else {
            let err_idx = row_i.saturating_sub(vis_len + footer_rows);
            if let Some((id, reason)) = err_lines.get(err_idx) {
                items.push(ListItem::new(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(pad_width(id, 8), theme::err()),
                    Span::styled(format!(" ✗ {reason}"), theme::err()),
                ])));
            }
        }
    }

    let mut view_state = ListState::default();
    if vis_len > 0 && app.list_idx >= offset && app.list_idx < end {
        view_state.select(Some(app.list_idx - offset));
    }
    let list = List::new(items)
        .block(block)
        .highlight_style(theme::selected(focused))
        .highlight_symbol(if focused { "▸" } else { " " });
    f.render_stateful_widget(list, area, &mut view_state);
}

fn mail_row(
    app: &App,
    m: &Mail,
    thread_prefix: &str,
    width: usize,
    today: chrono::NaiveDate,
    code_cutoff: chrono::DateTime<Local>,
) -> ListItem<'static> {
    let checked = app.is_checked(m);
    let dot = if checked {
        Span::styled("✓", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD))
    } else if m.flagged {
        Span::styled("★", Style::default().fg(Color::Yellow))
    } else if m.unread {
        Span::styled("●", Style::default().fg(Color::Cyan))
    } else {
        Span::raw(" ")
    };

    let acct = app.accounts.iter().find(|a| a.id == m.account);
    let acct_style = theme::account_tag_style(acct.and_then(|a| a.color.as_deref()));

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
        code_str.len() + 1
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
        theme::muted()
    } else if m.unread {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };

    let mut spans = vec![
        dot,
        Span::raw(" "),
        Span::styled(acct_s, acct_style),
        Span::raw(" "),
        Span::styled(time_str, theme::muted()),
        Span::raw(" "),
        Span::styled(sender, Style::default()),
        Span::raw(" "),
        Span::styled(subj_s, subj_style),
    ];

    if has_att {
        spans.push(Span::styled("📎", theme::muted()));
    }
    if !code_str.is_empty() {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(code_str.to_string(), theme::code_style(m.date < code_cutoff)));
    } else if has_link {
        spans.push(Span::raw(" "));
        spans.push(Span::styled("🔗", theme::link_style()));
    }

    ListItem::new(Line::from(spans))
}

fn draw_preview(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::Preview;
    let inner_w = area.width.saturating_sub(2).max(10) as usize;
    let inner_h = area.height.saturating_sub(2) as usize;

    let cache_key = {
        let Some(mail) = app.selected_mail() else {
            app.preview_max_scroll = 0;
            let block = pane_block("正文".into(), focused);
            f.render_widget(Paragraph::new("未选中邮件").style(theme::muted()).block(block), area);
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
        }
    };

    let cache_hit = app.preview_cache.as_ref().is_some_and(|c| c.key == cache_key);
    if !cache_hit {
        if let Some(mail) = app.selected_mail() {
            let headers_owned = if app.show_raw_headers { Some(app.load_headers_for(mail)) } else { None };
            let (lines, wrapped_rows) = build_preview_lines(mail, inner_w, app.code_candidate_idx, headers_owned.as_deref());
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

    // 零字符串拷贝：从缓存的 Line<'static> 借用 &str 视图送入 Paragraph
    let view_lines: Vec<Line<'_>> = cached
        .lines
        .iter()
        .map(|l| {
            let spans: Vec<Span<'_>> = l.spans.iter().map(|s| Span::styled(s.content.as_ref(), s.style)).collect();
            Line::from(spans)
        })
        .collect();
    let p = Paragraph::new(view_lines)
        .block(pane_block(title, focused))
        .wrap(Wrap { trim: false })
        .scroll((app.preview_scroll, 0));
    f.render_widget(p, area);
}

fn build_preview_lines(
    mail: &Mail,
    inner_w: usize,
    code_candidate_idx: usize,
    raw_headers_view: Option<&str>,
) -> (Vec<Line<'static>>, usize) {
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled("From: ", theme::muted()),
        Span::styled(mail.from.display(), Style::default().add_modifier(Modifier::BOLD)),
    ]));
    if !mail.to.is_empty() {
        let to_s: Vec<String> = mail.to.iter().map(|a| a.email.clone()).collect();
        lines.push(Line::from(vec![Span::styled("To:   ", theme::muted()), Span::raw(to_s.join(", "))]));
    }
    lines.push(Line::from(vec![
        Span::styled("Subj: ", theme::muted()),
        Span::styled(mail.subject.clone(), Style::default().add_modifier(Modifier::BOLD)),
    ]));
    let star_str = if mail.flagged { " ★" } else { "" };
    lines.push(Line::from(vec![
        Span::styled("Date: ", theme::muted()),
        Span::raw(mail.date.format("%Y-%m-%d %H:%M:%S").to_string()),
        Span::styled(format!("  [{} · {}]{star_str}", mail.account, mail.folder.label()), theme::muted()),
    ]));

    if !mail.codes.is_empty() {
        let active_idx = code_candidate_idx.min(mail.codes.len() - 1);
        let mut spans = vec![Span::styled("Code: ", theme::muted())];
        for (i, c) in mail.codes.iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw("  "));
            }
            if i == active_idx {
                spans.push(Span::styled(format!(" {} ", c.value), theme::code_highlight()));
            } else {
                spans.push(Span::styled(c.value.clone(), theme::muted()));
            }
        }
        if mail.codes.len() > 1 {
            spans.push(Span::styled("  (Tab 切换)", theme::muted()));
        }
        lines.push(Line::from(spans));
    }

    if let Some(vl) = &mail.verify_link {
        lines.push(Line::from(vec![
            Span::styled("Link: ", theme::muted()),
            Span::styled(vl.value.url.clone(), theme::link_style()),
        ]));
    }

    if !mail.attachments.is_empty() {
        let names: Vec<String> = mail.attachments.iter().map(|a| format!("{} ({}B)", a.filename, a.size)).collect();
        lines.push(Line::from(vec![
            Span::styled("附件: ", theme::muted()),
            Span::raw(names.join(", ")),
            Span::styled("  (按 S 下载)", Style::default().fg(Color::Cyan)),
        ]));
    }

    lines.push(Line::from(Span::styled("─".repeat(inner_w.saturating_sub(2)), theme::muted())));

    if let Some(hdrs) = raw_headers_view {
        if hdrs.is_empty() {
            lines.push(Line::from(Span::styled("(无原始邮件头)", theme::muted())));
        } else {
            for l in hdrs.lines() {
                lines.push(Line::from(Span::styled(l.to_string(), theme::muted())));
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
                        Span::raw(l[..pos].to_string()),
                        Span::styled(format!(" {code} "), theme::code_highlight()),
                        Span::raw(l[pos + code.len()..].to_string()),
                    ]));
                    continue;
                }
            }
            lines.push(Line::from(l.to_string()));
        }

        if !mail.links.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled("── 链接（正文焦点按 1-9 打开）──", theme::muted())));
            for (i, link) in mail.links.iter().take(9).enumerate() {
                let label = if link.text.is_empty() {
                    link.url.clone()
                } else {
                    format!("{} → {}", truncate_width(&link.text, 24), link.url)
                };
                lines.push(Line::from(vec![
                    Span::styled(format!("[{}] ", i + 1), theme::muted()),
                    Span::styled(label, theme::link_style()),
                ]));
            }
        }
    }

    if mail.truncated {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "── 正文超过 128KB 已截断，按 L 拉取完整正文 ──",
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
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

fn draw_bottombar(f: &mut Frame, app: &App, area: Rect) {
    if app.searching {
        let line = Line::from(vec![
            Span::styled(" /", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            Span::raw(&app.search_input),
            Span::styled("█", Style::default().fg(Color::Yellow)),
            Span::styled("   (Enter 本地/FTS5搜  Ctrl-s 搜服务器旧信  Esc 清空)", theme::muted()),
        ]);
        f.render_widget(Paragraph::new(line), area);
        return;
    }

    let line = if let Some(toast) = app.current_toast() {
        Line::from(vec![Span::styled(format!(" {toast}"), Style::default().fg(Color::Green).add_modifier(Modifier::BOLD))])
    } else if app.focus == Focus::Preview {
        Line::from(Span::styled(
            " j/k 滚动  1-9 开链接  z 全屏  L 拉全文  S 下附件  c 复制码  m/a/f 写/回/转  t 已读  d 删  h/Esc 回列表",
            theme::muted(),
        ))
    } else {
        Line::from(Span::styled(
            " h/l 切窗  Space 多选  T 会话  F 文件夹  D 草稿  m/a/f 写/回/转  t/*/d(W开写)  / 搜(Ctrl-s搜服)  ? 帮助",
            theme::muted(),
        ))
    };
    f.render_widget(Paragraph::new(line), area);
}

fn draw_help(f: &mut Frame, area: Rect) {
    let w = 76u16.min(area.width.saturating_sub(4));
    let h = 27u16.min(area.height.saturating_sub(2));
    let rect = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    f.render_widget(Clear, rect);

    let lines = vec![
        Line::from(Span::styled("导航与视图（支持鼠标滚轮与点击，拖选复制按住 Option/Shift）", theme::title())),
        Line::from("  h / l / ← / →     侧栏 ↔ 列表 ↔ 正文     \\    隐藏/显示侧栏"),
        Line::from("  j / k / ↑ / ↓     移动 / 正文滚动         g/G  顶部 / 底部"),
        Line::from("  z / T             正文全屏 / 切换会话串   F    切换文件夹(已发送/废纸篓等)"),
        Line::from("  Ctrl-d / Ctrl-u   正文翻页                1-9  列表切分组 / 正文开编号链接"),
        Line::from(""),
        Line::from(Span::styled("取码、发信与完整内容", theme::title())),
        Line::from("  Enter / c         复制验证码(Tab换候选)   v/V  复制 / 打开验证链接"),
        Line::from("  m / a / f         写新邮件 / 回复 / 转发  D    本地草稿箱(确认页按p暂存)"),
        Line::from("  L / S             拉完整正文 / 下附件     o/y  浏览器看HTML / 复制正文"),
        Line::from(""),
        Line::from(Span::styled("邮件管理（按 W 开关写权限；Space 多选批量操作，Esc 清空多选）", theme::title())),
        Line::from("  t / *             切换已读未读 / 标星★    d    删除到废纸篓(支持多选)"),
        Line::from("  A / I             归档 / 移回收件箱       M    当前列表全部标已读"),
        Line::from(""),
        Line::from(Span::styled("搜索与同步", theme::title())),
        Line::from("  /                 本地 + FTS5 瞬搜        Ctrl-s 服务端 IMAP SEARCH 搜旧信"),
        Line::from("  下拉到底 / +      加载更早邮件            r/R  增量刷新 / 强制全量刷新"),
        Line::from("  u / C / w         仅未读 / 仅验证码 / 等新码  s 原始头  ? 帮助  q 退出"),
        Line::from("  侧栏图标          ⚡ IDLE实时推送在线  ✓ 定时刷新  ✗ 同步失败"),
    ];

    let p = Paragraph::new(lines)
        .block(pane_block("快捷键帮助".into(), true))
        .wrap(Wrap { trim: false });
    f.render_widget(p, rect);
}

fn draw_confirm_send(f: &mut Frame, app: &App, area: Rect) {
    let Some(cs) = &app.confirm_send else { return };
    let acct = &app.accounts[cs.account_idx];
    let w = 74u16.min(area.width.saturating_sub(4));
    let h = 21u16.min(area.height.saturating_sub(2));
    let rect = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    f.render_widget(Clear, rect);

    let mut lines = vec![
        Line::from(vec![
            Span::styled("发件账号: ", theme::muted()),
            Span::styled(format!("{} <{}>", acct.id, acct.email), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::styled("  (Tab 切换)", theme::muted()),
        ]),
        Line::from(vec![Span::styled("收件人:   ", theme::muted()), Span::raw(cs.mail.to.join(", "))]),
    ];
    if !cs.mail.cc.is_empty() {
        lines.push(Line::from(vec![Span::styled("抄  送:   ", theme::muted()), Span::raw(cs.mail.cc.join(", "))]));
    }
    if !cs.mail.bcc.is_empty() {
        lines.push(Line::from(vec![Span::styled("密  送:   ", theme::muted()), Span::raw(cs.mail.bcc.join(", "))]));
    }
    lines.push(Line::from(vec![
        Span::styled("主  题:   ", theme::muted()),
        Span::styled(
            if cs.mail.subject.is_empty() { "(无主题)".into() } else { cs.mail.subject.clone() },
            Style::default().add_modifier(Modifier::BOLD),
        ),
    ]));
    if !cs.mail.attachments.is_empty() {
        let att: Vec<String> = cs.mail.attachments.iter().map(|p| p.display().to_string()).collect();
        lines.push(Line::from(vec![Span::styled("附  件:   ", theme::muted()), Span::raw(att.join(", "))]));
    }
    lines.push(Line::from(Span::styled("─".repeat(w.saturating_sub(4) as usize), theme::muted())));
    for l in cs.mail.body.lines().take(7) {
        lines.push(Line::from(l.to_string()));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled(" Enter/y 发送 ", Style::default().fg(Color::Black).bg(Color::Green).add_modifier(Modifier::BOLD)),
        Span::raw("  "),
        Span::styled(" p 存草稿 ", Style::default().fg(Color::Black).bg(Color::Cyan)),
        Span::raw("  "),
        Span::styled(" e 继续编辑 ", Style::default().fg(Color::Black).bg(Color::Yellow)),
        Span::raw("  "),
        Span::styled(" Tab 换号 ", theme::link_style()),
        Span::raw("  "),
        Span::styled(" Esc 取消 ", theme::muted()),
    ]));

    let p = Paragraph::new(lines)
        .block(pane_block("确认发送邮件".into(), true))
        .wrap(Wrap { trim: false });
    f.render_widget(p, rect);
}

fn draw_confirm_action(f: &mut Frame, app: &App, area: Rect) {
    let Some(act) = &app.confirm_action else { return };
    let w = 62u16.min(area.width.saturating_sub(4));
    let h = 8u16;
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

    let lines = vec![
        Line::from(""),
        Line::from(Span::raw(format!("  {msg}"))),
        Line::from(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(" Enter / y 确认 ", Style::default().fg(Color::Black).bg(Color::Red).add_modifier(Modifier::BOLD)),
            Span::raw("    "),
            Span::styled(" Esc / n 取消 ", theme::muted()),
        ]),
    ];

    let p = Paragraph::new(lines).block(pane_block(title.into(), true)).wrap(Wrap { trim: false });
    f.render_widget(p, rect);
}

fn draw_folder_picker(f: &mut Frame, app: &App, area: Rect) {
    let Some((choices, idx)) = &app.folder_picker else { return };
    let w = 48u16.min(area.width.saturating_sub(4));
    let h = (choices.len() as u16 + 4).min(area.height.saturating_sub(4)).max(8);
    let rect = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    f.render_widget(Clear, rect);

    let items: Vec<ListItem> = choices.iter().map(|c| ListItem::new(format!(" {}", c.label))).collect();
    let mut state = ListState::default();
    state.select(Some(*idx));
    let list = List::new(items)
        .block(pane_block("切换文件夹（Enter 确认 / Esc 取消）".into(), true))
        .highlight_style(theme::selected(true))
        .highlight_symbol("▸");
    f.render_stateful_widget(list, rect, &mut state);
}

fn draw_drafts_picker(f: &mut Frame, app: &App, area: Rect) {
    let Some((drafts, idx)) = &app.drafts_picker else { return };
    let w = 68u16.min(area.width.saturating_sub(4));
    let h = (drafts.len() as u16 + 5).min(area.height.saturating_sub(4)).max(8);
    let rect = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    f.render_widget(Clear, rect);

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
            ListItem::new(format!(" {} {:<8} → {} | {}", dt, d.account, truncate_width(&to, 18), truncate_width(subj, 24)))
        })
        .collect();
    let mut state = ListState::default();
    state.select(Some(*idx));
    let list = List::new(items)
        .block(pane_block("本地草稿箱（Enter 续写 / d 删除 / Esc 取消）".into(), true))
        .highlight_style(theme::selected(true))
        .highlight_symbol("▸");
    f.render_stateful_widget(list, rect, &mut state);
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
