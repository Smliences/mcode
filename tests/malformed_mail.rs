//! 畸形/恶意邮件输入的健壮性回归：确保解析与识别链路永不 panic。
//!
//! 输入全部来自外部（任何人发来的邮件），一旦 panic，因 release 使用
//! `panic = "abort"`，整个 TUI 会被直接杀掉、终端停在 alternate screen。
//! 这里用固定种子的伪随机数据做一轮轻量 fuzz，配合人工构造的边界样例。

use mcode::mail::parse::parse_raw;
use mcode::mail::FolderKind;

fn parse(raw: &[u8]) -> mcode::mail::Mail {
    parse_raw("test", FolderKind::Inbox, "INBOX", 1, 1, true, false, None, raw)
}

/// 把解析结果里所有可能被 UI 访问的字段都读一遍，顺带覆盖排序/展示路径
fn exercise(m: &mcode::mail::Mail) {
    let _ = m.top_code();
    let _ = m.display_sender();
    let _ = m.body.len();
    let _ = m.raw_html.as_deref().map(str::len);
    let _ = m.raw_headers.len();
    let _ = m.verify_link.as_ref().map(|l| l.score);
    let _ = m.links.len();
    let _ = m.attachments.len();
    let _ = m.codes.len();
}

#[test]
fn empty_and_truncated_inputs_do_not_panic() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("完全空", vec![]),
        ("单个换行", b"\r\n".to_vec()),
        ("只有行尾", b"\r\n\r\n".to_vec()),
        ("只有 From", b"From: a@b.com".to_vec()),
        ("头未结束", b"From: a@b.com\r\nSubject: hi".to_vec()),
        ("空主题", b"From: a@b.com\r\nSubject:\r\n\r\nbody".to_vec()),
        ("文件名非法", b"From: \r\n\r\n".to_vec()),
        ("无 From 无 Subject", b"Content-Type: text/plain\r\n\r\nhello".to_vec()),
        ("二进制正文", {
            let mut v = b"From: a@b.com\r\nSubject: bin\r\n\r\n".to_vec();
            v.extend_from_slice(&[0u8, 159, 146, 150, 255, 254, 13, 10]);
            v
        }),
        ("非法 UTF-8 头", {
            let mut v = b"From: ".to_vec();
            v.extend_from_slice(&[0xff, 0xfe, 0x80]);
            v.extend_from_slice(b"\r\nSubject: x\r\n\r\nbody");
            v
        }),
    ];

    for (name, raw) in cases {
        let m = parse(&raw);
        exercise(&m);
        assert!(!m.account.is_empty(), "[{name}] 账号应保留");
    }
}

#[test]
fn pathological_mime_structures_do_not_panic() {
    // 1. 100KB 单行头（超过常见缓冲假设）
    let long_header = format!("Subject: {}\r\n\r\nbody", "A".repeat(100_000));
    // 2. 未闭合的 multipart
    let unclosed = "From: a@b.com\r\nContent-Type: multipart/mixed; boundary=abc\r\n--abc\r\nContent-Type: text/plain\r\n\r\nhi";
    // 3. 嵌套 60 层 multipart
    let mut nested = String::from("From: a@b.com\r\nSubject: deep\r\n");
    for i in 0..60 {
        nested.push_str(&format!("Content-Type: multipart/mixed; boundary=b{i}\r\n\r\n--b{i}\r\n"));
    }
    nested.push_str("Content-Type: text/plain\r\n\r\ncode 123456\r\n");
    // 4. 非法 base64 的附件
    let bad_b64 = "From: a@b.com\r\nSubject: att\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: application/octet-stream; name=z.bin\r\nContent-Transfer-Encoding: base64\r\n\r\n!!!!not-base64!!!!\r\n--x--\r\n";
    // 5. HTML 里乱七八糟的标签与超长属性
    let mut html = String::from("From: a@b.com\r\nSubject: h\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><body>");
    html.push_str(&"<div class=\"a\" ".repeat(200));
    html.push_str("><script>var x='<b>';</script><a href=\"");

    for (name, body) in [
        ("超长头", long_header),
        ("未闭合 multipart", unclosed.to_string()),
        ("深层嵌套", nested),
        ("坏 base64", bad_b64.to_string()),
        ("畸形 HTML", html),
    ] {
        let m = parse(body.as_bytes());
        exercise(&m);
        assert!(m.uid == 1, "[{name}] 元数据应保留");
    }
}

/// 固定种子伪随机 fuzz：随机字节与随机「像邮件」的拼接都不能 panic
#[test]
fn seeded_fuzz_does_not_panic() {
    let mut state: u64 = 0x5EED_2026_1213;
    let mut next = move || {
        // xorshift64*
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };

    let seeds: [&[u8]; 4] = [
        b"From: a@b.com\r\nSubject: your code is 123456\r\n\r\nUse 123456 to sign in.",
        b"From: x@y.com\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<a href=\"https://e.com/v?t=1\">Verify</a><b>482913</b>",
        b"From: \r\nContent-Type: multipart/alternative; boundary=q\r\n\r\n--q\r\n\r\n",
        b"",
    ];

    for i in 0..400u32 {
        let n = (next() % 512) as usize;
        let mut raw: Vec<u8> = Vec::with_capacity(n + 32);
        raw.extend_from_slice(seeds[(i as usize) % seeds.len()]);
        for _ in 0..n {
            raw.push((next() & 0xFF) as u8);
        }
        let m = parse_raw("test", FolderKind::Inbox, "INBOX", i + 1, 1, true, false, None, &raw);
        exercise(&m);
    }
}
