//! 模拟本地明文 IMAP 服务器，并发测试 40 个账号：验证并发限流、隔离失败、拉取解析和退避机制。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use mcode::account::provider::Tls;
use mcode::account::Account;
use mcode::engine::Engine;
use mcode::imap::sync::FetchOptions;
use mcode::secret::{Resolver, SecretRef};

async fn start_mock_imap(
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { break };
            let active = Arc::clone(&active);
            let peak = Arc::clone(&peak);
            tokio::spawn(async move {
                let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(cur, Ordering::SeqCst);

                let (r, mut w) = stream.into_split();
                let mut reader = BufReader::new(r);
                let _ = w.write_all(b"* OK [CAPABILITY IMAP4rev1] Mock IMAP ready\r\n").await;

                let mut line = String::new();
                let mut user = String::new();
                loop {
                    line.clear();
                    let Ok(n) = reader.read_line(&mut line).await else { break };
                    if n == 0 {
                        break;
                    }
                    let trimmed = line.trim();
                    let mut parts = trimmed.splitn(3, ' ');
                    let tag = parts.next().unwrap_or("a");
                    let cmd = parts.next().unwrap_or("").to_ascii_uppercase();
                    let rest = parts.next().unwrap_or("");

                    match cmd.as_str() {
                        "LOGIN" => {
                            user = rest.split_whitespace().next().unwrap_or("").trim_matches('"').to_string();
                            // 模拟稍微耗时的网络往返，让并发限流真正生效
                            tokio::time::sleep(Duration::from_millis(25)).await;
                            if user.contains("bad") {
                                let _ = w.write_all(format!("{tag} NO [AUTHENTICATIONFAILED] Invalid credentials\r\n").as_bytes()).await;
                            } else {
                                let _ = w.write_all(format!("{tag} OK LOGIN completed\r\n").as_bytes()).await;
                            }
                        }
                        "LIST" => {
                            let _ = w.write_all(b"* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n").await;
                            let _ = w.write_all(format!("{tag} OK LIST completed\r\n").as_bytes()).await;
                        }
                        "EXAMINE" => {
                            let _ = w.write_all(b"* 1 EXISTS\r\n* OK [UIDVALIDITY 100]\r\n").await;
                            let _ = w.write_all(format!("{tag} OK [READ-ONLY] EXAMINE completed\r\n").as_bytes()).await;
                        }
                        "FETCH" => {
                            let num: u32 = user.chars().filter(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(1);
                            let code = format!("{:06}", 100000 + num);
                            let eml = format!(
                                "From: OpenAI <noreply@tm.openai.com>\r\nTo: {user}\r\nSubject: Your verification code is {code}\r\nDate: Sat, 12 Dec 2026 18:40:00 +0800\r\n\r\nYour ChatGPT code is {code}.\r\n"
                            );
                            let resp = format!(
                                "* 1 FETCH (UID 1 FLAGS () INTERNALDATE \"12-Dec-2026 18:40:00 +0800\" BODY[]<0> {{{}}}\r\n{})\r\n{tag} OK FETCH completed\r\n",
                                eml.len(),
                                eml
                            );
                            let _ = w.write_all(resp.as_bytes()).await;
                        }
                        "LOGOUT" => {
                            let _ = w.write_all(b"* BYE logout\r\n").await;
                            let _ = w.write_all(format!("{tag} OK LOGOUT completed\r\n").as_bytes()).await;
                            break;
                        }
                        _ => {
                            let _ = w.write_all(format!("{tag} OK\r\n").as_bytes()).await;
                        }
                    }
                }
                active.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    (port, handle)
}

#[tokio::test]
async fn forty_accounts_concurrency_and_isolation() {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (port, server) = start_mock_imap(Arc::clone(&active), Arc::clone(&peak)).await;

    let tmp_env = std::env::temp_dir().join(format!("mcode-mock-{}.env", std::process::id()));
    std::fs::write(&tmp_env, "MOCK_PW=secret123\n").unwrap();

    let mut accounts = Vec::new();
    for i in 0..40 {
        let is_bad = i % 10 == 0; // 4 个失败账号，36 个成功账号
        let id = if is_bad { format!("bad-{i}") } else { format!("acct-{i:02}") };
        accounts.push(Account {
            id: id.clone(),
            email: format!("{id}@example.org"),
            login: format!("{id}@example.org"),
            provider: None,
            host: "127.0.0.1".into(),
            port,
            tls: Tls::None,
            smtp_host: "127.0.0.1".into(),
            smtp_port: 25,
            smtp_tls: Tls::None,
            from_name: None,
            proxy: None,
            imap_id: false,
            folders: None,
            password: SecretRef::Env("MOCK_PW".into()),
            auth: mcode::account::AuthMode::Password,
            oauth_client_id: None,
            oauth_tenant: None,
            signature: None,
            append_sent: false,
            groups: vec!["mock".into()],
            enabled: true,
            color: None,
        });
    }

    let resolver = Arc::new(Resolver::new(tmp_env.clone()));
    // 全局 16，同主机 6 → 所有 40 个账号指向同一 127.0.0.1，实际峰值不应超过 6
    let engine = Arc::new(Engine::new(16, 6, resolver));
    let opts = FetchOptions {
        inbox_limit: 5,
        junk_limit: 0,
        timeout: Duration::from_secs(5),
        ..Default::default()
    };

    let summary = engine.sync_collect(&accounts, &opts, None).await;
    assert_eq!(summary.ok.len(), 36);
    assert_eq!(summary.failed.len(), 4);
    assert_eq!(summary.mails.len(), 36);
    assert!(summary.mails.iter().all(|m| m.top_code().is_some()));

    let observed_peak = peak.load(Ordering::SeqCst);
    assert!(observed_peak <= 6, "per_host 限流失效，峰值达到 {observed_peak}");
    assert!(observed_peak >= 2, "未能并发拉取，峰值仅 {observed_peak}");

    // 失败的账号应已进入退避状态
    assert!(engine.should_skip_backoff("bad-0").is_some());
    assert!(engine.should_skip_backoff("acct-01").is_none());

    server.abort();
    let _ = std::fs::remove_file(tmp_env);
}
