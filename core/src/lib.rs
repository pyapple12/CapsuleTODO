//! 应用装配：桌面固定（置顶 + 全屏让位）、位置记忆与模块注册。
//! 玻璃材质（PATCH002.60 口径）：**板开 && 窗口聚焦时**挂 DWM SYSTEMBACKDROP
//! 亚克力，收板/失焦摘回纯透明（glass_backdrop.rs）；前端 30% 分态纱保留，
//! 聚焦/失焦发 window-focus 事件驱动纱态与交互。

pub mod block;
pub mod bubble;
pub mod capture;
pub mod clipboard_image;
pub mod commands;
#[cfg(all(feature = "dev-diag", debug_assertions))]
pub mod dev_diag;
pub mod diag;
pub mod fullscreen;
pub mod glass_backdrop;
pub mod hotkey;
pub mod html_paste;
pub mod image_fetch;
pub mod locale;
pub mod paths;
pub mod settings;
pub mod single_instance;
pub mod snap;
pub mod storage;
#[cfg(test)]
mod test_support;
pub mod todo;
pub mod tray;
pub mod util;
pub mod window_icon;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use tauri::{Emitter, Manager, PhysicalPosition, WebviewWindow, WindowEvent};

use commands::AppContext;
use settings::WindowSettings;
use storage::Storage;

// —— 贴边吸附状态机（PL017.4，A 案松手吸附）——
// 松手判定（用户实测三轮修正）：**左键状态为准，Moved 静默为辅**——鼠标悬停/
// 慢速拖动都会造成 Moved 静默超过 DRAG_QUIET_MS 阈值，仅凭静默会在拖动中误吸
// （"还没松手就吸走又回到手里"）；左键按住 = 必在拖动，绝不吸附。启动恢复的
// 单次程序性 Moved 左键未按 → 不置位 → 默认落位 40px 不被吸
/// 拖动静默阈值（FIX007.14 单源：置位判定与松手判定共用，两处必须同值否则
/// 吸附手感错乱）
const DRAG_QUIET_MS: u64 = 150;
static LAST_MOVED_MS: AtomicU64 = AtomicU64::new(0);
static DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);
static DRAG_SNAP_PENDING: AtomicBool = AtomicBool::new(false);
/// 菜单退出标志（FIX005.4 hide 语义）：tray_menu exit 动作置位后 CloseRequested 走
/// 真退销毁链；未置位的关窗（Alt+F4）= 保存位置后隐藏到托盘（PL018 定案对齐）
pub(crate) static EXITING: AtomicBool = AtomicBool::new(false);

/// 应用标识（PATCH002.64 单实例闸门命名空间用）：**必须与 `tauri.conf.json` 的
/// `identifier` 一致**——同一 identifier 的副本视为同一应用（改其一必改另一）。
const APP_IDENTIFIER: &str = "com.pyapple12.capsule-todo";

#[cfg(target_os = "windows")]
mod win_input {
    /// 鼠标左键是否按下（GetAsyncKeyState 高位 = 物理/合成按下中）
    pub fn left_down() -> bool {
        const VK_LBUTTON: i32 = 0x01;
        const PRESSED: u16 = 0x8000;
        unsafe { (GetAsyncKeyState(VK_LBUTTON) as u16) & PRESSED != 0 }
    }

    /// 鼠标右键是否按下（菜单窗点外收起判定与松手宽限共用）
    pub fn right_down() -> bool {
        const VK_RBUTTON: i32 = 0x02;
        const PRESSED: u16 = 0x8000;
        unsafe { (GetAsyncKeyState(VK_RBUTTON) as u16) & PRESSED != 0 }
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetAsyncKeyState(v_key: i32) -> i16;
    }
}

/// 非 Windows 空桩（PL026：调用点零 cfg）：无 Win32 键态查询，恒"未按下"
/// ——吸附状态机的"左键仍按住"判据退化为仅靠 Moved 静默（等价现状该行不编译进
/// 非 Windows 的行为）
#[cfg(not(target_os = "windows"))]
mod win_input {
    /// 鼠标左键是否按下（非 Windows 空桩：恒 false）
    pub fn left_down() -> bool {
        false
    }

    /// 鼠标右键是否按下（非 Windows 空桩：恒 false）
    #[allow(dead_code)]
    pub fn right_down() -> bool {
        false
    }
}

/// 贴边吸附判定与落位（PL017.4）：读开关（锁失败跳过——吸附是体验增强层，
/// 容错白名单已登记 FIX006.14）→ 取所在显示器 → snap_position 算修正位 → 与当前位不同
/// 才 set_position（幂等防环：吸附位仍在阈值内，不判等会 Moved→snap 死循环）。
/// 坐标基准 = **视觉（client）矩形**：Windows 无边框窗口带不可见 resize 边
/// （左右 ~8px、顶 0——用户截图像素实测右吸附落位 13px = 5+8），outer 矩形
/// 直接判定会视觉偏移；用 inner_position/inner_size 取视觉矩形参与判定，
/// 落位换算回 outer 坐标（偏移 = inner − outer 自动吸收缩放与隐形边）
fn snap_if_needed(window: &tauri::Window) {
    let snap_on = window
        .app_handle()
        .state::<AppContext>()
        .lock_settings()
        .map(|s| s.snap_to_edge)
        .unwrap_or_else(|err| {
            crate::diag::warn_diag(&format!("贴边吸附：设置锁读取失败，跳过吸附：{err:?}"));
            false
        });
    if !snap_on {
        return;
    }
    let Ok(monitor) = window.current_monitor() else {
        return;
    };
    let Some(monitor) = monitor else {
        return;
    };
    let Ok(outer) = window.outer_position() else {
        return;
    };
    let Ok(inner) = window.inner_position() else {
        return;
    };
    let Ok(vsize) = window.inner_size() else {
        return;
    };
    // FIX020.2：吸附基准必须是工作区（排除任务栏），整屏矩形会把窗口吸到任务栏后面。
    let work = monitor.work_area();
    let mp = work.position;
    let ms = work.size;
    let (sx, sy) = snap::snap_position(
        snap::RectI32 {
            x: inner.x,
            y: inner.y,
            w: vsize.width as i32,
            h: vsize.height as i32,
        },
        snap::RectI32 {
            x: mp.x,
            y: mp.y,
            w: ms.width as i32,
            h: ms.height as i32,
        },
    );
    // 视觉目标 → outer 目标（隐形边偏移 = inner − outer）
    let (tx, ty) = (sx - (inner.x - outer.x), sy - (inner.y - outer.y));
    if (tx, ty) != (outer.x, outer.y) {
        if let Err(err) = window.set_position(PhysicalPosition::new(tx, ty)) {
            crate::diag::warn_diag(&format!("贴边吸附落位失败：{err}"));
        }
    }
}

/// 默认落位边距（物理像素）：主屏工作区右上角向内缩进（V0.2.0.0 由右下改右上，用户定案）
const DEFAULT_MARGIN_PX: i32 = 40;

/// 默认落位纯函数（FIX021.3）：工作区右上内缩边距，返回窗口 **outer 左上角**。
/// `work` = 已排除任务栏的工作区；`outer_w` = 窗口外框宽（含无边框窗口的隐形 resize 边）。
/// 为什么用 outer：`set_position` 设的是外框坐标，用 inner 宽计算会固定偏掉隐形边宽度。
fn default_position_in(work: snap::RectI32, outer_w: i32) -> (i32, i32) {
    (
        work.x + work.w - outer_w - DEFAULT_MARGIN_PX,
        work.y + DEFAULT_MARGIN_PX,
    )
}

/// 默认落位：主屏**工作区**右上距边 40px（FIX021.3：排除任务栏，宽度用外框；
/// 旧实现用整屏矩形 + inner 宽算 outer 坐标 ⇒ 右侧任务栏会压窗、可视右边距少 8px）。
fn default_position(
    window: &WebviewWindow,
) -> Result<PhysicalPosition<i32>, Box<dyn std::error::Error>> {
    let monitor = window
        .primary_monitor()?
        .ok_or("无主显示器，无法计算默认落位")?;
    let work = monitor.work_area();
    // FIX006.16 尺寸单源：读窗口实际外框尺寸（conf 尺寸调整后落位偏移自动跟随）
    let outer = window.outer_size()?;
    let (x, y) = default_position_in(
        snap::RectI32 {
            x: work.position.x,
            y: work.position.y,
            w: work.size.width as i32,
            h: work.size.height as i32,
        },
        outer.width as i32,
    );
    Ok(PhysicalPosition::new(x, y))
}

/// 保存的位置是否落在任一显示器范围内（越界兜底：显示器拓扑变化后回默认位）。
/// 枚举失败与真越界同回 false（判定语义不变），但失败落日志——静默回默认位
/// 不可归因（拓扑变化属预期、枚举异常需排查，两态必须可分，FIX008.11）
fn position_on_monitor(window: &WebviewWindow, x: i32, y: i32) -> bool {
    window
        .available_monitors()
        .map(|monitors| {
            monitors.iter().any(|m| {
                let pos = m.position();
                let size = m.size();
                x >= pos.x
                    && x < pos.x + size.width as i32
                    && y >= pos.y
                    && y < pos.y + size.height as i32
            })
        })
        .unwrap_or_else(|err| {
            crate::diag::warn_diag(&format!("显示器枚举失败，按越界回默认位：{err}"));
            false
        })
}

/// 保存窗口位置到 configs/config.json；失败落日志不阻断关闭（容错白名单④，退出意图优先）。
/// 运行时设置整体透传保留（位置与 max_bubbles/热键共存一份 config.json）
fn save_window_position(window: &tauri::Window, runtime: &settings::WindowSettings) {
    let path = match paths::settings_path() {
        Ok(path) => path,
        Err(err) => {
            crate::diag::warn_diag(&format!("设置路径解析失败（位置未保存）：{err}"));
            return;
        }
    };
    match window.outer_position() {
        Ok(pos) => {
            if let Err(err) = settings::save(
                &path,
                &WindowSettings {
                    x: pos.x,
                    y: pos.y,
                    max_bubbles: runtime.max_bubbles,
                    bubble_hotkey: runtime.bubble_hotkey.clone(),
                    always_on_top: runtime.always_on_top,
                    snap_to_edge: runtime.snap_to_edge,
                    theme: runtime.theme,
                    language: runtime.language.clone(),
                },
            ) {
                crate::diag::warn_diag(&format!("窗口位置保存失败：{err}"));
            }
        }
        Err(err) => crate::diag::warn_diag(&format!("窗口位置读取失败（位置未保存）：{err}")),
    }
}

/// 应用装配入口：构建 Tauri builder 并启动主窗口，初始化失败向上传播。
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    // PATCH002.64 单实例闸门（**进程第一行**）：先于开库 / 建窗 / 写日志判重——
    // 第二实例**零副作用**退出（旧插件判定跑在 setup，晚于开库与留痕；且 FindWindowW
    // 取不到窗时不退出 ⇒ 竞态下两实例并存共享同一 db）。建对象失败放行（不挡用户）。
    if crate::single_instance::enforce(APP_IDENTIFIER) == crate::single_instance::Gate::Second {
        std::process::exit(crate::single_instance::SECOND_INSTANCE_EXIT);
    }
    // 运行时数据双落址（PL002）：dev = 仓库根 / release = exe 同级；库打开失败启动即报错。
    // PL028：生产打开带图片目录——旧库 `bubbles.image` BLOB 迁移需要落盘；迁移前自动备份。
    let db = paths::db_path()?;
    let images = paths::images_dir()?;
    let storage = Storage::open_with_images(&db, &images)
        .map_err(|err| format!("清单库打开失败（{db:?}）：{err}"))?;
    // FIX014.2 / PL028：启动收口上次异常退出残留的软删除块（正常关板由
    // blocks_purge_deleted 清理）；失败 best-effort 只落日志，不阻断启动。
    if let Err(err) = storage.purge_deleted_blocks(None, None, &images) {
        crate::diag::warn_diag(&format!(
            "启动软删除块清理失败（best-effort 不阻断）：{err}"
        ));
    }
    // PL028 启动清扫：先删 owner 不存在的孤儿块，再按三域前缀清无引用图片夹。
    // 失败 best-effort 只落日志——残留文件代价小于阻断启动。
    match storage.sweep_orphan_blocks() {
        Ok(0) => {}
        Ok(count) => crate::diag::warn_diag(&format!("启动清理 owner 孤儿块：{count} 行")),
        Err(err) => crate::diag::warn_diag(&format!("启动 owner 孤儿块清理失败：{err}")),
    }
    for owner in [
        block::BlockOwner::Note,
        block::BlockOwner::Bubble,
        block::BlockOwner::Board,
    ] {
        if let Err(err) = storage.sweep_orphan_images(owner, &images) {
            crate::diag::warn_diag(&format!(
                "启动块图清扫失败（{}，best-effort 不阻断）：{err}",
                owner.as_str()
            ));
        }
    }
    // 运行时设置（PL014.2）：config.json 缺失回默认（白名单③）；损坏 JSON 严格报错；
    // 载入规范化（上限钳制 + 热键回默认）收敛在 settings::load 单点（FIX004.17）
    let app_settings = settings::load(&paths::settings_path()?)?.unwrap_or_default();

    let builder = tauri::Builder::default()
        // 剪贴板（PL004）：仅 Rust 侧读写，不经 ACL
        .plugin(tauri_plugin_clipboard_manager::init())
        .manage(AppContext {
            storage: Mutex::new(storage),
            settings: Mutex::new(app_settings),
        })
        .invoke_handler(tauri::generate_handler![
            commands::todo::todo_add,
            commands::window::set_board_backdrop,
            commands::todo::todo_toggle,
            commands::todo::todo_rename,
            commands::todo::todo_remove,
            commands::todo::todo_list,
            commands::todo::todo_archive_list,
            commands::todo::todo_reorder,
            commands::blocks::blocks_list,
            commands::blocks::blocks_save,
            commands::blocks::blocks_purge_deleted,
            commands::blocks::blocks_paste_image,
            commands::blocks::blocks_reorder,
            commands::blocks::blocks_open_image,
            commands::blocks::blocks_copy_selection,
            commands::blocks::blocks_paste_html,
            commands::blocks::blocks_fetch_pending_images,
            commands::bubble::bubble_capture,
            commands::bubble::bubble_list,
            commands::bubble::bubble_copy,
            commands::bubble::bubble_remove,
            commands::bubble::bubble_clear,
            commands::bubble::bubble_reorder,
            commands::settings::settings_get_max_bubbles,
            commands::settings::settings_get_bubble_max_limit,
            commands::settings::settings_set_max_bubbles,
            commands::settings::settings_get_language,
            commands::settings::settings_set_language,
            commands::settings::effective_language,
            commands::settings::settings_get_bubble_hotkey,
            commands::settings::settings_set_bubble_hotkey,
            commands::settings::settings_suspend_bubble_hotkey,
            commands::settings::settings_resume_bubble_hotkey,
            commands::settings::settings_get_always_on_top,
            commands::settings::settings_set_always_on_top,
            commands::settings::settings_get_snap_to_edge,
            commands::settings::settings_set_snap_to_edge,
            commands::settings::settings_get_theme,
            commands::settings::settings_set_theme,
            commands::tray_preview::tray_preview_resize,
            commands::tray_menu::tray_menu_resize,
            commands::tray_menu::tray_menu_action,
            commands::tray_menu::main_hide_to_tray,
        ]);
    // FIX014.38：仅 dev-diag + debug 构建注册诊断插件；release 不编译、不注册。
    #[cfg(all(feature = "dev-diag", debug_assertions))]
    let builder = builder.plugin(crate::dev_diag::plugin());
    builder
        .setup(|app| {
            // PL025：把图片目录注册进 asset 协议 scope（详情直读落盘图片；运行时注册
            // 免静态 glob 无法同时命中 dev/release 两种程序目录）
            let images = paths::images_dir()?;
            app.asset_protocol_scope()
                .allow_directory(&images, true)
                .map_err(|err| format!("图片目录 asset 协议注册失败：{err}"))?;
            // 设置自 builder 前加载进 AppContext（PL014.2），此处直接读运行时副本。
            let saved: settings::WindowSettings = match app.state::<AppContext>().lock_settings() {
                Ok(guard) => guard.clone(), // WindowSettings 含 String 字段（热键），clone 取副本
                Err(err) => return Err(format!("运行时设置锁中毒：{err:?}").into()),
            };
            // PL029 首帧 C：主窗改由 Builder 创建，注入已解析 locale（零中文闪）。
            let boot_locale = crate::locale::resolve(&saved.language).as_tag().to_string();
            let init_script = format!("window.__CT_LOCALE__ = {boot_locale:?};");
            let window = tauri::WebviewWindowBuilder::new(
                app,
                "main",
                tauri::WebviewUrl::App("index.html".into()),
            )
            .title("CapsuleTODO")
            .inner_size(300.0, 400.0)
            .resizable(false)
            .transparent(true)
            .decorations(false)
            .shadow(false)
            .skip_taskbar(true)
            .always_on_top(false)
            .visible(false)
            .focused(false)
            .initialization_script(&init_script)
            .build()?;
            let position = match position_on_monitor(&window, saved.x, saved.y) {
                true => PhysicalPosition::new(saved.x, saved.y),
                false => default_position(&window)?,
            };
            window.set_position(position)?;
            // 置顶开关（PL017.1）：conf 静态 true 仅初值，按 config.json 校正生效
            window.set_always_on_top(saved.always_on_top)?;
            // 窗口框架整定（SYSTEMBACKDROP 实验）：深色模式声明（背板基调对齐主题）
            // + 激活边框隐藏（Win11 活动描边显形修复）。PL026：调用点零 cfg——
            // 平台分叉收在 glass_backdrop（非 Windows 空桩）
            // FIX014.43：冷启动同样按持久化的应用主题解析；只看系统主题会让
            // “手动暗色 + 系统浅色”先写浅色 DWM 档，直到开板/切主题才校正。
            let system_dark = window
                .theme()
                .map(|t| t == tauri::Theme::Dark)
                .unwrap_or(true);
            glass_backdrop::apply_frame_style(
                &window,
                glass_backdrop::is_dark(saved.theme, system_dark),
            );
            // 系统圆角（与两个托盘窗同款调用）：DWM 切掉卡片 CSS 圆角外的
            // 窗口直角区。主窗关 DWM 投影（shadow:false）后失去隐式圆角，
            // 须显式补上，否则两个上角露出窗口方角
            glass_backdrop::apply_round_corners(&window);
            // 窗口图标整定（PATCH002.59）：把 exe 内嵌多帧图标按系统尺寸取帧、双槽同设
            // ——Tauri 默认只塞 ICON_SMALL 单帧，高 DPI 下任务栏只能放大它 ⇒ 糊
            window_icon::apply_app_icon(&window);
            // PL029：隐藏创建 → 定位 / DWM / 图标完成后再显示，避免默认位置闪。
            if let Err(err) = window.show() {
                return Err(format!("主窗显示失败：{err}").into());
            }
            if let Err(err) = window.set_focus() {
                crate::diag::warn_diag(&format!("主窗聚焦失败：{err}"));
            }
            // 单实例唤前守候（PATCH002.64 / FIX014.5）：第二实例双击 ⇒ 命名事件置信号 ⇒
            // 本线程把主窗唤到前台（等价旧插件回调）。**循环守候**——一次唤前后继续等待，
            // 隐藏到托盘后再次双击 exe 仍能唤出；事件未建 / 等待失败才退出（不误唤）。
            {
                let handle = app.handle().clone();
                std::thread::spawn(move || loop {
                    if !crate::single_instance::wait_for_wake() {
                        break;
                    }
                    let Some(main) = handle.get_webview_window("main") else {
                        crate::diag::warn_diag("单实例唤起失败：主窗不存在（异常态）");
                        break;
                    };
                    if let Err(err) = main.show() {
                        crate::diag::warn_diag(&format!("单实例唤起 show 失败：{err}"));
                    }
                    if let Err(err) = main.set_focus() {
                        crate::diag::warn_diag(&format!("单实例唤起聚焦失败：{err}"));
                    }
                });
            }
            // PL029 系统语言守候：仅 system 模式每 30s 轮询；变化才广播。
            {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    let mut last: Option<crate::locale::Locale> = None;
                    let mut warned = false;
                    loop {
                        std::thread::sleep(std::time::Duration::from_secs(30));
                        let mode = match handle.state::<AppContext>().lock_settings() {
                            Ok(settings) => settings.language.clone(),
                            Err(err) => {
                                if !warned {
                                    crate::diag::warn_diag(&format!(
                                        "语言守候读取设置锁失败（跳过本轮）：{err:?}"
                                    ));
                                    warned = true;
                                }
                                continue;
                            }
                        };
                        warned = false;
                        let current = crate::locale::system_locale();
                        let (next, changed) = crate::locale::should_emit(&mode, last, current);
                        last = next;
                        if changed {
                            if let Err(err) = handle.emit("language-changed", current.as_tag()) {
                                crate::diag::warn_diag(&format!("language-changed 广播失败：{err}"));
                            }
                        }
                    }
                });
            }
            // 全屏让位监视（PL003，Windows 实机验证平台；PL026 调用点零 cfg）
            fullscreen::spawn_fullscreen_watcher(app.handle().clone());
            // 气泡热键（PL015）：启动注册全局热键，触发即捕获剪贴板入气泡；
            // 注册失败落日志不阻断启动（白名单：热键缺失不阻断主流程）。
            // PL026：调用点零 cfg——非 Windows 由 hotkey 模块空桩承接
            {
                let hotkey_text = app
                    .state::<AppContext>()
                    .lock_settings()
                    .map(|s| s.bubble_hotkey.clone())
                    .unwrap_or_else(|err| {
                        // FIX008.10：锁中毒回默认热键可见化（对齐下方 parse 失败
                        // 分支——静默替换用户自定义热键属不可诊断面）
                        crate::diag::warn_diag(&format!(
                            "气泡热键设置锁读失败（{err:?}），回默认 {} 注册",
                            settings::DEFAULT_BUBBLE_HOTKEY
                        ));
                        settings::DEFAULT_BUBBLE_HOTKEY.to_string()
                    });
                // FIX006.15 去 expect（A005 P3-11 同族末颗）：默认热键 parse 也走
                // 可失败路径——失败跳过热键注册（白名单⑧"注册失败不阻断"同规），
                // 不得中断 setup 后续托盘装配
                let combo = match hotkey::parse(&hotkey_text) {
                    Ok(c) => Some(c),
                    Err(err) => {
                        crate::diag::warn_diag(&format!(
                            "气泡热键解析失败（{err}），回默认 {}",
                            settings::DEFAULT_BUBBLE_HOTKEY
                        ));
                        match hotkey::parse(settings::DEFAULT_BUBBLE_HOTKEY) {
                            Ok(c) => Some(c),
                            Err(default_err) => {
                                crate::diag::warn_diag(&format!(
                                    "默认热键解析失败（{default_err}）——跳过热键注册，其余功能不受影响"
                                ));
                                None
                            }
                        }
                    }
                };
                if let Some(combo) = combo {
                    let handle = app.handle().clone();
                    hotkey::set_on_hotkey(Box::new(move || {
                        commands::bubble::bubble_capture_from_clipboard_quiet(&handle);
                    }));
                    if let Err(err) = hotkey::reregister(combo) {
                        crate::diag::warn_diag(&format!("气泡热键注册失败（{err}）——快捷键不可用，其余功能不受影响"));
                    }
                }
            }
            // 托盘（PL018.2）：主窗 skipTaskbar 后的常驻入口——左键显隐主窗，
            // 右键出菜单窗（PL021 弃原生 Win32 菜单改自绘 HTML 窗：深色模式下
            // Win11 圆角边距被 muda 自绘涂实 = 上下空条，原生无尺寸口）
            #[cfg(target_os = "windows")]
            {
                use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
                let icon = app
                    .default_window_icon()
                    .cloned()
                    .expect("默认图标必须存在（打包期替换正式图标）");
                TrayIconBuilder::with_id("main-tray")
                    .icon(icon)
                    .show_menu_on_left_click(false) // 左键给显隐，右键才出菜单窗
                    .on_tray_icon_event(|tray, event| match event {
                        // 左键单击完成（Up 态）= 显隐切换；Down 忽略防按住中间态误触
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } => {
                            let app = tray.app_handle();
                            // FIX014.39：先取消 hover（未显示也取消 Armed；已显示立即 hide），
                            // 再执行主窗显隐，避免单击与 hover 同时生效。
                            crate::tray::on_tray_left_click(app);
                            if let Some(w) = app.get_webview_window("main") {
                                match w.is_visible() {
                                    Ok(true) => {
                                        if let Err(err) = w.hide() {
                                            crate::diag::warn_diag(&format!("托盘隐藏主窗失败：{err}"));
                                        }
                                    }
                                    Ok(false) => {
                                        if let Err(err) = w.show() {
                                            crate::diag::warn_diag(&format!("托盘唤回主窗 show 失败：{err}"));
                                        }
                                        if let Err(err) = w.set_focus() {
                                            crate::diag::warn_diag(&format!("托盘唤回主窗聚焦失败：{err}"));
                                        }
                                    }
                                    Err(err) => crate::diag::warn_diag(&format!("托盘显隐切换失败：{err}")),
                                }
                            } else {
                                // FIX005.4：hide 语义下主窗恒存活（只隐藏不销毁），
                                // None 属异常态，落日志供排查
                                crate::diag::warn_diag("托盘左键切换失败：主窗不存在（异常态）");
                            }
                        }
                        // hover 预览：Enter 武装（延迟 0.5s 出现），显隐全在守候线程；
                        // Leave 只作 FIX014.39 的 ClickConsumed 快路径（慢移丢失仍由
                        // 守候光标轮询兜底），不作预览显隐依据
                        // 右键按下：锁死预览窗 + 弹自绘菜单窗（收编进 tray 模块）
                        TrayIconEvent::Click {
                            button: MouseButton::Right,
                            button_state: MouseButtonState::Down,
                            rect,
                            ..
                        } => {
                            if let (tauri::Position::Physical(p), tauri::Size::Physical(s)) =
                                (rect.position, rect.size)
                            {
                                crate::tray::on_tray_right_button(
                                    tray.app_handle(),
                                    p.x,
                                    p.y,
                                    s.width as i32,
                                    s.height as i32,
                                );
                            }
                        }
                        TrayIconEvent::Enter { rect, .. } => {
                            if let (tauri::Position::Physical(p), tauri::Size::Physical(s)) =
                                (rect.position, rect.size)
                            {
                                crate::tray::on_tray_enter(
                                    tray.app_handle(),
                                    p.x,
                                    p.y,
                                    s.width as i32,
                                    s.height as i32,
                                );
                            }
                        }
                        TrayIconEvent::Leave { .. } => {
                            crate::tray::on_tray_leave(tray.app_handle());
                        }
                        _ => {}
                    })
                    .build(app)?;
                // 预览守候线程（单一常驻）：状态机驱动显隐，预览 Shown 态
                // show/hide 唯一调用者（右键收窗例外见 tray 模块注记）
                crate::tray::spawn_preview_watcher(app.handle());
                // 菜单窗点外收起守候（PL021）：右键弹出期间监听点外左/右键
                // spawn 点在 on_tray_right_button——此处无预启动
                // 预览窗（PL018.4）：托盘 hover 的 todo 前五列表——透明玻璃小窗。
                // alwaysOnTop = 悬浮层语义（诊断实测：非置顶 show 被活动窗盖住）。
                // 首绘方案（二轮修正）：屏外坐标创建 + visible(true) 让 webview 创建
                // 即完成首绘，build 后立即 hide——废弃"隐藏创建+show 预热"方案
                //（其屏幕外 show 被 Windows clamp 回可见区 = 左上残留窗 + "hover 出
                // 现两个"的根源；隐藏创建则首 hover 空窗）
                let preview = tauri::WebviewWindowBuilder::new(
                    app,
                    "tray-preview",
                    tauri::WebviewUrl::App("index.html".into()),
                )
                .title("CapsuleTODO 预览")
                .initialization_script(&init_script)
                .position(-2000.0, -2000.0)
                .inner_size(crate::tray::PREVIEW_WIDTH, crate::tray::PREVIEW_HEIGHT)
                .transparent(true)
                .decorations(false)
                .skip_taskbar(true)
                .resizable(false)
                .visible(true)
                .focused(false)
                // PATCH002.63：预览窗**不抢系统焦点**（点击行仍照常派发鼠标事件——
                // 与菜单窗 focusable(false) 同款；WS_EX_NOACTIVATE 只免激活、不吞鼠标）
                .focusable(false)
                .always_on_top(true)
                .shadow(false) // 双下巴根因：无边框窗默认 DWM 投影，底部下沉似第二层
                .build()?;
                // DWM 系统圆角（PL018，用户问诊直角暗角）：DWM 切掉 CSS 圆角外的
                // 窗口直角区——预览窗视觉与内容圆角统一（Win11 原生浮窗同款）
                glass_backdrop::apply_round_corners(&preview);
                // PATCH002.63：主窗窗口整定是**两步**（圆角 + 描边隐藏）——预览窗此前只抄了
                // 圆角 ⇒ 获焦时窗口外会显 Win11 激活描边（落在 webview 之外，CSS 改不动）
                glass_backdrop::hide_active_border(&preview);
                if let Err(err) = preview.hide() {
                    crate::diag::warn_diag(&format!("预览窗首绘后隐藏失败：{err}"));
                }
                // 托盘菜单窗（PL021）：自绘 HTML 菜单——尺寸/间距/圆角全可控，
                // 视觉与预览窗统一。focusable(false)：点击不抢系统焦点（原生菜单
                // 同款不打断输入）；首绘方案与预览窗同款（屏外创建 + visible(true)
                // + build 后 hide——废弃隐藏创建，首 hover 空窗）
                let menu_win = tauri::WebviewWindowBuilder::new(
                    app,
                    "tray-menu",
                    tauri::WebviewUrl::App("index.html".into()),
                )
                .title("CapsuleTODO 菜单")
                .initialization_script(&init_script)
                .position(-2000.0, -2000.0)
                .inner_size(crate::tray::MENU_WIDTH, crate::tray::MENU_HEIGHT)
                .transparent(true)
                .decorations(false)
                .skip_taskbar(true)
                .resizable(false)
                .visible(true)
                .focused(false)
                .focusable(false)
                .always_on_top(true)
                .shadow(false)
                .build()?;
                // DWM 系统圆角（预览窗同款）：DWM 切掉 CSS 圆角外的窗口直角区
                glass_backdrop::apply_round_corners(&menu_win);
                // PATCH002.63：两步整定（同上，菜单窗补描边隐藏）
                glass_backdrop::hide_active_border(&menu_win);
                // 创建期 inner_size 宽度被 WebView2 最小 bounds 钳制（实测 60/100
                // 均被抬到 136 逻辑；高度不受影响）——创建后 set_size 重设（预览窗
                // set_size 精确生效先例）
                if let Err(err) = menu_win.set_size(tauri::LogicalSize::new(
                    crate::tray::MENU_WIDTH,
                    crate::tray::MENU_HEIGHT,
                )) {
                    crate::diag::warn_diag(&format!("菜单窗尺寸重设失败：{err}"));
                }
                if let Err(err) = menu_win.hide() {
                    crate::diag::warn_diag(&format!("菜单窗首绘后隐藏失败：{err}"));
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // 位置记忆：关闭时保存（拖动中不写盘）。max_bubbles 从运行时设置透传，
            // 与位置共存一份 config.json（PL014.2）
            if let WindowEvent::CloseRequested { api, .. } = event {
                // FIX006.2：托盘窗（tray-preview/tray-menu）的关窗请求一律拦截——
                // 只早退不拦截会放行 runtime 默认销毁（预览窗获焦 Alt+F4 即销毁，
                // session 内 hover 预览失效至重启）；显隐全归守候线程/命令层
                if window.label() != "main" {
                    api.prevent_close();
                    return;
                }
                // 位置记忆：关闭与隐藏两态都保存（拖动中不写盘）。max_bubbles 从
                // 运行时设置透传，与位置共存一份 config.json（PL014.2）。锁中毒跳过
                // 保存落日志（AGENTS 容错白名单登记项）
                match window.app_handle().state::<AppContext>().lock_settings() {
                    Ok(guard) => save_window_position(window, &guard),
                    Err(err) => crate::diag::warn_diag(&format!("设置锁中毒，窗口位置与气泡上限未保存：{err:?}")),
                }
                api.prevent_close();
                if EXITING.load(Ordering::Relaxed) {
                    // 托盘菜单退出（EXITING 置位）：真退销毁链——R3 兜底腿（FIX004.19
                    // T+R3 双腿）：600ms 后无条件销毁，webview 卡死时 T 腿事件不可达
                    // 由本腿保证必关；迟到 destroy 报错属预期竞态，落日志即止
                    let win = window.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(600));
                        if let Err(err) = win.destroy() {
                            // 预期竞态（先到腿已销毁）⇒ 只落控制台、不落 diag（免噪音）
                crate::diag::console(&format!("关窗兜底 destroy 失败（多为先到腿已销毁的预期竞态）：{err}"));
                        }
                    });
                } else {
                    // FIX005.4 hide 语义（PL018 定案对齐）：用户关窗（Alt+F4）= 保存
                    // 位置后隐藏到托盘；真正退出只走托盘菜单（EXITING 置位区分）。
                    // 主窗销毁会让托盘三入口全部失效（进程被两隐藏窗撑活），hide 根除
                    if let Err(err) = window.hide() {
                        crate::diag::warn_diag(&format!("主窗隐藏失败：{err}"));
                    }
                }
            }
            if let WindowEvent::Moved(_) = event {
                // FIX005.3：吸附状态机只服务主窗——托盘窗 set_position 的 Moved 不入
                // （时间戳污染/潜在菜单窗误吸附）
                if window.label() != "main" {
                    return;
                }
                // 贴边吸附状态机（PL017.4）：Moved 更新时间戳；左键按住（真拖动，
                // 含悬停/慢速——静默判定会误吸）或间隔不超 DRAG_QUIET_MS 置
                // DRAG_ACTIVE；pending 单线程守到"左键已松 + 静默满
                // DRAG_QUIET_MS"→ 吸附一次
                let now = crate::tray::now_ms();
                let last = LAST_MOVED_MS.swap(now, Ordering::Relaxed);
                let dragging = now.saturating_sub(last) <= DRAG_QUIET_MS;
                let dragging = dragging || win_input::left_down();
                if dragging {
                    DRAG_ACTIVE.store(true, Ordering::Relaxed);
                }
                if !DRAG_SNAP_PENDING.swap(true, Ordering::Relaxed) {
                    let win = window.clone();
                    std::thread::spawn(move || loop {
                        std::thread::sleep(Duration::from_millis(100));
                        if win_input::left_down() {
                            continue; // 左键仍按住 = 还在拖（悬停/慢速不误吸）
                        }
                        if crate::tray::now_ms()
                            .saturating_sub(LAST_MOVED_MS.load(Ordering::Relaxed))
                            < DRAG_QUIET_MS
                        {
                            continue; // 刚松手还在惯性/最后移动
                        }
                        DRAG_SNAP_PENDING.store(false, Ordering::Relaxed);
                        if DRAG_ACTIVE.swap(false, Ordering::Relaxed) {
                            // PATCH002.61：真拖动过 ⇒ 通知前端"拖拽结束"（前端据此解除
                            // 焦点抖动屏蔽——原生拖拽循环会给出成对 `Focused(false/true)`，
                            // 不屏蔽则系统背板/纱态被误摘再挂 = "磨砂闪烁"）。
                            // 发送失败仅日志——装饰层纪律，下次拖拽自愈。
                            if let Err(err) = win.emit("drag-end", ()) {
                                crate::diag::warn_diag(&format!("drag-end 事件发送失败：{err}"));
                            }
                            snap_if_needed(&win);
                        }
                        break;
                    });
                }
            }
            if let WindowEvent::ThemeChanged(theme) = event {
                // FIX014.24：跟随系统（theme=0）时系统主题变化也重声明 DWM 深色档；
                // 手动浅/暗档由设置命令负责，这里只在跟随态响应系统事件。
                if window.label() == "main" {
                    let app_theme = match window
                        .app_handle()
                        .state::<AppContext>()
                        .lock_settings()
                    {
                        Ok(settings) => settings.theme,
                        Err(err) => {
                            crate::diag::warn_diag(&format!(
                                "系统主题变化读取设置锁失败（回跟随系统）：{err:?}"
                            ));
                            0
                        }
                    };
                    if app_theme == 0 {
                        glass_backdrop::apply_frame_style(
                            window,
                            glass_backdrop::is_dark(0, *theme == tauri::Theme::Dark),
                        );
                    }
                }
            }
            if let WindowEvent::Focused(focused) = event {
                // FIX005.2：焦点联动只服务主窗——预览窗获焦不挂背板、不广播
                // window-focus（否则主窗纱态与真实焦点相反）
                if window.label() != "main" {
                    return;
                }
                // PATCH002.60：系统背板**不再与焦点直接联动**——改由前端按"板开合 + 聚焦"
                // 驱动（`commands/window.rs::set_board_backdrop`）；此处只转发焦点态给前端
                // （分态纱与背板判据都要用）。发送失败由下次焦点事件纠正。
                if let Err(err) = window.emit("window-focus", focused) {
                    crate::diag::warn_diag(&format!("window-focus 事件发送失败：{err}"));
                }
            }
        })
        .build(tauri::generate_context!())?
        .run(|app, event| {
            // 托盘幽灵图标修复（PL021）：常驻守候线程持有 AppHandle 会卡死退出时
            // 的 App drop 链（TrayIcon 的 NIM_DELETE 永不执行，图标残留托盘区直到
            // 鼠标划过）——退出请求阶段（主线程必达）显式移除托盘图标，不依赖 drop
            if let tauri::RunEvent::ExitRequested { .. } = event {
                if let Some(tray) = app.remove_tray_by_id("main-tray") {
                    drop(tray); // 从管理器移除并立即释放（NIM_DELETE 同步执行）
                }
            }
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::default_position_in;
    use crate::snap::RectI32;

    /// 底部任务栏：工作区宽 = 屏宽，x = 工作区右 − 外框宽 − 40，y 从工作区顶算。
    #[test]
    fn default_position_stays_inside_bottom_taskbar_work_area() {
        let work = RectI32 {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        assert_eq!(default_position_in(work, 316), (1920 - 316 - 40, 40));
    }

    /// 右侧任务栏：工作区窄 40px，窗口右缘不得压进任务栏。
    #[test]
    fn default_position_uses_right_taskbar_work_area() {
        let work = RectI32 {
            x: 0,
            y: 0,
            w: 1880,
            h: 1080,
        };
        assert_eq!(default_position_in(work, 316), (1880 - 316 - 40, 40));
    }

    /// 顶部任务栏 + 副屏偏移：x/y 都从工作区原点算，而不是整屏原点。
    #[test]
    fn default_position_offsets_by_work_area_origin() {
        let work = RectI32 {
            x: 1920,
            y: 40,
            w: 1920,
            h: 1040,
        };
        assert_eq!(default_position_in(work, 300), (1920 + 1920 - 300 - 40, 80));
    }
}
