//! TUI 生命周期、鼠标捕获、$EDITOR 切换与零延迟 tokio::select! 事件循环。

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::mpsc;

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

    let (in_tx, in_rx) = mpsc::unbounded_channel::<Event>();
    let paused = Arc::new(AtomicBool::new(false));
    let in_poll = Arc::new(AtomicBool::new(false));
    {
        let paused = Arc::clone(&paused);
        let in_poll = Arc::clone(&in_poll);
        std::thread::spawn(move || loop {
            if paused.load(Ordering::Acquire) {
                in_poll.store(false, Ordering::Release);
                std::thread::sleep(Duration::from_millis(15));
                continue;
            }
            in_poll.store(true, Ordering::Release);
            match event::poll(Duration::from_millis(40)) {
                Ok(true) => {
                    if let Ok(ev) = event::read() {
                        if in_tx.send(ev).is_err() {
                            break;
                        }
                    }
                }
                Ok(false) => {}
                Err(_) => break,
            }
        });
    }

    let res = event_loop(&mut terminal, &mut app, in_rx, &paused, &in_poll, mouse_enabled).await;

    for h in app.idle_handles.drain(..) {
        h.abort();
    }
    if let Some(db) = app.engine.cache() {
        let _ = db.prune(app.cfg.cache_max_per_account, app.cfg.cache_days);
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

async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    mut in_rx: mpsc::UnboundedReceiver<Event>,
    paused: &AtomicBool,
    in_poll: &AtomicBool,
    mouse_enabled: bool,
) -> Result<()> {
    let mut tick = tokio::time::interval(Duration::from_millis(150));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    app.ensure_visible_fresh();
    terminal.draw(|f| super::render::draw(f, app))?;

    loop {
        if let Some((acct_idx, draft, draft_id)) = app.pending_editor.take() {
            paused.store(true, Ordering::Release);
            for _ in 0..10 {
                if !in_poll.load(Ordering::Acquire) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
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
            while in_rx.try_recv().is_ok() {}
            paused.store(false, Ordering::Release);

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

        tokio::select! {
            biased;

            Some(ev) = in_rx.recv() => {
                if process_term_event(app, ev) {
                    return Ok(());
                }
                while app.pending_editor.is_none() {
                    let Ok(ev) = in_rx.try_recv() else { break };
                    if process_term_event(app, ev) {
                        return Ok(());
                    }
                }
                need_draw = true;
            }

            Some(ev) = app.ev_rx.recv() => {
                app.apply_engine_event(ev);
                while let Ok(ev) = app.ev_rx.try_recv() {
                    app.apply_engine_event(ev);
                }
                need_draw = true;
            }

            _ = tick.tick() => {
                if let Some((_, until)) = app.toast {
                    if Instant::now() >= until {
                        app.toast = None;
                        need_draw = true;
                    }
                }
                if app.summary_counts().2 > 0
                    || app.loading_more_pending > 0
                    || app.sending_pending > 0
                    || app.op_pending > 0
                    || app.searching_server
                {
                    app.spinner_frame = app.spinner_frame.wrapping_add(1);
                    need_draw = true;
                }
                if app.watching && app.watch_last_poll.elapsed() >= Duration::from_secs(app.cfg.poll_secs.max(1)) {
                    if app.summary_counts().2 == 0 {
                        app.trigger_watch_poll();
                        need_draw = true;
                    }
                }
                if !app.watching && app.cfg.refresh_secs > 0 && app.last_auto_refresh.elapsed() >= Duration::from_secs(app.cfg.refresh_secs) {
                    if app.summary_counts().2 == 0 {
                        app.trigger_sync(false);
                        need_draw = true;
                    }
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
