//! 模拟本地 SMTP 服务器，端到端验证 AUTH PLAIN、多收件人（含密送不入头）、中文主题正文与附件 MIME 往返解析。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use mail_parser::MessageParser;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use mcode::account::provider::Tls;
use mcode::account::Account;
use mcode::secret::SecretRef;
use mcode::smtp::{send_mail, OutgoingMail};

#[derive(Default)]
struct Captured {
    mail_from: String,
    rcpts: Vec<String>,
    auth_seen: bool,
    raw_data: Vec<u8>,
}

async fn start_mock_smtp(cap: Arc<Mutex<Captured>>) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let h = tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else { return };
        let (r, mut w) = stream.into_split();
        let mut reader = BufReader::new(r);
        let _ = w.write_all(b"220 mock.smtp ESMTP ready\r\n").await;

        let mut line = String::new();
        loop {
            line.clear();
            let Ok(n) = reader.read_line(&mut line).await else { break };
            if n == 0 {
                break;
            }
            let t = line.trim();
            let up = t.to_ascii_uppercase();
            if up.starts_with("EHLO") {
                let _ = w.write_all(b"250-mock.smtp\r\n250 AUTH PLAIN LOGIN\r\n").await;
            } else if up.starts_with("AUTH PLAIN") {
                cap.lock().unwrap().auth_seen = true;
                let _ = w.write_all(b"235 Authentication successful\r\n").await;
            } else if up.starts_with("MAIL FROM:") {
                cap.lock().unwrap().mail_from = t[10..].trim().to_string();
                let _ = w.write_all(b"250 OK\r\n").await;
            } else if up.starts_with("RCPT TO:") {
                cap.lock().unwrap().rcpts.push(t[8..].trim().to_string());
                let _ = w.write_all(b"250 OK\r\n").await;
            } else if up == "DATA" {
                let _ = w.write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n").await;
                let mut data = Vec::new();
                loop {
                    let mut dl = String::new();
                    let Ok(dn) = reader.read_line(&mut dl).await else { break };
                    if dn == 0 || dl == ".\r\n" || dl == ".\n" {
                        break;
                    }
                    // 反转透明点填充
                    let slice = if dl.starts_with("..") { &dl[1..] } else { &dl[..] };
                    data.extend_from_slice(slice.as_bytes());
                }
                cap.lock().unwrap().raw_data = data;
                let _ = w.write_all(b"250 Queued\r\n").await;
            } else if up == "QUIT" {
                let _ = w.write_all(b"221 Bye\r\n").await;
                break;
            } else {
                let _ = w.write_all(b"250 OK\r\n").await;
            }
        }
    });
    (port, h)
}

#[tokio::test]
async fn smtp_send_chinese_and_attachment() {
    let cap = Arc::new(Mutex::new(Captured::default()));
    let (port, srv) = start_mock_smtp(Arc::clone(&cap)).await;

    let att_path = std::env::temp_dir().join(format!("mcode-att-{}.txt", std::process::id()));
    std::fs::write(&att_path, "附件测试内容 12345").unwrap();

    let acct = Account {
        id: "mock".into(),
        email: "sender@example.org".into(),
        login: "sender@example.org".into(),
        provider: None,
        host: "127.0.0.1".into(),
        port: 143,
        tls: Tls::None,
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        smtp_tls: Tls::None,
        from_name: Some("测试发件人".into()),
        proxy: None,
        imap_id: false,
        folders: None,
        password: SecretRef::Env("UNUSED".into()),
        auth: mcode::account::AuthMode::Password,
        oauth_client_id: None,
        oauth_tenant: None,
        signature: None,
        append_sent: false,
        groups: vec![],
        enabled: true,
        color: None,
    };

    let mail = OutgoingMail {
        to: vec!["to@example.org".into()],
        cc: vec!["cc@example.org".into()],
        bcc: vec!["secret-bcc@example.org".into()],
        subject: "中文主题测试".into(),
        body: "你好，这是正文。\n.带点开头的行".into(),
        attachments: vec![att_path.clone()],
        in_reply_to: Some("<orig-1@example.org>".into()),
        references: Some("<orig-1@example.org>".into()),
    };

    let msg_id = send_mail(&acct, "pw123", &mail, Duration::from_secs(5)).await.unwrap();
    assert!(msg_id.starts_with("<mcode."));

    let c = cap.lock().unwrap();
    assert!(c.auth_seen);
    assert_eq!(c.mail_from, "<sender@example.org>");
    assert_eq!(c.rcpts, vec!["<to@example.org>", "<cc@example.org>", "<secret-bcc@example.org>"]);

    // 确认 Bcc 不会出现在 MIME 头部，且 mail-parser 能完整还原中文主题、正文和附件
    let raw_str = String::from_utf8_lossy(&c.raw_data);
    assert!(!raw_str.contains("secret-bcc@example.org"), "Bcc 不应泄露到邮件头");

    let parsed = MessageParser::default().parse(&c.raw_data).unwrap();
    assert_eq!(parsed.subject(), Some("中文主题测试"));
    let body = parsed.body_text(0).unwrap();
    assert!(body.contains("你好，这是正文。"));
    assert!(body.contains(".带点开头的行"));
    assert_eq!(parsed.attachment_count(), 1);

    srv.abort();
    let _ = std::fs::remove_file(att_path);
}
