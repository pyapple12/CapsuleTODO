//! 运行时设置持久化（PL003 窗口位置 + PL014.2 气泡提醒上限 + PL015 气泡热键 +
//! PL017 置顶 always_on_top 与吸附 snap_to_edge 开关，FIX010.8 补齐职责清单 +
//! FIX013.2 主题三态 theme）：JSON 原子写（同目录 .tmp 写入 + rename 替换，失败
//! 清理临时文件）。尺寸固定 300×400 不入配置，仅记位置；文件不存在 = 首启正常态
//! （白名单③回默认位）。

use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// 气泡提醒上限缺省值（serde default：旧 config.json 缺字段兼容）
pub const DEFAULT_MAX_BUBBLES: u32 = 5;

/// 气泡提醒上限最大值（FIX005.25 单一来源：钳制/设置板步进禁用/mock 三处共用，
/// 前端经 settings_get_bubble_max_limit 命令拉取——上限调整只改此处）
pub const MAX_BUBBLES_LIMIT: u32 = 20;

/// 气泡捕获全局热键缺省值（PL015：serde default 旧 config.json 缺字段兼容）
pub const DEFAULT_BUBBLE_HOTKEY: &str = "Ctrl+Alt+C";

/// 气泡提醒上限合法区间钳制（1~MAX_BUBBLES_LIMIT，与设置板步进同规）：读路径
///（config.json 加载点）与写路径（settings_set 命令）共用单一来源——手改文件
/// 越界静默收敛到边界（白名单⑤）
pub fn clamp_max_bubbles(value: u32) -> u32 {
    value.clamp(1, MAX_BUBBLES_LIMIT)
}

/// 主题三态合法值钳制（FIX013.2：0=跟随系统/1=浅色/2=暗色，读写两路径单一来源
/// 沿 clamp_max_bubbles 同规）——手改 config.json 越界值（>2）静默收敛 0（跟随，
/// 首启默认语义），白名单⑤扩围
pub fn clamp_theme(value: u8) -> u8 {
    if value <= 2 {
        value
    } else {
        0
    }
}

/// serde default 挂钩：config.json 缺 language 字段时回 system（PL029）
fn default_language() -> String {
    "system".to_string()
}

/// 界面语言模式合法值（PL029）：`system` / `zh-CN` / `en-US`。
pub fn is_valid_language(mode: &str) -> bool {
    matches!(mode, "system" | "zh-CN" | "en-US")
}

/// serde default 挂钩：旧 config.json 缺 max_bubbles 字段时回填 5（PL014.2）
fn default_max_bubbles() -> u32 {
    DEFAULT_MAX_BUBBLES
}

/// serde default 挂钩：旧 config.json 缺 bubble_hotkey 字段时回填 Ctrl+Alt+C（PL015）
fn default_bubble_hotkey() -> String {
    DEFAULT_BUBBLE_HOTKEY.to_string()
}

/// serde default 挂钩：config.json 缺 always_on_top 字段时回填 false（V0.2.0.0
/// 用户定案首启默认关——原 true 为"现状即置顶"过渡语义，置顶改由用户显式开启）
fn default_always_on_top() -> bool {
    false
}

/// serde default 挂钩：config.json 缺 snap_to_edge 字段时回填 false（V0.2.0.0
/// 用户定案首启默认关——原 true 为 PL017"默认开箱即用"语义，吸附改由用户显式开启）
fn default_snap_to_edge() -> bool {
    false
}

/// serde default 挂钩：config.json 缺 theme 字段时回填 0 = 跟随系统（FIX013.2，
/// 与 V0.2.0.0 首启默认定案一致）
fn default_theme() -> u8 {
    0
}

/// serde default 挂钩：config.json 缺 x/y 字段时回填哨兵（FIX007.1——字段级
/// default 按字段类型取 i32::default()=0，不走 struct Default，0 恰在主屏内会被
/// 落位判定误收 = 左上角；哨兵 i32::MIN 必判屏外 → 走 default_position 默认位）
fn sentinel_xy() -> i32 {
    i32::MIN
}

/// 贴边吸附触发阈值（窗口边距屏幕边 ≤ 此值即吸附，px）
pub const SNAP_THRESHOLD_PX: i32 = 50;

/// 贴边吸附落位与屏幕边的间距（px，用户定案 5px）
pub const SNAP_GAP_PX: i32 = 5;

/// 运行时设置（窗口位置 + 气泡提醒上限 + 气泡热键 + 置顶/吸附开关 + 主题三态；
/// serde default 容忍手改缺字段）
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WindowSettings {
    /// 窗口左上角 x（屏幕物理坐标；缺字段回哨兵 = 首启未落位，FIX007.1）
    #[serde(default = "sentinel_xy")]
    pub x: i32,
    /// 窗口左上角 y（屏幕物理坐标；缺字段回哨兵，与 struct Default 哨兵一致）
    #[serde(default = "sentinel_xy")]
    pub y: i32,
    /// 气泡提醒上限（PL014.2；旧 config.json 缺字段回填 5）
    #[serde(default = "default_max_bubbles")]
    pub max_bubbles: u32,
    /// 气泡捕获全局热键（PL015；旧 config.json 缺字段回填 Ctrl+Alt+C）
    #[serde(default = "default_bubble_hotkey")]
    pub bubble_hotkey: String,
    /// 窗口置顶开关（PL017；旧 config.json 缺字段回填 false——V0.2.0.0 首启默认关）
    #[serde(default = "default_always_on_top")]
    pub always_on_top: bool,
    /// 贴边吸附开关（PL017；旧 config.json 缺字段回填 false——V0.2.0.0 首启默认关）
    #[serde(default = "default_snap_to_edge")]
    pub snap_to_edge: bool,
    /// 主题三态（FIX013.2：0=跟随系统/1=浅色/2=暗色；旧 config.json 缺字段回填
    /// 0 = 跟随，越界值加载点钳制收敛 0）
    #[serde(default = "default_theme")]
    pub theme: u8,
    /// 界面语言模式（PL029）：`system` / `zh-CN` / `en-US`；缺字段回 system
    #[serde(default = "default_language")]
    pub language: String,
}

impl Default for WindowSettings {
    fn default() -> Self {
        Self {
            // FIX006.3 哨兵语义：x/y = i32::MIN 表示"首启未落位"（屏幕坐标不可达
            // 值，position_on_monitor 必判 false → 走 default_position 主屏右上
            // 默认位，FIX011 后默认位右上）。原 0,0 恰在主屏内被误判有效位 =
            // 首启贴左上角。
            // FIX010.9：值单源走 sentinel_xy()（与 serde 字段级 default 同源）
            x: sentinel_xy(),
            y: sentinel_xy(),
            max_bubbles: DEFAULT_MAX_BUBBLES,
            bubble_hotkey: DEFAULT_BUBBLE_HOTKEY.to_string(),
            always_on_top: default_always_on_top(),
            snap_to_edge: default_snap_to_edge(),
            theme: default_theme(),
            language: default_language(),
        }
    }
}

/// 设置持久化错误
#[derive(Debug, Error)]
pub enum SettingsError {
    /// JSON 解析失败（严格报错，不静默回默认）
    #[error("JSON 解析失败：{0}")]
    Json(#[from] serde_json::Error),
    /// IO 失败（读写/替换）
    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),
    /// 界面语言非法（PL029：合法值 system / zh-CN / en-US；严格报错，不静默回退）
    #[error("界面语言非法：{got}（应为 system / zh-CN / en-US）")]
    InvalidLanguage {
        /// 配置中的原始值
        got: String,
    },
}

/// 读取窗口设置；文件不存在返回 Ok(None)（首启正常态，白名单③），其余错误严格上抛
pub fn load(path: &Path) -> Result<Option<WindowSettings>, SettingsError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(SettingsError::Io(err)),
    };
    let mut settings: WindowSettings = serde_json::from_str(&text)?;
    // 界面语言严格校验（PL029）：非法值不静默回退，沿用 CP 口径。
    if !is_valid_language(&settings.language) {
        return Err(SettingsError::InvalidLanguage {
            got: settings.language,
        });
    }
    // 载入规范化单点（FIX004.17）：上限钳制与热键回默认同段——config.json 载入即合法，
    // 调用方无需二次钳制（钳制函数为读写两路径单一来源，白名单⑤）
    settings.max_bubbles = clamp_max_bubbles(settings.max_bubbles);
    // 主题三态钳制（FIX013.2）：越界收敛 0（跟随），与上限钳制同段同规
    settings.theme = clamp_theme(settings.theme);
    // 热键规范化（PL015 白名单⑦）：用户手改 config.json 非法热键静默回默认，
    // 不崩常驻应用（与 max_bubbles 越界钳制同款纪律）
    if crate::hotkey::parse(&settings.bubble_hotkey).is_err() {
        crate::diag::warn_diag(&format!(
            "config.json 气泡热键非法（{}），回默认 {DEFAULT_BUBBLE_HOTKEY}",
            settings.bubble_hotkey
        ));
        settings.bubble_hotkey = default_bubble_hotkey();
    }
    Ok(Some(settings))
}

/// 保存窗口设置（原子写：同目录 .tmp 写入 + rename 替换；rename 失败清理临时文件后上抛）
pub fn save(path: &Path, settings: &WindowSettings) -> Result<(), SettingsError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(settings)?)?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        if let Err(cleanup) = std::fs::remove_file(&tmp) {
            crate::diag::warn_diag(&format!("设置临时文件清理失败：{cleanup}"));
        }
        return Err(SettingsError::Io(err));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "capsule-todo-settings-{}-{name}",
            std::process::id()
        ))
    }

    #[test]
    fn load_missing_file_returns_none() {
        let path = temp_path("missing.json");
        let _ = std::fs::remove_file(&path);
        assert!(matches!(load(&path), Ok(None)));
    }

    #[test]
    fn default_position_is_sentinel_not_origin() {
        // FIX006.3：哨兵 = 屏幕坐标不可达值——position_on_monitor 必判 false 走
        // default_position 默认位（原 0,0 恰在主屏内被误判有效 = 首启贴左上角）
        assert_eq!(WindowSettings::default().x, i32::MIN);
        assert_eq!(WindowSettings::default().y, i32::MIN);
    }

    #[test]
    fn load_missing_xy_fields_fills_sentinel() {
        // FIX007.1：config 存在但手删 x/y 字段——字段级 serde default 必须同样回
        // 哨兵（原 #[serde(default)] 回 0 = 左上角第二路径复活）
        let path = temp_path("missing-xy.json");
        std::fs::write(&path, r#"{"max_bubbles": 8}"#).expect("写测试配置失败");
        let loaded = load(&path).expect("读取必须成功").expect("配置存在非 None");
        assert_eq!(loaded.x, i32::MIN);
        assert_eq!(loaded.y, i32::MIN);
        assert_eq!(loaded.max_bubbles, 8);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn save_load_roundtrip() {
        let path = temp_path("roundtrip.json");
        save(
            &path,
            &WindowSettings {
                x: 120,
                y: -40,
                max_bubbles: 5,
                bubble_hotkey: DEFAULT_BUBBLE_HOTKEY.to_string(),
                always_on_top: true,
                snap_to_edge: true,
                theme: 2,
                language: "en-US".to_string(),
            },
        )
        .expect("保存必须成功");
        let loaded = load(&path).expect("读取必须成功").expect("文件必须存在");
        assert_eq!(loaded.x, 120);
        assert_eq!(loaded.y, -40);
        assert_eq!(loaded.max_bubbles, 5);
        assert_eq!(loaded.theme, 2, "主题三态落盘回读一致");
        assert_eq!(loaded.language, "en-US", "语言模式落盘回读一致");
        std::fs::remove_file(&path).expect("清理必须成功");
    }

    #[test]
    fn missing_language_defaults_to_system() {
        let path = temp_path("missing-language.json");
        std::fs::write(&path, r#"{"max_bubbles": 5}"#).expect("写测试配置失败");
        let loaded = load(&path).expect("读取必须成功").expect("配置存在非 None");
        assert_eq!(loaded.language, "system");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn invalid_language_is_strict_error() {
        let path = temp_path("invalid-language.json");
        std::fs::write(&path, r#"{"language":"fr-FR"}"#).expect("写测试配置失败");
        assert!(matches!(
            load(&path),
            Err(SettingsError::InvalidLanguage { got }) if got == "fr-FR"
        ));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn corrupted_json_is_strict_error() {
        let path = temp_path("corrupt.json");
        std::fs::write(&path, "{not json").expect("写入必须成功");
        assert!(matches!(load(&path), Err(SettingsError::Json(_))));
        std::fs::remove_file(&path).expect("清理必须成功");
    }

    #[test]
    fn save_creates_parent_dirs() {
        let root =
            std::env::temp_dir().join(format!("capsule-todo-settings-dir-{}", std::process::id()));
        let path = root.join("configs").join("config.json");
        save(
            &path,
            &WindowSettings {
                x: 1,
                y: 2,
                max_bubbles: 5,
                bubble_hotkey: DEFAULT_BUBBLE_HOTKEY.to_string(),
                always_on_top: true,
                snap_to_edge: true,
                theme: 0,
                language: "system".to_string(),
            },
        )
        .expect("保存必须成功（父目录自建）");
        assert!(path.exists());
        std::fs::remove_dir_all(&root).expect("清理必须成功");
    }

    #[test]
    fn missing_max_bubbles_field_backfills_default() {
        // PL014.2：旧 config.json 缺 max_bubbles 字段 → serde default 回填 5，不崩
        let path = temp_path("legacy-no-max.json");
        std::fs::write(&path, r#"{"x": 10, "y": 20}"#).expect("写入必须成功");
        let loaded = load(&path).expect("读取必须成功").expect("文件必须存在");
        assert_eq!(loaded.max_bubbles, DEFAULT_MAX_BUBBLES);
        assert_eq!(loaded.x, 10);
        std::fs::remove_file(&path).expect("清理必须成功");
    }

    #[test]
    fn default_impl_uses_five() {
        assert_eq!(WindowSettings::default().max_bubbles, DEFAULT_MAX_BUBBLES);
    }

    #[test]
    fn clamp_max_bubbles_bounds() {
        // FIX003.8：共享钳制单一来源（1~20），读写两路径同规
        assert_eq!(clamp_max_bubbles(0), 1);
        assert_eq!(clamp_max_bubbles(1), 1);
        assert_eq!(clamp_max_bubbles(20), 20);
        assert_eq!(clamp_max_bubbles(99), 20);
    }

    #[test]
    fn out_of_range_config_field_clamps_on_load() {
        // FIX003.8 读路径闭环（FIX004.17 收敛单点）：手改 config.json max_bubbles:0
        // → load 内钳 1，载入即合法（调用方无需再钳）
        let path = temp_path("oob-max.json");
        std::fs::write(&path, r#"{"x": 3, "y": 4, "max_bubbles": 0}"#).expect("写入必须成功");
        let loaded = load(&path).expect("读取必须成功").expect("文件必须存在");
        assert_eq!(loaded.max_bubbles, 1);
        std::fs::remove_file(&path).expect("清理必须成功");
    }

    #[test]
    fn bubble_hotkey_missing_field_backfills_default() {
        // PL015.2：旧 config.json 缺 bubble_hotkey 字段 → serde default 回填 Ctrl+Alt+C
        let path = temp_path("hotkey-missing.json");
        std::fs::write(&path, r#"{"x": 1, "y": 2, "max_bubbles": 5}"#).expect("写入必须成功");
        let loaded = load(&path).expect("读取必须成功").expect("文件必须存在");
        assert_eq!(loaded.bubble_hotkey, DEFAULT_BUBBLE_HOTKEY);
        std::fs::remove_file(&path).expect("清理必须成功");
    }

    #[test]
    fn bubble_hotkey_valid_value_preserved() {
        // PL015.2：合法自定义热键原样保留
        let path = temp_path("hotkey-valid.json");
        std::fs::write(&path, r#"{"bubble_hotkey": "Ctrl+Shift+9"}"#).expect("写入必须成功");
        let loaded = load(&path).expect("读取必须成功").expect("文件必须存在");
        assert_eq!(loaded.bubble_hotkey, "Ctrl+Shift+9");
        std::fs::remove_file(&path).expect("清理必须成功");
    }

    #[test]
    fn bubble_hotkey_invalid_falls_back_to_default() {
        // PL015.2 白名单⑦：手改非法热键 → 加载点静默回默认，不崩不报错
        let path = temp_path("hotkey-invalid.json");
        std::fs::write(&path, r#"{"bubble_hotkey": "Space+鼠标中键"}"#).expect("写入必须成功");
        let loaded = load(&path).expect("读取必须成功").expect("文件必须存在");
        assert_eq!(loaded.bubble_hotkey, DEFAULT_BUBBLE_HOTKEY);
        std::fs::remove_file(&path).expect("清理必须成功");
    }

    #[test]
    fn window_prefs_missing_fields_backfill_defaults() {
        // PL017.1：旧 config.json 缺 always_on_top/snap_to_edge → serde default 回填
        // （V0.2.0.0 用户定案首启默认关，回填值随缺省语义同步）
        let path = temp_path("prefs-missing.json");
        std::fs::write(&path, r#"{"x": 1, "y": 2}"#).expect("写入必须成功");
        let loaded = load(&path).expect("读取必须成功").expect("文件必须存在");
        assert!(!loaded.always_on_top, "置顶缺字段回填 false");
        assert!(!loaded.snap_to_edge, "吸附缺字段回填 false");
        std::fs::remove_file(&path).expect("清理必须成功");
    }

    #[test]
    fn window_prefs_explicit_false_preserved() {
        // PL017.1：显式 false 原样保留（用户关掉的开关不得被回填翻转）
        let path = temp_path("prefs-off.json");
        std::fs::write(&path, r#"{"always_on_top": false, "snap_to_edge": false}"#)
            .expect("写入必须成功");
        let loaded = load(&path).expect("读取必须成功").expect("文件必须存在");
        assert!(!loaded.always_on_top);
        assert!(!loaded.snap_to_edge);
        std::fs::remove_file(&path).expect("清理必须成功");
    }

    #[test]
    fn clamp_theme_bounds() {
        // FIX013.2：主题三态钳制单一来源（0/1/2 合法保留，越界收敛 0 = 跟随）
        assert_eq!(clamp_theme(0), 0);
        assert_eq!(clamp_theme(1), 1);
        assert_eq!(clamp_theme(2), 2);
        assert_eq!(clamp_theme(3), 0);
        assert_eq!(clamp_theme(255), 0);
    }

    #[test]
    fn theme_missing_field_backfills_follow() {
        // FIX013.2：旧 config.json 缺 theme 字段 → serde default 回填 0 = 跟随系统
        let path = temp_path("theme-missing.json");
        std::fs::write(&path, r#"{"x": 1, "y": 2}"#).expect("写入必须成功");
        let loaded = load(&path).expect("读取必须成功").expect("文件必须存在");
        assert_eq!(loaded.theme, 0, "缺字段回填跟随");
        std::fs::remove_file(&path).expect("清理必须成功");
    }

    #[test]
    fn theme_out_of_range_clamps_on_load() {
        // FIX013.2 白名单⑤扩围：手改 theme:9 → 加载点钳 0（跟随），载入即合法
        let path = temp_path("theme-oob.json");
        std::fs::write(&path, r#"{"x": 1, "y": 2, "theme": 9}"#).expect("写入必须成功");
        let loaded = load(&path).expect("读取必须成功").expect("文件必须存在");
        assert_eq!(loaded.theme, 0);
        std::fs::remove_file(&path).expect("清理必须成功");
    }

    #[test]
    fn theme_overflow_u8_is_strict_error() {
        // FIX013.2 主线边界锁定：theme:300 不可解析为 u8（serde invalid value）→
        // 严格报错不钳制——白名单⑤只覆盖"可解析为 u8 的越界整数"（0~255 且 >2），
        // 与 max_bubbles u32（300 可解析 → 钳 20）的容错面有意不同
        let path = temp_path("theme-overflow.json");
        std::fs::write(&path, r#"{"x": 1, "y": 2, "theme": 300}"#).expect("写入必须成功");
        assert!(matches!(load(&path), Err(SettingsError::Json(_))));
        std::fs::remove_file(&path).expect("清理必须成功");
    }
}
