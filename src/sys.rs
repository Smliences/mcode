//! 跨平台系统集成：剪贴板（含定时清空）、系统通知、打开链接/原文。
//! - macOS: pbcopy/pbpaste + osascript + open
//! - Linux: wl-copy/xclip/xsel + notify-send + xdg-open
//! - Windows: clip / PowerShell + Toast + cmd /C start

use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

fn run_stdin(prog: &str, args: &[&str], text: &str) -> Result<()> {
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("启动 {prog} 失败"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes())?;
    }
    let st = child.wait()?;
    if !st.success() {
        bail!("{prog} 退出失败");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn copy_clipboard(text: &str) -> Result<()> {
    run_stdin("pbcopy", &[], text)
}

#[cfg(target_os = "linux")]
pub fn copy_clipboard(text: &str) -> Result<()> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() && run_stdin("wl-copy", &[], text).is_ok() {
        return Ok(());
    }
    if run_stdin("xclip", &["-selection", "clipboard"], text).is_ok() {
        return Ok(());
    }
    if run_stdin("xsel", &["--clipboard", "--input"], text).is_ok() {
        return Ok(());
    }
    if run_stdin("wl-copy", &[], text).is_ok() {
        return Ok(());
    }
    bail!("未找到剪贴板工具（请安装 wl-clipboard、xclip 或 xsel）")
}

#[cfg(target_os = "windows")]
pub fn copy_clipboard(text: &str) -> Result<()> {
    run_stdin("clip", &[], text)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn copy_clipboard(_text: &str) -> Result<()> {
    bail!("当前系统不支持自动写入剪贴板")
}

#[cfg(target_os = "macos")]
pub fn read_clipboard() -> Option<String> {
    let out = Command::new("pbpaste").output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(target_os = "linux")]
pub fn read_clipboard() -> Option<String> {
    let candidates: &[(&str, &[&str])] = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        &[("wl-paste", &["--no-newline"]), ("xclip", &["-selection", "clipboard", "-o"]), ("xsel", &["--clipboard", "--output"])]
    } else {
        &[("xclip", &["-selection", "clipboard", "-o"]), ("xsel", &["--clipboard", "--output"]), ("wl-paste", &["--no-newline"])]
    };
    for (prog, args) in candidates {
        if let Ok(out) = Command::new(prog).args(*args).output() {
            if out.status.success() {
                return Some(String::from_utf8_lossy(&out.stdout).into_owned());
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
pub fn read_clipboard() -> Option<String> {
    let out = Command::new("powershell")
        .args(["-NoProfile", "-Command", "Get-Clipboard"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim_end_matches(['\r', '\n']).to_string())
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn read_clipboard() -> Option<String> {
    None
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

#[cfg(target_os = "macos")]
pub fn notify_full(title: &str, subtitle: Option<&str>, body: &str, sound: Option<&str>) {
    let script = build_osascript_notify(title, subtitle, body, sound);
    let _ = Command::new("osascript")
        .args(["-e", &script])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

#[cfg(target_os = "linux")]
pub fn notify_full(title: &str, subtitle: Option<&str>, body: &str, _sound: Option<&str>) {
    let full_body = match subtitle.filter(|s| !s.trim().is_empty()) {
        Some(sub) => format!("{sub}\n{body}"),
        None => body.to_string(),
    };
    let _ = Command::new("notify-send")
        .args(["-a", "mcode", title, &full_body])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

#[cfg(target_os = "windows")]
pub fn notify_full(title: &str, subtitle: Option<&str>, body: &str, _sound: Option<&str>) {
    let esc = |s: &str| s.replace('\'', "''").replace(['\r', '\n'], " ");
    let full_body = match subtitle.filter(|s| !s.trim().is_empty()) {
        Some(sub) => format!("{sub}: {body}"),
        None => body.to_string(),
    };
    let ps = format!(
        "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null; \
         $xml = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02); \
         $nodes = $xml.GetElementsByTagName('text'); \
         $nodes.Item(0).AppendChild($xml.CreateTextNode('{}')) > $null; \
         $nodes.Item(1).AppendChild($xml.CreateTextNode('{}')) > $null; \
         $toast = [Windows.UI.Notifications.ToastNotification]::new($xml); \
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('mcode').Show($toast)",
        esc(title),
        esc(&full_body)
    );
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn notify_full(_title: &str, _subtitle: Option<&str>, _body: &str, _sound: Option<&str>) {}

#[allow(dead_code)]
fn build_osascript_notify(title: &str, subtitle: Option<&str>, body: &str, sound: Option<&str>) -> String {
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
    script
}

#[cfg(target_os = "macos")]
pub fn open_url(url: &str) -> Result<()> {
    let st = Command::new("open").arg(url).status().context("启动 open 失败")?;
    if !st.success() {
        bail!("打开失败：{url}");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn open_url(url: &str) -> Result<()> {
    let st = Command::new("xdg-open").arg(url).status().context("启动 xdg-open 失败")?;
    if !st.success() {
        bail!("打开失败：{url}");
    }
    Ok(())
}

#[cfg(target_os = "windows")]
pub fn open_url(url: &str) -> Result<()> {
    let st = Command::new("cmd").args(["/C", "start", "", url]).status().context("启动默认程序失败")?;
    if !st.success() {
        bail!("打开失败：{url}");
    }
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn open_url(url: &str) -> Result<()> {
    bail!("当前系统不支持自动打开：{url}")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osascript_escapes_quotes_and_newlines() {
        let s = build_osascript_notify("mcode · \"qq\"", Some("Line1\nLine2"), "code \\ \"123\"", Some("Glass"));
        assert!(s.contains("with title \"mcode · \\\"qq\\\"\""));
        assert!(s.contains("subtitle \"Line1 Line2\""));
        assert!(s.contains("sound name \"Glass\""));
        assert!(!s.contains('\n'));
    }
}
