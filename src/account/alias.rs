//! 地址别名归一化：Gmail 的 +tag / 点号 / googlemail，通用 +tag。

/// 归一化地址：小写；去掉 +tag；Gmail 去掉本地部分的点号并统一域名
pub fn normalize(addr: &str) -> String {
    let addr = addr.trim().trim_matches(['<', '>']).to_ascii_lowercase();
    let Some((local, domain)) = addr.rsplit_once('@') else { return addr };
    let domain = if domain == "googlemail.com" { "gmail.com" } else { domain };
    let local = local.split('+').next().unwrap_or(local);
    let local = if domain == "gmail.com" { local.replace('.', "") } else { local.to_string() };
    format!("{local}@{domain}")
}

/// 收件地址 addr 是否投递到 account_email
pub fn belongs(account_email: &str, addr: &str) -> bool {
    normalize(account_email) == normalize(addr)
}

/// `--to` 过滤：pattern 含 + 时精确匹配（大小写不敏感，Gmail 忽略点号）；否则按归一化匹配
pub fn to_matches(pattern: &str, addr: &str) -> bool {
    let p = pattern.trim().to_ascii_lowercase();
    let a = addr.trim().to_ascii_lowercase();
    if !p.contains('@') {
        // 只写了 +tag 或片段
        return a.contains(&p);
    }
    if p.contains('+') {
        let strip_dots = |s: &str| -> String {
            match s.rsplit_once('@') {
                Some((l, d)) if d == "gmail.com" || d == "googlemail.com" => format!("{}@gmail.com", l.replace('.', "")),
                _ => s.to_string(),
            }
        };
        return strip_dots(&p) == strip_dots(&a);
    }
    normalize(&p) == normalize(&a)
}

/// 生成 +tag 别名
pub fn make_alias(email: &str, tag: &str) -> String {
    match email.rsplit_once('@') {
        Some((l, d)) => format!("{}+{}@{}", l.split('+').next().unwrap_or(l), tag, d),
        None => email.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gmail_variants() {
        assert!(belongs("alice95@gmail.com", "Ali.Ce95+reg@googlemail.com"));
        assert!(!belongs("alice95@gmail.com", "alice96@gmail.com"));
        assert!(belongs("a@qq.com", "a+x@qq.com"));
        assert!(!belongs("a.b@qq.com", "ab@qq.com"));
    }

    #[test]
    fn to_filter() {
        assert!(to_matches("alice95+reg1@gmail.com", "ali.ce95+reg1@gmail.com"));
        assert!(!to_matches("alice95+reg1@gmail.com", "alice95+reg2@gmail.com"));
        assert!(to_matches("+reg1", "alice95+reg1@gmail.com"));
        assert!(to_matches("alice95@gmail.com", "alice95+any@gmail.com"));
    }

    #[test]
    fn alias() {
        assert_eq!(make_alias("a@gmail.com", "x"), "a+x@gmail.com");
    }
}
