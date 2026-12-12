//! `mcode send` 发信子命令：支持命令行参数、管道输入与 `$EDITOR` 交互写信。

use std::io::{self, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::account::Account;
use crate::cli::FilterArgs;
use crate::engine::Engine;
use crate::imap::conn::friendly;
use crate::imap::ops;
use crate::smtp::{format_draft_with_hints, parse_draft, send_mail_with_raw, OutgoingMail};

#[allow(clippy::too_many_arguments)]
pub async fn run(
    accounts: &[Account],
    engine: &Arc<Engine>,
    filter: &FilterArgs,
    rcpt: Vec<String>,
    cc: Vec<String>,
    bcc: Vec<String>,
    title: Option<String>,
    body: Option<String>,
    attach: Vec<String>,
    yes: bool,
    timeout: Duration,
    json: bool,
) -> Result<i32> {
    if accounts.is_empty() {
        bail!("没有可用的发件账号（用 -a 指定账号）");
    }
    let acct = &accounts[0];

    // 兼容全局 --to / --subject 和子命令 --rcpt / --title
    let mut to_list: Vec<String> = rcpt
        .into_iter()
        .flat_map(|s| s.split(',').map(|x| x.trim().to_string()).collect::<Vec<_>>())
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(t) = &filter.to {
        for x in t.split(',') {
            let x = x.trim();
            if !x.is_empty() && !to_list.iter().any(|e| e == x) {
                to_list.push(x.to_string());
            }
        }
    }
    let cc_list: Vec<String> = cc
        .into_iter()
        .flat_map(|s| s.split(',').map(|x| x.trim().to_string()).collect::<Vec<_>>())
        .filter(|s| !s.is_empty())
        .collect();
    let bcc_list: Vec<String> = bcc
        .into_iter()
        .flat_map(|s| s.split(',').map(|x| x.trim().to_string()).collect::<Vec<_>>())
        .filter(|s| !s.is_empty())
        .collect();
    let subject = title.or_else(|| filter.subject.clone()).unwrap_or_default();
    let attachments: Vec<PathBuf> = attach.into_iter().map(|p| crate::config::expand_tilde(&p)).collect();

    let stdin_body = if body.is_none() && !io::stdin().is_terminal() {
        let mut buf = String::new();
        io::stdin().read_to_string(&mut buf)?;
        Some(buf)
    } else {
        None
    };

    let mut mail = OutgoingMail {
        to: to_list,
        cc: cc_list,
        bcc: bcc_list,
        subject,
        body: body.or(stdin_body).unwrap_or_default(),
        attachments,
        in_reply_to: None,
        references: None,
    };

    // 缺少收件人或正文时，用 $EDITOR 打开草稿模板（附常用联系人与账号签名）
    let need_editor = mail.to.is_empty() || mail.body.is_empty();
    if need_editor {
        if !io::stdin().is_terminal() {
            bail!("非交互模式下必须提供 --to 和 --body（或通过管道传入正文）");
        }
        let contacts = load_contact_hints(engine.cache().map(|c| c.as_ref()));
        mail = edit_draft_in_editor(acct, &mail, &contacts)?;
        if mail.to.is_empty() {
            eprintln!("收件人为空，已取消发送。");
            return Ok(1);
        }
    }

    mail.validate()?;

    // 交互确认
    if !yes && !json && io::stdin().is_terminal() {
        println!("发件人: {} ({})", acct.id, acct.email);
        println!("收件人: {}", mail.to.join(", "));
        if !mail.cc.is_empty() {
            println!("抄  送: {}", mail.cc.join(", "));
        }
        if !mail.bcc.is_empty() {
            println!("密  送: {}", mail.bcc.join(", "));
        }
        println!("主  题: {}", if mail.subject.is_empty() { "(无主题)" } else { &mail.subject });
        if !mail.attachments.is_empty() {
            let names: Vec<String> = mail.attachments.iter().map(|p| p.display().to_string()).collect();
            println!("附  件: {}", names.join(", "));
        }
        let preview: String = mail.body.lines().take(5).collect::<Vec<_>>().join("\n");
        println!("──────── 正文预览 ────────\n{preview}\n──────────────────────────");
        print!("确认发送？[y/N]: ");
        io::stdout().flush()?;
        let mut ans = String::new();
        io::stdin().read_line(&mut ans)?;
        if !ans.trim().eq_ignore_ascii_case("y") {
            println!("已取消发送。");
            return Ok(1);
        }
    }

    let password = engine.resolve_credential(acct, timeout).await.context("读取发件账号凭据失败")?;
    match send_mail_with_raw(acct, &password, &mail, timeout).await {
        Ok((msg_id, raw_mime)) => {
            if acct.append_sent {
                let _ = ops::append_to_sent(None, acct, &password, None, &raw_mime, timeout).await;
            }
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "account": acct.id,
                        "from": acct.email,
                        "to": mail.to,
                        "subject": mail.subject,
                        "message_id": msg_id,
                    }))?
                );
            } else {
                println!(
                    "\x1b[32m✓ 已发送\x1b[0m  {} → {}  ({msg_id})",
                    acct.email,
                    mail.to.join(", ")
                );
            }
            Ok(0)
        }
        Err(e) => {
            let fe = friendly(acct, &e);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": false,
                        "account": acct.id,
                        "error": fe.short,
                        "detail": fe.detail,
                    }))?
                );
            } else {
                eprintln!("\x1b[31m✗ 发送失败\x1b[0m：{}", fe);
            }
            Ok(1)
        }
    }
}

pub fn load_contact_hints(db: Option<&crate::store::CacheDb>) -> Vec<String> {
    db.and_then(|d| d.list_known_contacts(None, 8).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|(email, name, _)| match name {
            Some(n) if !n.is_empty() => format!("{n} <{email}>"),
            _ => email,
        })
        .collect()
}

pub fn edit_draft_in_editor(acct: &Account, initial: &OutgoingMail, contacts: &[String]) -> Result<OutgoingMail> {
    let dir = std::env::temp_dir().join("mcode-drafts");
    std::fs::create_dir_all(&dir)?;
    let ts = chrono::Local::now().timestamp_millis();
    let path = dir.join(format!("draft-{ts}.eml.txt"));
    let content = format_draft_with_hints(acct, initial, contacts);
    std::fs::write(&path, &content)?;
    crate::config::chmod600(&path);

    let res = super::account::open_editor(&path, None);
    let edited = std::fs::read_to_string(&path).unwrap_or_default();
    let _ = std::fs::remove_file(&path);
    res?;
    parse_draft(&edited)
}
