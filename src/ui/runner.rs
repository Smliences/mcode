//! TUI 生命周期、鼠标捕获、$EDITOR 切换与零空转事件驱动主循环（EventStream + 动态休眠，静止待机 0% CPU）。

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{DisableMouseCapture, EnableMouseCapture, Event, EventStream};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use futures::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use super::app::{App, ConfirmSend};
use crate::account::Account;
use crate::cli::FilterArgs;
use crate::config::Config;
use crate::engine::Engine;

pub async fn run(
    cfg: Config,
    accounts: Vec<Account>,
    engine: Arc<Engine>,
    cli_filter: FilterArgs,
    fetch_num: Option<u32>,
    conn_timeout: Duration,
) -> Result<i32> {
    let mouse_enabled = cfg.mouse;
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    if mouse_enabled {
        let _ = execute!(stdout, EnableMouseCapture);
    }
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new(cfg, accounts, engine, cli_filter, fetch_num, conn_timeout);
    app.trigger_sync(false);

    let res = event_loop(&mut terminal, &mut app, mouse_enabled).await;

    for h in app.idle_handles.drain(..) {
        h.abort();
    }
    if let Some(db) = app.engine.cache() {
        if let Err(e) = db.prune(app.cfg.cache_max_per_account, app.cfg.cache_days) {
            tracing::warn!(err = %e, "清理过期缓存失败");
        }
    }

    if mouse_enabled {
        let _ = execute!(terminal.backend_mut(), DisableMouseCapture);
    }
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    res?;
    Ok(0)
}

/// 动态计算下一次需要唤醒主循环的精确时间点；完全静止时睡到下一次自动刷新或无限等待（0 唤醒、0% CPU）
fn next_wakeup(app: &App) -> Option<tokio::time::Instant> {
    let now = Instant::now();
    let mut earliest: Option<Instant> = None;
    let mut consider = |t: Instant| {
        earliest = Some(match earliest {
            Some(cur) => cur.min(t),
            None => t,
        });
    };

    if app.has_active_spinner() {
        consider(now + Duration::from_millis(150));
    }
    if let Some((_, until)) = app.toast {
        consider(until);
    }
    if app.watching {
        consider(app.watch_last_poll + Duration::from_secs(app.cfg.poll_secs.max(1)));
    } else if app.cfg.refresh_secs > 0 {
        consider(app.last_auto_refresh + Duration::from_secs(app.cfg.refresh_secs));
    }

    earliest.map(tokio::time::Instant::from_std)
}

async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    mouse_enabled: bool,
) -> Result<()> {
    let mut term_stream = EventStream::new();

    app.ensure_visible_fresh();
    terminal.draw(|f| super::render::draw(f, app))?;

    loop {
        if let Some((acct_idx, draft, draft_id)) = app.pending_editor.take() {
            if acct_idx >= app.accounts.len() {
                app.set_toast("账号已不存在，已取消编辑");
                continue;
            }
            // 释放异步终端流，把 TTY 完整交还给外部 $EDITOR
            drop(term_stream);
            if mouse_enabled {
                let _ = execute!(terminal.backend_mut(), DisableMouseCapture);
            }
            disable_raw_mode()?;
            execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
            terminal.show_cursor()?;

            let acct = app.accounts[acct_idx].clone();
            let contacts = crate::modes::send::load_contact_hints(app.engine.cache().map(|c| c.as_ref()));
            let edit_res = crate::modes::send::edit_draft_in_editor(&acct, &draft, &contacts);

            enable_raw_mode()?;
            execute!(terminal.backend_mut(), EnterAlternateScreen)?;
            if mouse_enabled {
                let _ = execute!(terminal.backend_mut(), EnableMouseCapture);
            }
            terminal.clear()?;
            term_stream = EventStream::new();

            match edit_res {
                Ok(mail) => {
                    if mail.to.is_empty() && mail.body.trim().is_empty() {
                        app.set_toast("内容为空，已取消写信");
                    } else {
                        app.confirm_send = Some(ConfirmSend { account_idx: acct_idx, mail, draft_id });
                    }
                }
                Err(e) => {
                    app.set_toast(format!("编辑草稿失败：{e}"));
                }
            }
            app.ensure_visible_fresh();
            terminal.draw(|f| super::render::draw(f, app))?;
            continue;
        }

        let mut need_draw = false;
        let deadline = next_wakeup(app);
        let sleep_fut = async move {
            match deadline {
                Some(d) => tokio::time::sleep_until(d).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            biased;

            maybe_ev = term_stream.next() => {
                match maybe_ev {
                    Some(Ok(ev)) => {
                        if process_term_event(app, ev) {
                            return Ok(());
                        }
                        need_draw = true;
                    }
                    Some(Err(_)) | None => return Ok(()),
                }
            }

            Some(ev) = app.ev_rx.recv() => {
                app.apply_engine_event(ev);
                while let Ok(ev) = app.ev_rx.try_recv() {
                    app.apply_engine_event(ev);
                }
                need_draw = true;
            }

            _ = sleep_fut => {
                if let Some((_, until)) = app.toast {
                    if Instant::now() >= until {
                        app.toast = None;
                        need_draw = true;
                    }
                }
                if app.has_active_spinner() {
                    app.spinner_frame = app.spinner_frame.wrapping_add(1);
                    need_draw = true;
                }
                if app.watching
                    && app.watch_last_poll.elapsed() >= Duration::from_secs(app.cfg.poll_secs.max(1))
                    && app.summary_counts().2 == 0
                {
                    app.trigger_watch_poll();
                    need_draw = true;
                }
                if !app.watching
                    && app.cfg.refresh_secs > 0
                    && app.last_auto_refresh.elapsed() >= Duration::from_secs(app.cfg.refresh_secs)
                    && app.summary_counts().2 == 0
                {
                    app.trigger_auto_refresh();
                    need_draw = true;
                }
            }
        }

        if need_draw && app.pending_editor.is_none() {
            app.ensure_visible_fresh();
            terminal.draw(|f| super::render::draw(f, app))?;
        }
    }
}

fn process_term_event(app: &mut App, ev: Event) -> bool {
    match ev {
        Event::Key(key) => app.handle_key(key),
        Event::Mouse(m) => {
            app.handle_mouse(m);
            false
        }
        Event::Resize(_, _) => false,
        _ => false,
    }
}
