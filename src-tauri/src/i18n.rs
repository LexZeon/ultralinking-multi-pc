//! 界面文字：src/locales/<代码>.json，编译时由 build.rs 打进程序。
//! 托盘菜单用其中的 trayCollab / trayOpen / trayQuit / trayTipOn / trayTipOff；缺的词用英文。

use serde_json::{Map, Value};
use std::{collections::BTreeMap, sync::OnceLock};

include!(concat!(env!("OUT_DIR"), "/locales.rs"));

pub const FALLBACK: &str = "en";

pub type Dict = Map<String, Value>;

pub fn all() -> &'static BTreeMap<String, Dict> {
    static ALL: OnceLock<BTreeMap<String, Dict>> = OnceLock::new();
    ALL.get_or_init(|| {
        LOCALES
            .iter()
            .filter_map(|(code, raw)| match serde_json::from_str::<Dict>(raw) {
                Ok(d) => Some((code.to_string(), d)),
                Err(e) => {
                    eprintln!("locales/{code}.json 解析失败：{e}");
                    None
                }
            })
            .collect()
    })
}

/// 先精确匹配（zh-TW），再按主语言匹配（zh_CN → zh-CN），最后英文
pub fn normalize(lang: &str) -> String {
    let want = lang.replace('_', "-").to_ascii_lowercase();
    let codes: Vec<&String> = all().keys().collect();
    if let Some(c) = codes.iter().find(|c| c.to_ascii_lowercase() == want) {
        return c.to_string();
    }
    let base = want.split('-').next().unwrap_or("");
    if let Some(c) = codes
        .iter()
        .find(|c| c.to_ascii_lowercase().split('-').next() == Some(base))
    {
        return c.to_string();
    }
    FALLBACK.into()
}

pub fn system_lang() -> String {
    normalize(&sys_locale::get_locale().unwrap_or_else(|| FALLBACK.into()))
}

pub fn t(lang: &str, key: &str) -> String {
    let get = |l: &str| all().get(l)?.get(key)?.as_str().map(str::to_owned);
    get(lang).or_else(|| get(FALLBACK)).unwrap_or_else(|| key.into())
}
