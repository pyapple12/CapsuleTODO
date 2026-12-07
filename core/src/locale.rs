//! 界面语言解析（PL029）：前端 `effective_language` 命令与 Rust 派生文案共用。
//!
//! `system` 在 Windows 走 `GetUserDefaultUILanguage`（kernel32 FFI，零新依赖）；
//! 非 Windows 读 `LANG` / `LC_ALL` 前缀，未知或非中文一律兜底英文。
//! 繁体 / 其它中文统一归 `zh-CN`（用户定案：暂不区分简繁）。

/// 应用支持的界面语言。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locale {
    /// 简体中文
    ZhCn,
    /// 英文
    EnUs,
}

impl Locale {
    /// BCP-47 标签（与前端 `Locale` 类型、config.json 的 `language` 值一致）。
    pub fn as_tag(self) -> &'static str {
        match self {
            Locale::ZhCn => "zh-CN",
            Locale::EnUs => "en-US",
        }
    }
}

/// 当前系统界面语言（Windows UI 语言；非 Windows 环境变量；未知/不支持兜底英文）。
pub fn system_locale() -> Locale {
    #[cfg(windows)]
    {
        let langid = unsafe { GetUserDefaultUILanguage() };
        // LANGID 低 10 位 = 主语言 ID；0x04 = 中文（简/繁统一归 zh-CN）。
        if langid & 0x03FF == 0x04 {
            Locale::ZhCn
        } else {
            Locale::EnUs
        }
    }
    #[cfg(not(windows))]
    {
        let tag = std::env::var("LC_ALL")
            .ok()
            .filter(|value| !value.is_empty())
            .or_else(|| std::env::var("LANG").ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if tag.starts_with("zh") {
            Locale::ZhCn
        } else {
            Locale::EnUs
        }
    }
}

/// 解析设置里的语言模式：显式值直取；`system` / 未知值走系统解析（设置层已校验，未知仅防御）。
pub fn resolve(mode: &str) -> Locale {
    match mode {
        "zh-CN" => Locale::ZhCn,
        "en-US" => Locale::EnUs,
        _ => system_locale(),
    }
}

/// 语言变化守候单步判据（PL029）：返回 `(下一 last, 是否广播)`。
///
/// `last = None` 表示手动模式；`mode = system` 且 `last` 为空时只登记当前语言、
/// 不广播；系统语言变化才广播。手动模式始终清空 last、不广播。
pub fn should_emit(mode: &str, last: Option<Locale>, current: Locale) -> (Option<Locale>, bool) {
    if mode != "system" {
        return (None, false);
    }
    match last {
        Some(previous) if previous != current => (Some(current), true),
        Some(_) => (Some(current), false),
        None => (Some(current), false),
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    /// 当前用户界面语言 ID（`LANGID`；主语言低 10 位，0x04 = 中文）。
    fn GetUserDefaultUILanguage() -> u16;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 显式模式必须精确解析，不受系统语言影响。
    #[test]
    fn explicit_modes_resolve_exactly() {
        assert_eq!(resolve("zh-CN"), Locale::ZhCn);
        assert_eq!(resolve("en-US"), Locale::EnUs);
    }

    /// 系统模式返回受支持的语言，且与 `system_locale` 同源（不 panic）。
    #[test]
    fn system_mode_returns_a_supported_locale() {
        let locale = system_locale();
        assert!(matches!(locale, Locale::ZhCn | Locale::EnUs));
        assert_eq!(resolve("system"), locale);
    }

    /// BCP-47 标签稳定（前后端契约）。
    #[test]
    fn tags_are_stable() {
        assert_eq!(Locale::ZhCn.as_tag(), "zh-CN");
        assert_eq!(Locale::EnUs.as_tag(), "en-US");
    }

    /// 守候判据：system 首次登记不广播，变化才广播；手动模式不广播。
    #[test]
    fn should_emit_only_on_system_change() {
        assert_eq!(
            should_emit("system", None, Locale::EnUs),
            (Some(Locale::EnUs), false)
        );
        assert_eq!(
            should_emit("system", Some(Locale::EnUs), Locale::ZhCn),
            (Some(Locale::ZhCn), true)
        );
        assert_eq!(
            should_emit("system", Some(Locale::ZhCn), Locale::ZhCn),
            (Some(Locale::ZhCn), false)
        );
        assert_eq!(
            should_emit("en-US", Some(Locale::ZhCn), Locale::EnUs),
            (None, false)
        );
    }
}
