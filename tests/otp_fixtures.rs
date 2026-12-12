//! 覆盖 55+ 常见中英文验证码/验证链接邮件模板与误判负例测试。

use mcode::mail::parse::parse_raw;
use mcode::mail::FolderKind;

fn eml(from: &str, subject: &str, body: &str) -> Vec<u8> {
    format!(
        "From: {from}\r\nTo: user@gmail.com\r\nSubject: {subject}\r\nDate: Sat, 12 Dec 2026 18:40:00 +0800\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}"
    )
    .into_bytes()
}

fn html_eml(from: &str, subject: &str, html: &str) -> Vec<u8> {
    format!(
        "From: {from}\r\nTo: user@gmail.com\r\nSubject: {subject}\r\nDate: Sat, 12 Dec 2026 18:40:00 +0800\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{html}"
    )
    .into_bytes()
}

fn check_code(name: &str, raw: &[u8], expected: Option<&str>) {
    let m = parse_raw("test", FolderKind::Inbox, "INBOX", 1, 1, true, false, None, raw);
    assert_eq!(
        m.top_code(),
        expected,
        "[{name}] expected={expected:?}, got={:?}, all_codes={:?}",
        m.top_code(),
        m.codes
    );
}

#[test]
fn fifty_plus_otp_templates() {
    let cases: Vec<(&str, Vec<u8>, Option<&str>)> = vec![
        // 1-10: 国际 AI / 开发平台
        ("OpenAI", eml("OpenAI <noreply@tm.openai.com>", "Your ChatGPT code is 482913", "Enter this code to continue: 482913. Expires in 10 minutes."), Some("482913")),
        ("OpenAI-HTML", html_eml("OpenAI <noreply@tm.openai.com>", "Verify your email", "<p>Your verification code is:</p><h1 style=\"font-size:32px\">739204</h1><p>© 2026 OpenAI</p>"), Some("739204")),
        ("Anthropic", eml("Claude <no-reply@anthropic.com>", "Your sign-in code", "Your sign-in code: 615829\nIt expires in 15 minutes."), Some("615829")),
        ("GitHub-6", eml("GitHub <noreply@github.com>", "[GitHub] Please verify your device", "Verification code: 928374\nIf you did not request this, ignore."), Some("928374")),
        ("GitHub-8", eml("GitHub <noreply@github.com>", "[GitHub] Sudo verification", "Your launch code: 84729103"), Some("84729103")),
        ("Google-G", eml("Google <noreply@accounts.google.com>", "Google Verification Code", "G-583920 is your Google verification code."), Some("583920")),
        ("Google-Plain", eml("Google <noreply@google.com>", "2-Step Verification", "Your Google verification code is 194827."), Some("194827")),
        ("Apple-EN", eml("Apple <appleid@id.apple.com>", "Verify your Apple Account", "Your verification code is: 304918"), Some("304918")),
        ("Apple-CN", eml("Apple <appleid@id.apple.com>", "验证您的 Apple 账户", "您的 Apple 账户验证码：602914，请在 10 分钟内输入。"), Some("602914")),
        ("Microsoft", eml("Microsoft <account-security-noreply@accountprotection.microsoft.com>", "Microsoft account security code", "Security code: 4920185\nThanks, The Microsoft team"), Some("4920185")),

        // 11-20: 云服务与工具
        ("AWS", eml("AWS <no-reply@amazonaws.com>", "Your AWS verification code", "Use this one-time verification code: 774821"), Some("774821")),
        ("Cloudflare", eml("Cloudflare <noreply@notify.cloudflare.com>", "Cloudflare login verification", "Your authentication code is 882193."), Some("882193")),
        ("Vercel", eml("Vercel <notifications@vercel.com>", "Vercel Sign-in Code", "Enter passcode 512904 to sign in."), Some("512904")),
        ("Cursor", eml("Cursor <noreply@cursor.sh>", "Sign in to Cursor", "Your one-time code is:\n\n391847\n\nValid for 10 minutes."), Some("391847")),
        ("Linear", eml("Linear <notifications@linear.app>", "Your Linear login code", "Your login code is 294-817."), Some("294817")),
        ("Notion", eml("Notion <notify@makenotion.com>", "Your temporary Notion login code", "Your temporary login code is: 649201"), Some("649201")),
        ("Figma", eml("Figma <no-reply@figma.com>", "Confirm your Figma email", "Enter verification code 708312 to confirm."), Some("708312")),
        ("Stripe", eml("Stripe <notifications@stripe.com>", "Your Stripe verification code", "Your verification code is 993104."), Some("993104")),
        ("Supabase", eml("Supabase <noreply@supabase.io>", "Confirm signup", "Enter this 6-digit OTP: 410928"), Some("410928")),
        ("HuggingFace", eml("Hugging Face <noreply@huggingface.co>", "Verify your email", "Your code: 557391"), Some("557391")),

        // 21-30: 社交 / 游戏 / 金融
        ("Discord", eml("Discord <noreply@discord.com>", "Discord Verification Code", "Your Discord verification code is 628194."), Some("628194")),
        ("Slack", eml("Slack <feedback@slack.com>", "Slack confirmation code", "Your confirmation code is below:\n\n481 920\n"), Some("481920")),
        ("Twitter-X", eml("X <info@x.com>", "471029 is your X verification code", "Confirm your email address using 471029."), Some("471029")),
        ("Reddit", eml("Reddit <noreply@redditmail.com>", "Your Reddit verification code", "Your verification code is 318492."), Some("318492")),
        ("Steam", eml("Steam Support <noreply@steampowered.com>", "Your Steam account: Access from new computer", "Here is the Steam Guard code you need to login:\n\nK7P2M\n\nThanks."), Some("K7P2M")),
        ("Epic", eml("Epic Games <help@epicgames.com>", "Your Two-Factor Sign In Code", "Your security code is 819273."), Some("819273")),
        ("PayPal", eml("PayPal <service@paypal.com>", "Your security code", "Your security code is 209384. Don't share it."), Some("209384")),
        ("Binance", eml("Binance <do-not-reply@ses.binance.com>", "[Binance] Confirm Your Registration", "Verification code:\n\n938271\n\nValid for 30 minutes."), Some("938271")),
        ("OKX", eml("OKX <noreply@okx.com>", "OKX Email Verification", "Your verification code is 716254."), Some("716254")),
        ("1Password", eml("1Password <no-reply@1password.com>", "Your 1Password verification code", "Enter this code: 591028"), Some("591028")),

        // 31-42: 国内云 / 互联网 / AI
        ("腾讯云", eml("腾讯云 <noreply@mail.cloud.tencent.com>", "腾讯云验证码通知", "尊敬的用户，您的邮箱验证码为：839201，15分钟内有效。"), Some("839201")),
        ("阿里云", eml("阿里云 <system@notice.aliyun.com>", "阿里云安全验证", "您正在进行邮箱验证，校验码是 462918，请勿泄露给他人。"), Some("462918")),
        ("网易", eml("网易通行证 <noreply@163.com>", "网易安全中心验证码", "您的动态码为【751903】，5分钟内有效。"), Some("751903")),
        ("火山引擎", eml("火山引擎 <noreply@volcengine.com>", "邮箱验证码", "您好，本次操作的验证码：284719，有效期10分钟。"), Some("284719")),
        ("飞书", eml("飞书 <noreply@feishu.cn>", "飞书登录验证码", "你的登录验证码为 639182，请在5分钟内使用。"), Some("639182")),
        ("华为云", eml("华为云 <noreply@huaweicloud.com>", "华为云验证码", "【华为云】验证码：910283，用于账号安全验证。"), Some("910283")),
        ("百度", eml("百度 <noreply@baidu.com>", "百度账号安全验证", "您的验证码是：528391，请勿告知他人。"), Some("528391")),
        ("哔哩哔哩", eml("哔哩哔哩 <noreply@bilibili.com>", "邮箱验证", "您的验证码为 394812，10分钟内有效。"), Some("394812")),
        ("智谱AI", eml("智谱AI <noreply@bigmodel.cn>", "智谱开放平台验证码", "您的登录验证码为：674829，请于5分钟内填写。"), Some("674829")),
        ("硅基流动", eml("SiliconFlow <noreply@siliconflow.cn>", "登录验证码", "您的验证码是 148293，10分钟内有效。"), Some("148293")),
        ("DeepSeek", eml("DeepSeek <noreply@deepseek.com>", "DeepSeek 验证码", "您的验证码为：809127，有效期10分钟。"), Some("809127")),
        ("Kimi", eml("月之暗面 <noreply@moonshot.cn>", "邮箱验证", "验证码 492817，用于绑定邮箱。"), Some("492817")),

        // 43-50: 杂项格式（HTML 加粗、字母数字混合、4位、8位、带括号、无标点）
        ("HTML-Strong", html_eml("Auth <noreply@acme.io>", "Login code", "<div>Use code <b>419283</b> to sign in.</div>"), Some("419283")),
        ("Alnum-Mix", eml("Service <noreply@svc.io>", "Verification code", "Your verification code is AB48CD. Please enter it."), Some("AB48CD")),
        ("Four-Digit", eml("App <noreply@app.io>", "PIN Code", "Your PIN code is 4921."), Some("4921")),
        ("Eight-Digit", eml("Bank <noreply@bank.io>", "One-time passcode", "Your one-time passcode is 83920145."), Some("83920145")),
        ("Spaces-3-3", eml("Service <noreply@foo.io>", "Confirm sign-in", "Verification code: 123 456"), Some("123456")),
        ("NodeSeek", eml("NodeSeek <noreply@nodeseek.com>", "注册验证码", "欢迎注册 NodeSeek，您的验证码为：582910"), Some("582910")),
        ("NVIDIA", eml("NVIDIA <no-reply@nvidia.com>", "NVIDIA Email Verification", "Your verification code is 742918."), Some("742918")),
        ("Oracle", eml("Oracle <noreply@oracle.com>", "Email Verification", "Passcode: 681924"), Some("681924")),

        // 51-57: 负例（绝不能误判为验证码！）
        ("Neg-Order", eml("Shop <orders@shop.com>", "Order confirmation", "Thanks for your purchase! Order #482913 total $2999.00 on 2026-12-12 18:42."), None),
        ("Neg-Price-CN", eml("账单 <billing@cloud.com>", "本月消费账单", "您 2026 年 12 月消费金额为 ¥1280 元，订单号：982341，如有疑问请致电客服 400800。"), None),
        ("Neg-Copyright", eml("Newsletter <news@site.com>", "Weekly Digest", "Read our latest post.\n\nUnsubscribe | Copyright © 2026 Acme Inc. All rights reserved."), None),
        ("Neg-URL-Only", eml("Blog <noreply@blog.com>", "New article", "Check out https://blog.com/posts/482913 for details."), None),
        ("Neg-Time-Duration", eml("Alert <noreply@monitor.io>", "Maintenance notice", "The system will be down for 1200 seconds starting at 18:42 UTC in 2026."), None),
        ("Neg-Invoice", eml("Stripe <billing@stripe.com>", "Receipt from Acme", "Invoice #849201 for $49.00 paid on Dec 12, 2026."), None),
        ("Neg-Plain-Chat", eml("Friend <bob@example.com>", "周末聚餐", "周六晚上见，地点在人民路，不用带东西。"), None),
        ("Neg-Hardware-Model", html_eml("Hang Huang <news@example.com>", "RTX 4090, RTX 5090 & CI job reasons", "<h1>RTX 4090, RTX 5090 &amp; CI job reasons</h1><p>Benchmark comparison of <b>RTX 4090</b> and <b>RTX 5090</b>.</p>"), None),
    ];

    assert!(cases.len() >= 55, "需要至少 55 个用例，当前 {}", cases.len());
    for (name, raw, expected) in cases {
        check_code(name, &raw, expected);
    }
}

#[test]
fn verify_link_extraction() {
    let raw = html_eml(
        "GitHub <noreply@github.com>",
        "Please verify your email address",
        r#"
        <html><body>
          <p>Click below to confirm:</p>
          <a href="https://github.com/users/verify_email?token=abcdef1234567890abcdef123456">Verify email address</a>
          <footer>
            <a href="https://github.com/unsubscribe?id=12345678901234567890">Unsubscribe</a>
            <a href="https://twitter.com/github">Twitter</a>
          </footer>
        </body></html>
        "#,
    );
    let m = parse_raw("g-95", FolderKind::Inbox, "INBOX", 10, 1, true, false, None, &raw);
    assert_eq!(m.service.as_deref(), Some("GitHub"));
    let link = m.verify_link.expect("应该识别出验证链接");
    assert!(link.value.url.contains("verify_email"));
}
