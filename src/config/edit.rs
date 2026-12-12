//! 用 toml_edit 增删改账号，保留原有注释和格式。

use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use toml_edit::{value, Array, ArrayOfTables, DocumentMut, Item, Table};

use super::AccountCfg;

pub fn load_doc(path: &Path) -> Result<DocumentMut> {
    let text = std::fs::read_to_string(path).with_context(|| format!("读取 {}", path.display()))?;
    text.parse::<DocumentMut>().with_context(|| format!("解析 {}", path.display()))
}

pub fn save_doc(path: &Path, doc: &DocumentMut) -> Result<()> {
    let text = doc.to_string();
    // 写之前校验一遍，避免写坏
    crate::config::parse(&text).context("修改后的配置校验失败，未写入")?;
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, &text)?;
    crate::config::chmod600(&tmp);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn accounts_mut(doc: &mut DocumentMut) -> Result<&mut ArrayOfTables> {
    if !doc.contains_key("account") {
        doc.insert("account", Item::ArrayOfTables(ArrayOfTables::new()));
    }
    doc["account"].as_array_of_tables_mut().ok_or_else(|| anyhow!("配置里的 account 不是 [[account]] 数组"))
}

fn find_index(arr: &ArrayOfTables, id: &str) -> Option<usize> {
    arr.iter().position(|t| t.get("id").and_then(|v| v.as_str()) == Some(id))
}

pub fn account_table(a: &AccountCfg) -> Table {
    let mut t = Table::new();
    t["id"] = value(a.id.as_str());
    t["email"] = value(a.email.as_str());
    if let Some(p) = &a.provider {
        t["provider"] = value(p.as_str());
    }
    t["password"] = value(a.password.as_str());
    if !a.groups.is_empty() {
        let mut arr = Array::new();
        for g in &a.groups {
            arr.push(g.as_str());
        }
        t["groups"] = value(arr);
    }
    if let Some(v) = &a.login {
        t["login"] = value(v.as_str());
    }
    if let Some(v) = &a.host {
        t["host"] = value(v.as_str());
    }
    if let Some(v) = a.port {
        t["port"] = value(v as i64);
    }
    if let Some(v) = &a.tls {
        t["tls"] = value(v.as_str());
    }
    if let Some(v) = &a.proxy {
        t["proxy"] = value(v.as_str());
    }
    if let Some(v) = a.imap_id {
        t["imap_id"] = value(v);
    }
    if let Some(v) = a.enabled {
        t["enabled"] = value(v);
    }
    t
}

pub fn add_account(doc: &mut DocumentMut, a: &AccountCfg) -> Result<()> {
    let arr = accounts_mut(doc)?;
    if find_index(arr, &a.id).is_some() {
        bail!("账号 id 已存在：{}", a.id);
    }
    if arr.iter().any(|t| t.get("email").and_then(|v| v.as_str()).map(|e| e.eq_ignore_ascii_case(&a.email)) == Some(true)) {
        bail!("邮箱已存在：{}", a.email);
    }
    arr.push(account_table(a));
    Ok(())
}

pub fn remove_account(doc: &mut DocumentMut, id: &str) -> Result<()> {
    let arr = accounts_mut(doc)?;
    let i = find_index(arr, id).ok_or_else(|| anyhow!("没有账号 {id}"))?;
    arr.remove(i);
    Ok(())
}

pub fn set_enabled(doc: &mut DocumentMut, id: &str, enabled: bool) -> Result<()> {
    let arr = accounts_mut(doc)?;
    let i = find_index(arr, id).ok_or_else(|| anyhow!("没有账号 {id}"))?;
    let t = arr.get_mut(i).ok_or_else(|| anyhow!("账号索引越界：{i}"))?;
    if enabled {
        t.remove("enabled");
    } else {
        t["enabled"] = value(false);
    }
    Ok(())
}

/// 账号在配置文件中的行号（account edit 跳转用）
pub fn account_line(text: &str, id: &str) -> Option<usize> {
    let lines: Vec<&str> = text.lines().collect();
    let needle_a = format!("id = \"{id}\"");
    let needle_b = format!("id=\"{id}\"");
    let pos = lines.iter().position(|l| {
        let l = l.trim();
        l == needle_a || l == needle_b
    })?;
    // 往上找 [[account]]
    let start = (0..=pos).rev().find(|&i| lines[i].trim() == "[[account]]").unwrap_or(pos);
    Some(start + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_remove_keeps_comments() {
        let mut doc: DocumentMut = crate::config::DEFAULT_TEMPLATE.parse().unwrap();
        let a = AccountCfg { id: "qq".into(), email: "1@qq.com".into(), password: "env:QQ".into(), groups: vec!["cn".into()], ..Default::default() };
        add_account(&mut doc, &a).unwrap();
        assert!(add_account(&mut doc, &a).is_err());
        let s = doc.to_string();
        assert!(s.contains("# mcode 配置文件"));
        let c = crate::config::parse(&s).unwrap();
        assert_eq!(c.accounts.len(), 1);
        set_enabled(&mut doc, "qq", false).unwrap();
        assert_eq!(crate::config::parse(&doc.to_string()).unwrap().accounts[0].enabled, Some(false));
        assert!(account_line(&doc.to_string(), "qq").is_some());
        remove_account(&mut doc, "qq").unwrap();
        assert_eq!(crate::config::parse(&doc.to_string()).unwrap().accounts.len(), 0);
    }
}
