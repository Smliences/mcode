//! macOS 系统集成：pbcopy 剪贴板（含定时清空）、osascript 通知、open 打开链接/原文。

use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

pub fn copy_clipboard(text: &str) -> Result<()> {
    let mut child = Command::new("pbcopy")
        .stdin(Stdio::piped())
        .spawn()
        .context("启动 pbcopy 失败")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes())?;
    }
    let st = child.wait()?;
    if !st.success() {
        bail!("pbcopy 退出失败");
    }
    Ok(())
}

pub fn read_clipboard() -> Option<String> {
    let out = Command::new("pbpaste").output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// 在后台安排清空剪贴板（仅当内容仍等于 expected 时才清空）
pub fn schedule_clipboard_clear(expected: String, secs: u64) {
    if secs == 0 || expected.is_empty() {
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
        if read_clipboard().as_deref() == Some(expected.as_str()) {
            let _ = copy_clipboard("");
        }
    });
}

pub fn notify(title: &str, body: &str) {
    notify_full(title, None, body, Some("Glass"));
}

pub fn notify_full(title: &str, subtitle: Option<&str>, body: &str, sound: Option<&str>) {
    let esc = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace(['\r', '\n'], " ")
    };
    let mut script = format!("display notification \"{}\" with title \"{}\"", esc(body), esc(title));
    if let Some(sub) = subtitle.filter(|s| !s.trim().is_empty()) {
        script.push_str(&format!(" subtitle \"{}\"", esc(sub)));
    }
    if let Some(snd) = sound.filter(|s| !s.trim().is_empty()) {
        script.push_str(&format!(" sound name \"{}\"", esc(snd)));
    }
    let _ = Command::new("osascript")
        .args(["-e", &script])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

pub fn open_url(url: &str) -> Result<()> {
    let st = Command::new("open").arg(url).status().context("启动 open 失败")?;
    if !st.success() {
        bail!("打开失败：{url}");
    }
    Ok(())
}

/// 用系统浏览器打开 HTML 原文，返回临时文件路径（调用方在退出时清理）
pub fn open_html_preview(html: &str) -> Result<std::path::PathBuf> {
    let dir = std::env::temp_dir().join("mcode-preview");
    std::fs::create_dir_all(&dir)?;
    let ts = chrono::Local::now().timestamp_millis();
    let path = dir.join(format!("mail-{ts}.html"));
    std::fs::write(&path, html)?;
    crate::config::chmod600(&path);
    open_url(path.to_str().unwrap_or(""))?;
    Ok(path)
}

pub fn ring_bell() {
    print!("\x07");
    let _ = std::io::stdout().flush();
}
