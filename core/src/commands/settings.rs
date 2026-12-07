//! 设置命令（PL014.2 气泡上限 + PL015 气泡热键 + PL017 窗口偏好）：读取与持久化
//!（config.json 与窗口位置共存）。上限钳制 1~MAX_BUBBLES_LIMIT 与 design stepper
//! 同规；热键 parse 校验 + 注册失败回滚；核心抽自由函数直测。

use tauri::{Emitter, Manager, State};

use super::{AppContext, CommandError};
use crate::settings::{clamp_max_bubbles, clamp_theme, MAX_BUBBLES_LIMIT};

/// 读取气泡提醒上限
#[tauri::command]
pub fn settings_get_max_bubbles(ctx: State<'_, AppContext>) -> Result<u32, CommandError> {
    settings_get_max_bubbles_core(&ctx)
}

/// 配置路径解析收敛（FIX007.11）：四写命令共用同一两行习语，单点化后策略变更
///（如错误消息加语境）只改此处
fn settings_path_or_err() -> Result<std::path::PathBuf, CommandError> {
    crate::paths::settings_path().map_err(|err| CommandError::Settings(err.to_string()))
}

/// 读取气泡提醒上限的最大合法值（FIX005.25 单一来源出口：设置板步进禁用态与
/// mock 钳制经此拉取，替代三处硬编码——上限调整只改 settings::MAX_BUBBLES_LIMIT。
/// FIX006.12 返回值 Result 化对齐同文件约定；当前无失败路径，Ok 直返）
#[tauri::command]
pub fn settings_get_bubble_max_limit() -> Result<u32, CommandError> {
    Ok(MAX_BUBBLES_LIMIT)
}

/// 读取界面语言模式（PL029）：返回 `system` / `zh-CN` / `en-US` 原始模式，
/// 不是解析后的 tag；解析由 `effective_language` / 前端负责。
#[tauri::command]
pub fn settings_get_language(ctx: State<'_, AppContext>) -> Result<String, CommandError> {
    settings_get_language_core(&ctx)
}

/// settings_get_language 核心实现：读运行时设置副本
pub fn settings_get_language_core(ctx: &AppContext) -> Result<String, CommandError> {
    Ok(ctx.lock_settings()?.language.clone())
}

/// 语言变化纯判据（PL029）：只有模式变化才广播，便于单测。
pub fn language_changed(old: &str, new: &str) -> bool {
    old != new
}

/// 写入界面语言模式（PL029）：校验三值 → 副本落盘成功 → 回写运行时 →
/// 仅变化时广播 `language-changed`（载荷 = 解析后的 BCP-47 tag）。
#[tauri::command]
pub fn settings_set_language(
    mode: String,
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
) -> Result<(), CommandError> {
    let path = settings_path_or_err()?;
    let changed = settings_set_language_core(&mode, &path, &ctx)?;
    if changed {
        emit_language_changed(&app, &ctx);
    }
    Ok(())
}

/// settings_set_language 核心实现（PL029）：非法模式严格拒绝，合法值副本落盘
/// 成功后才回写；返回是否发生模式变化。
pub fn settings_set_language_core(
    mode: &str,
    path: &std::path::Path,
    ctx: &AppContext,
) -> Result<bool, CommandError> {
    if !crate::settings::is_valid_language(mode) {
        return Err(CommandError::InvalidLanguage(format!(
            "界面语言非法：{mode}（应为 system / zh-CN / en-US）"
        )));
    }
    let mut settings = ctx.lock_settings()?;
    let changed = language_changed(&settings.language, mode);
    let mut next = settings.clone();
    next.language = mode.to_string();
    crate::settings::save(path, &next).map_err(CommandError::from)?;
    *settings = next;
    Ok(changed)
}

/// 解析界面语言（PL029）：`system` 走系统解析，显式值原样返回；非法严格报错。
#[tauri::command]
pub fn effective_language(mode: String) -> Result<String, CommandError> {
    if crate::settings::is_valid_language(&mode) {
        Ok(crate::locale::resolve(&mode).as_tag().to_string())
    } else {
        Err(CommandError::InvalidLanguage(format!(
            "界面语言非法：{mode}（应为 system / zh-CN / en-US）"
        )))
    }
}

/// 广播界面语言（PL029）：载荷 = 已解析的 BCP-47 tag；锁中毒只落日志跳过。
pub(crate) fn emit_language_changed(app: &tauri::AppHandle, ctx: &AppContext) {
    let tag = match ctx.lock_settings() {
        Ok(settings) => crate::locale::resolve(&settings.language).as_tag(),
        Err(err) => {
            crate::diag::warn_diag(&format!("language-changed 读取失败（跳过广播）：{err:?}"));
            return;
        }
    };
    if let Err(err) = app.emit("language-changed", tag) {
        crate::diag::warn_diag(&format!("language-changed 广播失败：{err}"));
    }
}

/// settings_get_max_bubbles 核心实现：读运行时设置副本
pub fn settings_get_max_bubbles_core(ctx: &AppContext) -> Result<u32, CommandError> {
    let settings = ctx.lock_settings()?;
    Ok(settings.max_bubbles)
}

/// 写入气泡提醒上限（范围 1~MAX_BUBBLES_LIMIT 钳制，越界值静默收敛到边界——与
/// stepper 前端钳制同规）
#[tauri::command]
pub fn settings_set_max_bubbles(
    value: u32,
    ctx: State<'_, AppContext>,
) -> Result<(), CommandError> {
    let path = settings_path_or_err()?;
    settings_set_max_bubbles_core(value, &path, &ctx)
}

/// settings_set_max_bubbles 核心实现：钳制 + 更新运行时设置 + 原子落盘 config.json。
/// 落盘持 settings 锁（低频小写入）；锁序 storage → settings 单向，此处无反向。
/// path 由调用方注入（生产 = config.json 真实路径，测试 = 临时路径，禁触真实用户数据）
pub fn settings_set_max_bubbles_core(
    value: u32,
    path: &std::path::Path,
    ctx: &AppContext,
) -> Result<(), CommandError> {
    let clamped = clamp_max_bubbles(value);
    let mut settings = ctx.lock_settings()?;
    // FIX014.23：先在副本上改，save 成功后才回写 ctx，防内存/磁盘分叉。
    let mut next = settings.clone();
    next.max_bubbles = clamped;
    crate::settings::save(path, &next).map_err(CommandError::from)?;
    *settings = next;
    Ok(())
}

/// 读取气泡捕获热键（PL015）
#[tauri::command]
pub fn settings_get_bubble_hotkey(ctx: State<'_, AppContext>) -> Result<String, CommandError> {
    settings_get_bubble_hotkey_core(&ctx)
}

/// settings_get_bubble_hotkey 核心实现：读运行时设置副本
pub fn settings_get_bubble_hotkey_core(ctx: &AppContext) -> Result<String, CommandError> {
    let settings = ctx.lock_settings()?;
    Ok(settings.bubble_hotkey.clone())
}

/// 按当前落库组合重新注册热键（FIX015.26）：parse/save 等早退路径恢复录制前热键。
fn resume_current_hotkey(ctx: &AppContext) -> Result<(), CommandError> {
    let combo = settings_get_bubble_hotkey_core(ctx)?;
    let parsed = crate::hotkey::parse(&combo)?;
    #[cfg(target_os = "windows")]
    crate::hotkey::reregister(parsed).map_err(CommandError::Hotkey)?;
    #[cfg(not(target_os = "windows"))]
    let _ = parsed;
    Ok(())
}

/// 写入气泡捕获热键（PL015）：parse 校验非法拒 → 落库 → 重注册全局热键；
/// 重注册失败（热键被占等）回滚落库旧热键并上抛——前端红字提示旧值已恢复。
/// FIX015.26：path / parse / save 早退也必须恢复录制前热键，否则 suspend 后热键死。
#[tauri::command]
pub fn settings_set_bubble_hotkey(
    combo: String,
    ctx: State<'_, AppContext>,
) -> Result<String, CommandError> {
    // FIX016.21：old 仅 Windows 回滚路径使用；非 Windows 不生成未使用变量。
    #[cfg(target_os = "windows")]
    let old = settings_get_bubble_hotkey_core(&ctx)?;
    let path = match settings_path_or_err() {
        Ok(path) => path,
        Err(err) => {
            if let Err(resume_err) = resume_current_hotkey(&ctx) {
                crate::diag::warn_diag(&format!("热键设置早退恢复失败：{resume_err}"));
            }
            return Err(err);
        }
    };
    let normalized = match settings_set_bubble_hotkey_core(&combo, &path, &ctx) {
        Ok(normalized) => normalized,
        Err(err) => {
            if let Err(resume_err) = resume_current_hotkey(&ctx) {
                crate::diag::warn_diag(&format!("热键设置早退恢复失败：{resume_err}"));
            }
            return Err(err);
        }
    };
    #[cfg(target_os = "windows")]
    let normalized_display = crate::hotkey::to_display(&normalized);
    #[cfg(target_os = "windows")]
    if let Err(err) = crate::hotkey::reregister(normalized) {
        // FIX010.6：回滚写前复核当前落库值仍为本轮——reregister 失败若因并发后
        // 发轮接管（代际失配致本线线程自灭），无条件回滚会覆盖后发轮已落库的新值
        // （UI 显新值磁盘为旧值的分叉）；接管则放弃回滚，锁再失败同样保守放弃
        let taken_over = ctx
            .lock_settings()
            .map(|s| s.bubble_hotkey != normalized_display)
            .unwrap_or(true);
        if taken_over {
            crate::diag::warn_diag(&format!(
                "热键设置已被并发请求接管，放弃回滚落库（err：{err}）"
            ));
            return Err(CommandError::Hotkey(format!("热键注册失败：{err}")));
        }
        // 回滚：恢复旧热键落库 + 重注册（FIX005.16 去 expect：parse 失败属异常态，
        // 落日志跳过重注册——热键是"失败不阻断"容错域，禁业务 panic）
        if let Err(rollback_err) = settings_set_bubble_hotkey_core(&old, &path, &ctx) {
            crate::diag::warn_diag(&format!("热键回滚落库失败：{rollback_err}"));
        }
        match crate::hotkey::parse(&old) {
            Ok(rollback) => {
                if let Err(re_err) = crate::hotkey::reregister(rollback) {
                    crate::diag::warn_diag(&format!("旧热键重注册失败：{re_err}"));
                }
            }
            Err(parse_err) => {
                crate::diag::warn_diag(&format!(
                    "旧热键解析失败（跳过重注册，异常态）：{parse_err}"
                ));
            }
        }
        return Err(CommandError::Hotkey(format!(
            "热键注册失败（已回退 {old}）：{err}"
        )));
    }
    Ok(crate::hotkey::to_display(&normalized))
}

/// 设置录制期间挂起气泡热键（只注销全局线程，不落库）；取消/超时由 resume 恢复。
#[tauri::command]
pub fn settings_suspend_bubble_hotkey() -> Result<(), CommandError> {
    crate::hotkey::suspend().map_err(CommandError::Hotkey)
}

/// 恢复当前气泡热键（录制取消/超时；保存成功由 settings_set_bubble_hotkey 接管）。
#[tauri::command]
pub fn settings_resume_bubble_hotkey(ctx: State<'_, AppContext>) -> Result<(), CommandError> {
    // FIX015.26：后端成功恢复后，前端 catch 的兜底调用直接 no-op，避免重复 stop/start。
    if !crate::hotkey::is_suspended() {
        return Ok(());
    }
    resume_current_hotkey(&ctx)
}

/// settings_set_bubble_hotkey 核心实现：parse 校验 + 规范化落库（不含重注册，
/// 命令壳负责；直测 = 临时路径内存库，禁触真实用户数据）
pub fn settings_set_bubble_hotkey_core(
    combo: &str,
    path: &std::path::Path,
    ctx: &AppContext,
) -> Result<crate::hotkey::HotkeyCombo, CommandError> {
    let normalized = crate::hotkey::parse(combo)?;
    let mut settings = ctx.lock_settings()?;
    // FIX014.23：副本保存成功后再回写；外层重注册失败仍走既有回滚。
    let mut next = settings.clone();
    next.bubble_hotkey = crate::hotkey::to_display(&normalized);
    crate::settings::save(path, &next).map_err(CommandError::from)?;
    *settings = next;
    Ok(normalized)
}

/// 读取窗口置顶开关（PL017）
#[tauri::command]
pub fn settings_get_always_on_top(ctx: State<'_, AppContext>) -> Result<bool, CommandError> {
    settings_get_always_on_top_core(&ctx)
}

/// settings_get_always_on_top 核心实现：读运行时设置副本
pub fn settings_get_always_on_top_core(ctx: &AppContext) -> Result<bool, CommandError> {
    Ok(ctx.lock_settings()?.always_on_top)
}

/// 写入窗口置顶开关（PL017；FIX005.6 调序）：主窗 set_always_on_top **成功后**才
/// 落库与广播——窗口操作失败路径不动 ctx/磁盘（消除"配置已开、窗口实际未置顶"
/// 的状态分叉，全屏让位线程读 ctx 不再基于错值行动）
#[tauri::command]
pub fn settings_set_always_on_top(
    on: bool,
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
) -> Result<(), CommandError> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| CommandError::Window("主窗口不存在".to_string()))?;
    window
        .set_always_on_top(on)
        .map_err(|err| CommandError::Window(format!("置顶切换失败：{err}")))?;
    let path = settings_path_or_err()?;
    settings_set_always_on_top_core(on, &path, &ctx)?;
    emit_prefs_changed(&app, &ctx);
    Ok(())
}

/// settings_set_always_on_top 核心实现：更新运行时设置 + 原子落盘（窗口操作在
/// 壳层；直测 = 临时路径内存库，禁触真实用户数据）
pub fn settings_set_always_on_top_core(
    on: bool,
    path: &std::path::Path,
    ctx: &AppContext,
) -> Result<(), CommandError> {
    let mut settings = ctx.lock_settings()?;
    // FIX014.23：保存失败不得留下“运行时已开、磁盘未开”的分叉。
    let mut next = settings.clone();
    next.always_on_top = on;
    crate::settings::save(path, &next).map_err(CommandError::from)?;
    *settings = next;
    Ok(())
}

/// 读取贴边吸附开关（PL017）
#[tauri::command]
pub fn settings_get_snap_to_edge(ctx: State<'_, AppContext>) -> Result<bool, CommandError> {
    settings_get_snap_to_edge_core(&ctx)
}

/// settings_get_snap_to_edge 核心实现：读运行时设置副本
pub fn settings_get_snap_to_edge_core(ctx: &AppContext) -> Result<bool, CommandError> {
    Ok(ctx.lock_settings()?.snap_to_edge)
}

/// 写入贴边吸附开关（PL017）：落库即生效（吸附在 Moved 事件层每轮读运行时设置，
/// 无窗口操作）→ 广播 prefs-changed（托盘菜单勾选态同步，PL018.3）
#[tauri::command]
pub fn settings_set_snap_to_edge(
    on: bool,
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
) -> Result<(), CommandError> {
    let path = settings_path_or_err()?;
    settings_set_snap_to_edge_core(on, &path, &ctx)?;
    emit_prefs_changed(&app, &ctx);
    Ok(())
}

/// 窗口偏好广播载荷（FIX005.9 单一来源）：prefs-changed 的 serde 结构，替代
/// 裸 json! 拼键——键名漂移从此编译期可查，两端共享此定义
#[derive(Clone, serde::Serialize)]
pub(crate) struct PrefsSnapshot {
    /// 窗口置顶开关
    pub always_on_top: bool,
    /// 贴边吸附开关
    pub snap_to_edge: bool,
    /// 主题三态（FIX013.2：0=跟随系统/1=浅色/2=暗色）
    pub theme: u8,
}

/// 全量广播窗口偏好（PL018.3；FIX005.9 提 pub(crate) 供 tray.rs 单源复用）：
/// 设置板/托盘菜单切换后各入口同步勾选态与回显。单锁取快照（消除 tray.rs 旧
/// 实现两次取锁的半新半旧窗口）
pub(crate) fn emit_prefs_changed(app: &tauri::AppHandle, ctx: &AppContext) {
    let snapshot = match ctx.lock_settings() {
        Ok(s) => PrefsSnapshot {
            always_on_top: s.always_on_top,
            snap_to_edge: s.snap_to_edge,
            theme: s.theme,
        },
        Err(err) => {
            crate::diag::warn_diag(&format!("prefs-changed 读取失败（跳过广播）：{err:?}"));
            return;
        }
    };
    if let Err(err) = app.emit("prefs-changed", snapshot) {
        crate::diag::warn_diag(&format!("prefs-changed 广播失败：{err}"));
    }
}

/// settings_set_snap_to_edge 核心实现：更新运行时设置 + 原子落盘
pub fn settings_set_snap_to_edge_core(
    on: bool,
    path: &std::path::Path,
    ctx: &AppContext,
) -> Result<(), CommandError> {
    let mut settings = ctx.lock_settings()?;
    // FIX014.23：副本保存成功后才回写。
    let mut next = settings.clone();
    next.snap_to_edge = on;
    crate::settings::save(path, &next).map_err(CommandError::from)?;
    *settings = next;
    Ok(())
}

/// 读取主题三态（FIX013.2：0=跟随系统/1=浅色/2=暗色）
#[tauri::command]
pub fn settings_get_theme(ctx: State<'_, AppContext>) -> Result<u8, CommandError> {
    Ok(ctx.lock_settings()?.theme)
}

/// 写入主题三态（FIX013.2）：钳制后落库 → 按应用主题重声明 DWM 深色档 →
/// 广播 prefs-changed（设置板回显与未来消费端同步，照 set_snap_to_edge 形态）
#[tauri::command]
pub fn settings_set_theme(
    theme: u8,
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
) -> Result<(), CommandError> {
    let path = settings_path_or_err()?;
    settings_set_theme_core(theme, &path, &ctx)?;
    // FIX014.24：主题写入后立即按应用主题重声明 DWM 深色档；否则系统浅色 +
    // 手动暗色会继续沿用启动时的浅色背板。
    if let Some(window) = app.get_webview_window("main") {
        let theme = match ctx.lock_settings() {
            Ok(settings) => settings.theme,
            Err(err) => {
                crate::diag::warn_diag(&format!("主题 DWM 读取设置锁失败（回跟随系统）：{err:?}"));
                0
            }
        };
        let system_dark = window
            .theme()
            .map(|t| t == tauri::Theme::Dark)
            .unwrap_or(true);
        crate::glass_backdrop::apply_frame_style(
            &window,
            crate::glass_backdrop::is_dark(theme, system_dark),
        );
    }
    emit_prefs_changed(&app, &ctx);
    Ok(())
}

/// settings_set_theme 核心实现：钳制 + 更新运行时设置 + 原子落盘（直测 = 临时
/// 路径，禁触真实用户数据）
pub fn settings_set_theme_core(
    theme: u8,
    path: &std::path::Path,
    ctx: &AppContext,
) -> Result<(), CommandError> {
    let clamped = clamp_theme(theme);
    let mut settings = ctx.lock_settings()?;
    // FIX014.23：副本保存成功后才回写。
    let mut next = settings.clone();
    next.theme = clamped;
    crate::settings::save(path, &next).map_err(CommandError::from)?;
    *settings = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::settings::DEFAULT_MAX_BUBBLES;
    use crate::storage::Storage;

    /// 测试上下文：内存库 + 默认设置
    fn test_context() -> AppContext {
        AppContext {
            storage: Mutex::new(Storage::open_in_memory().expect("内存库必须可开")),
            settings: Mutex::new(crate::settings::WindowSettings::default()),
        }
    }

    #[test]
    fn language_defaults_to_system_and_set_persists() {
        let ctx = test_context();
        assert_eq!(
            settings_get_language_core(&ctx).expect("读必须成功"),
            "system"
        );
        let tmp = std::env::temp_dir().join(format!(
            "capsule-settings-language-{}.json",
            std::process::id()
        ));
        let changed = settings_set_language_core("en-US", &tmp, &ctx).expect("写必须成功");
        assert!(changed);
        assert!(!settings_set_language_core("en-US", &tmp, &ctx).expect("重复写必须成功"));
        assert_eq!(ctx.lock_settings().expect("锁").language, "en-US");
        let loaded = crate::settings::load(&tmp)
            .expect("读取必须成功")
            .expect("文件必须存在");
        assert_eq!(loaded.language, "en-US");
        std::fs::remove_file(&tmp).expect("清理必须成功");
    }

    #[test]
    fn language_invalid_is_rejected() {
        let ctx = test_context();
        let tmp = std::env::temp_dir().join(format!(
            "capsule-settings-language-bad-{}.json",
            std::process::id()
        ));
        let err = settings_set_language_core("fr-FR", &tmp, &ctx).expect_err("非法语言必须拒绝");
        assert!(matches!(err, CommandError::InvalidLanguage(_)));
        assert_eq!(ctx.lock_settings().expect("锁").language, "system");
        assert!(!tmp.exists());
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn effective_language_resolves_and_rejects() {
        assert_eq!(effective_language("zh-CN".into()).expect("zh"), "zh-CN");
        assert_eq!(effective_language("en-US".into()).expect("en"), "en-US");
        assert!(matches!(
            effective_language("fr-FR".into()),
            Err(CommandError::InvalidLanguage(_))
        ));
        assert!(matches!(
            effective_language("system".into())
                .expect("system")
                .as_str(),
            "zh-CN" | "en-US"
        ));
    }

    #[test]
    fn language_changed_compares_modes() {
        assert!(!language_changed("system", "system"));
        assert!(language_changed("system", "en-US"));
    }

    #[test]
    fn save_failure_keeps_runtime_settings_unchanged() {
        // FIX014.23：磁盘写失败时 ctx 必须保持旧值。
        let ctx = test_context();
        let root =
            std::env::temp_dir().join(format!("capsule-settings-bad-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("临时目录必须可建");
        let blocker = root.join("blocker");
        std::fs::write(&blocker, b"file").expect("占位文件必须可写");
        let bad_path = blocker.join("config.json");
        let before = ctx.lock_settings().expect("锁").max_bubbles;
        let err = settings_set_max_bubbles_core(8, &bad_path, &ctx)
            .expect_err("父路径是文件时保存必须失败");
        assert!(matches!(err, CommandError::Settings(_)));
        assert_eq!(
            ctx.lock_settings().expect("锁").max_bubbles,
            before,
            "保存失败后运行时设置不得改变"
        );
        let _ = std::fs::remove_file(&blocker);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn get_returns_default_and_set_persists_in_context() {
        let tmp =
            std::env::temp_dir().join(format!("capsule-settings-cmd-{}.json", std::process::id()));
        let ctx = test_context();
        assert_eq!(
            settings_get_max_bubbles_core(&ctx).expect("读必须成功"),
            DEFAULT_MAX_BUBBLES
        );
        settings_set_max_bubbles_core(8, &tmp, &ctx).expect("写必须成功");
        assert_eq!(settings_get_max_bubbles_core(&ctx).expect("读必须成功"), 8);
        std::fs::remove_file(&tmp).expect("清理必须成功");
    }

    #[test]
    fn set_clamps_out_of_range() {
        let ctx = test_context();
        let tmp = std::env::temp_dir().join(format!(
            "capsule-settings-clamp-{}.json",
            std::process::id()
        ));
        settings_set_max_bubbles_core(0, &tmp, &ctx).expect("越下界钳到 1");
        assert_eq!(ctx.lock_settings().expect("锁").max_bubbles, 1);
        settings_set_max_bubbles_core(99, &tmp, &ctx).expect("越上界钳到 20");
        assert_eq!(ctx.lock_settings().expect("锁").max_bubbles, 20);
        std::fs::remove_file(&tmp).expect("清理必须成功");
    }

    #[test]
    fn set_persists_to_disk() {
        // 落盘路径注入临时目录：写后重读文件确认持久化（禁触真实用户数据）
        let tmp =
            std::env::temp_dir().join(format!("capsule-settings-disk-{}.json", std::process::id()));
        let ctx = test_context();
        settings_set_max_bubbles_core(12, &tmp, &ctx).expect("写必须成功");
        let loaded = crate::settings::load(&tmp)
            .expect("读取必须成功")
            .expect("文件必须存在");
        assert_eq!(loaded.max_bubbles, 12);
        std::fs::remove_file(&tmp).expect("清理必须成功");
    }

    #[test]
    fn hotkey_set_normalizes_and_persists() {
        // PL015.3：热键 set 落库规范化显示串（不含重注册——壳层职责）
        let tmp =
            std::env::temp_dir().join(format!("capsule-hotkey-set-{}.json", std::process::id()));
        let ctx = test_context();
        let normalized =
            settings_set_bubble_hotkey_core("alt+ctrl+c", &tmp, &ctx).expect("合法组合必须成功");
        let settings = ctx.lock_settings().expect("锁必须成功");
        assert_eq!(settings.bubble_hotkey, "Ctrl+Alt+C", "落库规范化串");
        assert_eq!(normalized.vk, b'C' as u32);
        let loaded = crate::settings::load(&tmp)
            .expect("读取必须成功")
            .expect("文件必须存在");
        assert_eq!(loaded.bubble_hotkey, "Ctrl+Alt+C");
        std::fs::remove_file(&tmp).expect("清理必须成功");
    }

    #[test]
    fn hotkey_set_rejects_illegal_combo() {
        // PL015.3：非法组合 parse 拒绝（HotkeyError 上抛），落库不动
        let tmp =
            std::env::temp_dir().join(format!("capsule-hotkey-bad-{}.json", std::process::id()));
        let ctx = test_context();
        let err = settings_set_bubble_hotkey_core("Space", &tmp, &ctx).expect_err("未知键必须被拒");
        assert!(matches!(err, CommandError::Hotkey(_)));
        assert_eq!(
            ctx.lock_settings().expect("锁").bubble_hotkey,
            crate::settings::DEFAULT_BUBBLE_HOTKEY.to_string(),
            "落库不动"
        );
    }

    #[test]
    fn window_prefs_set_and_get_roundtrip() {
        // PL017.3：置顶/吸附开关 core 直测——set 落库 + get 回读一致（临时路径）
        let tmp =
            std::env::temp_dir().join(format!("capsule-prefs-cmd-{}.json", std::process::id()));
        let ctx = test_context();
        // V0.2.0.0 缺省改关：默认断言翻转，set 改写 true 验证开方向可写
        assert!(
            !settings_get_always_on_top_core(&ctx).expect("读必须成功"),
            "默认置顶关"
        );
        assert!(
            !settings_get_snap_to_edge_core(&ctx).expect("读必须成功"),
            "默认吸附关"
        );
        settings_set_always_on_top_core(true, &tmp, &ctx).expect("写必须成功");
        settings_set_snap_to_edge_core(true, &tmp, &ctx).expect("写必须成功");
        assert!(settings_get_always_on_top_core(&ctx).expect("读必须成功"));
        assert!(settings_get_snap_to_edge_core(&ctx).expect("读必须成功"));
        // 落盘重读确认持久化
        let loaded = crate::settings::load(&tmp)
            .expect("读取必须成功")
            .expect("文件必须存在");
        assert!(loaded.always_on_top && loaded.snap_to_edge);
        std::fs::remove_file(&tmp).expect("清理必须成功");
    }

    #[test]
    fn theme_set_get_roundtrip_and_clamp() {
        // FIX013.2：主题三态 core 直测——合法值落库回读一致，越界值写路径钳 0
        let tmp =
            std::env::temp_dir().join(format!("capsule-theme-cmd-{}.json", std::process::id()));
        let ctx = test_context();
        assert_eq!(ctx.lock_settings().expect("锁").theme, 0, "默认跟随系统");
        settings_set_theme_core(2, &tmp, &ctx).expect("写必须成功");
        assert_eq!(ctx.lock_settings().expect("锁").theme, 2, "暗色落库");
        settings_set_theme_core(99, &tmp, &ctx).expect("越界写钳制不报错");
        assert_eq!(ctx.lock_settings().expect("锁").theme, 0, "越界收敛跟随");
        // 落盘重读确认持久化
        let loaded = crate::settings::load(&tmp)
            .expect("读取必须成功")
            .expect("文件必须存在");
        assert_eq!(loaded.theme, 0);
        std::fs::remove_file(&tmp).expect("清理必须成功");
    }

    #[test]
    fn prefs_snapshot_serialization_contract() {
        // FIX013.2：prefs-changed 载荷键名契约锁定（FIX005.9 结构化替代裸 json!
        // 后首个字段级断言；新增偏好字段须同步补此断言防键名漂移，A004 Hotkey /
        // A006 Window 契约断言同款纪律）
        let json = serde_json::to_string(&PrefsSnapshot {
            always_on_top: false,
            snap_to_edge: true,
            theme: 2,
        })
        .expect("序列化必须成功");
        assert!(json.contains("\"always_on_top\":false"));
        assert!(json.contains("\"snap_to_edge\":true"));
        assert!(json.contains("\"theme\":2"));
    }
}
