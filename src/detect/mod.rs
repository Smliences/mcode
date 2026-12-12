//! 邮件内容分析：服务识别、验证码识别、验证链接识别。

pub mod link;
pub mod otp;
pub mod rules;
pub mod service;

use crate::mail::Mail;

pub fn analyze(mail: &mut Mail) {
    mail.service = service::detect(&mail.from.email, mail.from.name.as_deref(), &mail.subject);
    mail.codes = otp::extract(mail);
    mail.verify_link = link::extract(mail);
}
