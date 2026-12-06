//! Todo 命令：清单增删勾查改（操作即落库，单一事实源 = db；核心抽自由函数直测）。
//! PL010 扩容：todo_rename + todo_list 附龄期裁决（业务在 Rust）；PL027 起笔记由块模型
//! 承载；PL028 起块命令统一为 `blocks_*`（commands/blocks.rs），本文件只管清单本体。

use tauri::{Emitter, State};

use super::{AppContext, CommandError};
use crate::block::BlockOwner;
use crate::todo::{age_level, validate_text, AgeLevel, TodoItem, ARCHIVE_RETENTION_MS};

/// 变更广播（PL018.6 问题一修复；FIX006.1 载荷 origin 方案）：清单数据任何变更后
/// 由命令层发 todo-changed，载荷 = 发起窗 label——**前端自判早退**（发起窗刷新走
/// 自身组件链时序，300ms 主拍不被截断；跨窗照常刷新）。
/// 为什么不用 emit_filter：tauri 2.x 的 match_any_or_filter 语义下，JS listen()
/// 缺省 target=Any **恒通过无视 filter**（listener.rs 实证）——FIX005.5 的过滤
/// 方案对 JS 监听者整个无效，故改载荷显式 origin（详见 AGENTS 环境陷阱节）
pub(crate) fn emit_todo_changed(window: &tauri::Window, app: &tauri::AppHandle) {
    if let Err(err) = app.emit("todo-changed", window.label().to_string()) {
        crate::diag::warn_diag(&format!("todo-changed 广播失败：{err}"));
    }
}

/// 添加待办（文本校验 + 落库；拒绝经 CommandError 跨进程可见）→ 广播变更
#[tauri::command]
pub fn todo_add(
    window: tauri::Window,
    text: String,
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
) -> Result<TodoItem, CommandError> {
    let item = todo_add_core(&text, &ctx)?;
    emit_todo_changed(&window, &app);
    Ok(item)
}

/// todo_add 核心实现：业务校验 + trim 落库（与 rename/bubble 同规——首尾空白不入库）
pub fn todo_add_core(text: &str, ctx: &AppContext) -> Result<TodoItem, CommandError> {
    validate_text(text)?;
    let storage = ctx.lock_storage()?;
    Ok(storage.add(text.trim())?)
}

/// 勾选翻转（不存在经 NotFound 严格报错）→ 广播变更
#[tauri::command]
pub fn todo_toggle(
    window: tauri::Window,
    id: i64,
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
) -> Result<TodoItem, CommandError> {
    let item = todo_toggle_core(id, &ctx)?;
    emit_todo_changed(&window, &app);
    Ok(item)
}

/// todo_toggle 核心实现：翻转完成态（done_at 随语义落库：勾选置 now、退回清 NULL）
pub fn todo_toggle_core(id: i64, ctx: &AppContext) -> Result<TodoItem, CommandError> {
    let storage = ctx.lock_storage()?;
    Ok(storage.toggle(id)?)
}

/// 改标题（清单行内编辑/详情板标题共用；文本校验同 add）→ 广播变更（预览窗同步）
#[tauri::command]
pub fn todo_rename(
    window: tauri::Window,
    id: i64,
    text: String,
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
) -> Result<TodoItem, CommandError> {
    let item = todo_rename_core(id, &text, &ctx)?;
    emit_todo_changed(&window, &app);
    Ok(item)
}

/// todo_rename 核心实现：文本校验 + 更新
pub fn todo_rename_core(id: i64, text: &str, ctx: &AppContext) -> Result<TodoItem, CommandError> {
    validate_text(text)?;
    let storage = ctx.lock_storage()?;
    Ok(storage.rename(id, text.trim())?)
}

/// 删除待办（不存在严格报错）→ 广播变更
#[tauri::command]
pub fn todo_remove(
    window: tauri::Window,
    id: i64,
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
) -> Result<(), CommandError> {
    let images_dir = crate::paths::images_dir()
        .map_err(|err| CommandError::Storage(format!("图片目录解析失败：{err}")))?;
    todo_remove_core(id, &images_dir, &ctx)?;
    emit_todo_changed(&window, &app);
    Ok(())
}

/// todo_remove 核心实现：删除条目 + PL028 连带释放其详情图文件。FIX016.1：只收集
/// 本条目涉及的 `note_*` 夹，锁外逐个复核当前引用后精确删除；不再按旧引用集扫全目录。
pub fn todo_remove_core(
    id: i64,
    images_dir: &std::path::Path,
    ctx: &AppContext,
) -> Result<(), CommandError> {
    let storage = ctx.lock_storage()?;
    // FIX016.1：只收集被删条目的图片文件夹；不再按删除后的旧引用集做整目录清扫。
    let folders = storage.remove_todo_and_collect_image_folders(id)?;
    drop(storage);
    if !folders.is_empty() {
        match ctx.lock_storage() {
            Ok(storage) => {
                if let Err(err) = storage.release_image_folders_if_unreferenced(
                    BlockOwner::Note,
                    images_dir,
                    &folders,
                ) {
                    crate::diag::warn_diag(&format!(
                        "删除条目后详情图释放失败（best-effort 不阻断）：{err}"
                    ));
                }
            }
            Err(err) => {
                crate::diag::warn_diag(&format!("删除条目后图片目录复核锁失败（跳过释放）：{err}"));
            }
        }
    }
    Ok(())
}

/// 清单视图条目：TodoItem + 龄期档位（龄期裁决在 Rust 侧，前端零业务——A001 dim 12
/// "阈值裁决不漂移"同款纪律）
#[derive(Debug, serde::Serialize)]
pub struct TodoView {
    /// 条目本体（扁平展开字段）
    #[serde(flatten)]
    pub item: TodoItem,
    /// 龄期提醒档位（按当前时刻裁决）
    pub age_level: AgeLevel,
}

/// 清单排序视图（未完成在前按 sort_order 升序（拖拽序）、id 兜底，已完成在后；逐条附龄期档位）
#[tauri::command]
pub fn todo_list(ctx: State<'_, AppContext>) -> Result<Vec<TodoView>, CommandError> {
    todo_list_core(&ctx)
}

/// todo_list 核心实现：出排序视图 + 逐条龄期裁决（时间源 = storage.now）
pub fn todo_list_core(ctx: &AppContext) -> Result<Vec<TodoView>, CommandError> {
    let storage = ctx.lock_storage()?;
    let now = storage.now_ms();
    Ok(storage
        .list()?
        .into_iter()
        .map(|item| TodoView {
            age_level: age_level(item.created_at, now),
            item,
        })
        .collect())
}

/// 归档视图（已完成条目，done_at 倒序——最新完成的在最上）
#[tauri::command]
pub fn todo_archive_list(ctx: State<'_, AppContext>) -> Result<Vec<TodoItem>, CommandError> {
    let images_dir = crate::paths::images_dir()
        .map_err(|err| CommandError::Storage(format!("图片目录解析失败：{err}")))?;
    todo_archive_list_core(&ctx, &images_dir)
}

/// todo_archive_list 核心实现：归档读路径先删除超期条目并收集相关图片夹，再按
/// 当前引用精确释放（PATCH001）+ 出归档视图。
/// 回收挂读路径 = 打卡软件模式在常驻板上的等价形态：本命令调用点天然覆盖 App 挂载
/// （App.vue 启动拉归档）与每次清单变更（onListChanged 三源齐拉），超期条目在出视图
/// 前已删、前端永无中间态，零新线程零定时器；删除数 > 0 落一行日志对账。
/// PL028：回收连带释放其详情图文件（块行随删，按当前引用精确释放 `note_*` 夹）。
pub fn todo_archive_list_core(
    ctx: &AppContext,
    images_dir: &std::path::Path,
) -> Result<Vec<TodoItem>, CommandError> {
    let (purged, folders) = {
        let storage = ctx.lock_storage()?;
        let cutoff = storage.now_ms() - ARCHIVE_RETENTION_MS;
        // FIX016.5：锁内回收并收集图片夹，锁外逐个短锁复核释放。
        storage.purge_expired_done_and_collect_image_folders(cutoff)?
    };
    if purged > 0 {
        crate::diag::console(&format!("归档回收：清理 {purged} 条超期条目"));
    }
    if !folders.is_empty() {
        match ctx.lock_storage() {
            Ok(storage) => {
                if let Err(err) = storage.release_image_folders_if_unreferenced(
                    BlockOwner::Note,
                    images_dir,
                    &folders,
                ) {
                    crate::diag::warn_diag(&format!(
                        "归档回收后详情图释放失败（best-effort 不阻断）：{err}"
                    ));
                }
            }
            Err(err) => {
                crate::diag::warn_diag(&format!("归档回收后图片复核锁失败（跳过释放）：{err}"));
            }
        }
    }
    let storage = ctx.lock_storage()?;
    Ok(storage.list_done()?)
}

/// 清单重排（拖拽落点提交）：ids = 未完成条目的目标顺序（全量集，一致性校验在 storage 层）
/// → 广播变更（FIX005.5 补齐：拖拽排序原漏发致预览窗 stale）
#[tauri::command]
pub fn todo_reorder(
    window: tauri::Window,
    ids: Vec<i64>,
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
) -> Result<(), CommandError> {
    todo_reorder_core(&ids, &ctx)?;
    emit_todo_changed(&window, &app);
    Ok(())
}

/// todo_reorder 核心实现：透传 storage.reorder_todos（校验+事务在存储层）
pub fn todo_reorder_core(ids: &[i64], ctx: &AppContext) -> Result<(), CommandError> {
    let storage = ctx.lock_storage()?;
    Ok(storage.reorder_todos(ids)?)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::block::{Block, BlockKind};
    use crate::commands::blocks::{
        blocks_insert_image_core, blocks_purge_deleted_core, blocks_save_core, BlockInput,
        NotePasteOutcome,
    };
    use crate::storage::Storage;

    /// 测试上下文：内存库（禁触真实用户数据）
    fn test_context() -> AppContext {
        AppContext {
            storage: Mutex::new(Storage::open_in_memory().expect("内存库必须可开")),
            settings: Mutex::new(crate::settings::WindowSettings::default()),
        }
    }

    /// 临时图片目录（禁触真实 data/images；FIX017.14 RAII 收尾）
    fn temp_images_dir() -> crate::test_support::TempImagesDir {
        crate::test_support::TempImagesDir::new("capsule-todo-note-images")
    }

    /// 独立夹具：image crate 编码 1×1 PNG（合法格式，供格式嗅探过闸）
    fn fixture_png() -> Vec<u8> {
        let img = image::RgbaImage::new(1, 1);
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .expect("夹具编码必须成功");
        out
    }

    /// 文本块夹具（id = 0 = 新块）
    fn text_block(text: &str) -> Block {
        Block {
            id: 0,
            kind: BlockKind::Text,
            text: text.to_string(),
            image_file: None,
        }
    }

    /// 文本入参夹具
    fn input(id: i64, text: &str) -> BlockInput {
        BlockInput {
            id,
            kind: BlockKind::Text,
            text: text.to_string(),
        }
    }

    #[test]
    fn add_then_list_returns_sorted_view() {
        let ctx = test_context();
        let a = todo_add_core("任务一", &ctx).expect("合法文本必须成功");
        let b = todo_add_core("任务二", &ctx).expect("合法文本必须成功");
        todo_toggle_core(a.id, &ctx).expect("刚添加的条目必须存在");
        let view = todo_list_core(&ctx).expect("读命令必须成功");
        let ids: Vec<i64> = view.iter().map(|v| v.item.id).collect();
        assert_eq!(ids, vec![b.id, a.id]);
    }

    #[test]
    fn add_blank_text_is_visible_error() {
        let ctx = test_context();
        let err = todo_add_core("   ", &ctx).expect_err("空文本必须被拒");
        assert!(matches!(err, CommandError::Todo(_)));
    }

    #[test]
    fn toggle_missing_id_is_visible_error() {
        let ctx = test_context();
        let err = todo_toggle_core(99, &ctx).expect_err("不存在条目必须报错");
        assert!(matches!(err, CommandError::Storage(_)));
    }

    #[test]
    fn remove_then_list_shrinks() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = todo_add_core("任务一", &ctx).expect("合法文本必须成功");
        todo_remove_core(item.id, &dir, &ctx).expect("刚添加的条目必须存在");
        assert!(todo_list_core(&ctx).expect("读命令必须成功").is_empty());
    }

    #[test]
    fn remove_does_not_sweep_unrelated_note_folder() {
        // FIX016.1：删除路径只能释放本条目的图片，不得按旧引用集扫全目录。
        let ctx = test_context();
        let dir = temp_images_dir();
        let unrelated = dir.join("note_261024_1");
        std::fs::create_dir_all(&unrelated).expect("无关图片目录必须可建");
        let item = todo_add_core("无图任务", &ctx).expect("合法文本必须成功");
        todo_remove_core(item.id, &dir, &ctx).expect("删除必须成功");
        assert!(unrelated.is_dir(), "无关的 note_* 目录不得被删除");
    }

    #[test]
    fn remove_releases_only_deleted_todo_image_folder() {
        // FIX016.1：命令层走精确释放，删条目后其图片夹消失。
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = todo_add_core("带图任务", &ctx).expect("合法文本必须成功");
        let storage = ctx.lock_storage().expect("锁必须可用");
        let base = storage
            .set_blocks(BlockOwner::Note, &dir, item.id, &[text_block("文字")])
            .expect("写块必须成功");
        let with_img = storage
            .add_block_image(
                BlockOwner::Note,
                &dir,
                item.id,
                base[0].id,
                "",
                "",
                &fixture_png(),
                None,
                "261024000000",
            )
            .expect("插图必须成功");
        let rel = with_img
            .iter()
            .find(|b| b.kind == BlockKind::Image)
            .and_then(|b| b.image_file.clone())
            .expect("图块必须有文件");
        let folder = dir.join(rel.rsplit_once('/').expect("含子目录").0);
        drop(storage);

        todo_remove_core(item.id, &dir, &ctx).expect("删除必须成功");
        assert!(!folder.is_dir(), "被删条目的图片夹必须释放");
    }

    #[test]
    fn concurrent_note_image_insert_reuses_single_file() {
        // FIX017.5：两个并发粘贴同一字节，二次 hash 复核后只能留一份文件。
        let ctx = Arc::new(test_context());
        let dir = temp_images_dir();
        let item = todo_add_core("并发粘贴", &ctx).expect("合法文本必须成功");
        let (first_id, second_id) = {
            let storage = ctx.lock_storage().expect("锁必须可用");
            let blocks = storage
                .set_blocks(
                    BlockOwner::Note,
                    &dir,
                    item.id,
                    &[text_block("甲"), text_block("乙")],
                )
                .expect("写块必须成功");
            (blocks[0].id, blocks[1].id)
        };
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = [first_id, second_id]
            .into_iter()
            .map(|block_id| {
                let ctx = Arc::clone(&ctx);
                let dir = dir.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    blocks_insert_image_core(
                        BlockOwner::Note,
                        item.id,
                        block_id,
                        "",
                        "",
                        &crate::clipboard_image::CapturedImage {
                            bytes: fixture_png(),
                            file_name: None,
                        },
                        &dir,
                        &ctx,
                    )
                })
            })
            .collect();
        for handle in handles {
            handle
                .join()
                .expect("线程不得 panic")
                .expect("并发粘贴必须成功");
        }

        let rels: Vec<String> = {
            let storage = ctx.lock_storage().expect("锁必须可用");
            storage
                .blocks(BlockOwner::Note, item.id)
                .expect("读块必须成功")
                .into_iter()
                .filter(|block| block.kind == BlockKind::Image)
                .filter_map(|block| block.image_file)
                .collect()
        };
        assert_eq!(rels.len(), 2, "两个图块");
        assert_eq!(rels[0], rels[1], "同字节必须复用同一文件");
        let folders = std::fs::read_dir(&dir)
            .expect("目录可读")
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("note_"))
            .count();
        assert_eq!(folders, 1, "盘上只能留一份 note_* 文件夹");
    }

    #[test]
    fn blocks_save_releases_removed_image_folder() {
        // FIX017.11：远端图降级为文本后，保存命令的释放循环必须真删无引用夹。
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = todo_add_core("带图保存", &ctx).expect("合法文本必须成功");
        let url = "https://example.com/save.png".to_string();
        let (text_id, image_id, folder) = {
            let storage = ctx.lock_storage().expect("锁必须可用");
            let base = storage
                .set_blocks(BlockOwner::Note, &dir, item.id, &[text_block("文字")])
                .expect("写块必须成功");
            let parts = [crate::storage::NotePastePart::PendingImage { url: url.clone() }];
            let (_, part_ids) = storage
                .insert_block_parts(
                    BlockOwner::Note,
                    &dir,
                    item.id,
                    base[0].id,
                    "",
                    "",
                    &parts,
                    "261024000010",
                )
                .expect("占位插入必须成功");
            storage
                .complete_pending_image(
                    BlockOwner::Note,
                    &dir,
                    item.id,
                    part_ids[0],
                    &url,
                    &fixture_png(),
                    None,
                    None,
                    "261024000011",
                    None,
                    None,
                )
                .expect("远端图落库必须成功")
                .expect("占位仍在必须升级");
            let blocks = storage
                .blocks(BlockOwner::Note, item.id)
                .expect("读块必须成功");
            let image = blocks
                .iter()
                .find(|b| b.kind == BlockKind::Image)
                .expect("必须有图块");
            let rel = image.image_file.clone().expect("图块必须有文件");
            let folder = dir
                .join(rel.rsplit_once('/').expect("含子目录").0)
                .to_path_buf();
            let text_id = blocks
                .iter()
                .find(|b| b.kind == BlockKind::Text)
                .expect("必须留文本块")
                .id;
            (text_id, image.id, folder)
        };
        let blocks = [input(text_id, "尾"), input(image_id, "远程图改文字")];
        blocks_save_core(BlockOwner::Note, item.id, &blocks, &dir, &ctx).expect("保存必须成功");
        assert!(!folder.is_dir(), "远端图降级后必须释放文件夹");
    }

    #[test]
    fn blocks_purge_deleted_releases_image_folder() {
        // FIX017.11：软删除墓碑在 purge 前保留文件，purge 后释放。
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = todo_add_core("带图清理", &ctx).expect("合法文本必须成功");
        let (text_id, folder) = {
            let storage = ctx.lock_storage().expect("锁必须可用");
            let base = storage
                .set_blocks(BlockOwner::Note, &dir, item.id, &[text_block("文字")])
                .expect("写块必须成功");
            let with_img = storage
                .add_block_image(
                    BlockOwner::Note,
                    &dir,
                    item.id,
                    base[0].id,
                    "",
                    "",
                    &fixture_png(),
                    None,
                    "261024000002",
                )
                .expect("插图必须成功");
            let rel = with_img
                .iter()
                .find(|b| b.kind == BlockKind::Image)
                .and_then(|b| b.image_file.clone())
                .expect("图块必须有文件");
            let folder = dir
                .join(rel.rsplit_once('/').expect("含子目录").0)
                .to_path_buf();
            let text_id = with_img
                .iter()
                .find(|b| b.kind == BlockKind::Text)
                .expect("必须留文本块")
                .id;
            (text_id, folder)
        };
        let blocks = [input(text_id, "软删除后先留文件")];
        blocks_save_core(BlockOwner::Note, item.id, &blocks, &dir, &ctx).expect("保存必须成功");
        assert!(folder.is_dir(), "软删除墓碑仍引用 → 文件先留");
        blocks_purge_deleted_core(BlockOwner::Note, item.id, &dir, &ctx).expect("purge 必须成功");
        assert!(!folder.is_dir(), "purge 后必须释放文件夹");
    }

    #[test]
    fn rename_roundtrip_and_validation() {
        let ctx = test_context();
        let item = todo_add_core("旧名", &ctx).expect("合法文本必须成功");
        let renamed = todo_rename_core(item.id, " 新名 ", &ctx).expect("改名必须成功");
        assert_eq!(renamed.text, "新名", "rename 走 trim 存储语义");
        let err = todo_rename_core(item.id, "", &ctx).expect_err("空文本必须被拒");
        assert!(matches!(err, CommandError::Todo(_)));
    }

    #[test]
    fn add_trims_surrounding_whitespace() {
        // FIX003.10：add 与 rename 同规 trim 落库
        let ctx = test_context();
        let item = todo_add_core("  任务一  ", &ctx).expect("合法文本必须成功");
        assert_eq!(item.text, "任务一", "add 走 trim 存储语义");
    }

    #[test]
    fn list_attaches_age_level_from_storage_clock() {
        // 可变时钟真断言（FIX003.10）：建行于 T0 → 拨至 +25h 断言 Yellow → 拨至
        // +49h 断言 Red（命令层龄期裁决全链，替代旧恒 None 弱断言）
        let t0 = 1_700_000_000_000i64;
        let clock = Arc::new(std::sync::atomic::AtomicI64::new(t0));
        let ctx = AppContext {
            storage: Mutex::new(
                Storage::open_in_memory_with_now(Arc::new({
                    let clock = Arc::clone(&clock);
                    move || clock.load(std::sync::atomic::Ordering::SeqCst)
                }))
                .expect("内存库必须可开"),
            ),
            settings: Mutex::new(crate::settings::WindowSettings::default()),
        };
        let item = todo_add_core("老任务", &ctx).expect("合法文本必须成功");
        let hour = 3_600_000i64;
        clock.store(t0 + 25 * hour, std::sync::atomic::Ordering::SeqCst);
        let view = todo_list_core(&ctx).expect("读命令必须成功");
        assert_eq!(view[0].age_level, AgeLevel::Yellow, "超 24h 升 Yellow");
        clock.store(t0 + 49 * hour, std::sync::atomic::Ordering::SeqCst);
        let view = todo_list_core(&ctx).expect("读命令必须成功");
        assert_eq!(view[0].age_level, AgeLevel::Red, "超 48h 升 Red");
        let _ = item;
    }

    #[test]
    fn archive_list_purges_expired_before_view() {
        // PATCH001：归档读路径回收全链——超期条目在出视图前已删，前端永无中间态
        let t0 = 1_700_000_000_000i64;
        let clock = Arc::new(std::sync::atomic::AtomicI64::new(t0));
        let ctx = AppContext {
            storage: Mutex::new(
                Storage::open_in_memory_with_now(Arc::new({
                    let clock = Arc::clone(&clock);
                    move || clock.load(std::sync::atomic::Ordering::SeqCst)
                }))
                .expect("内存库必须可开"),
            ),
            settings: Mutex::new(crate::settings::WindowSettings::default()),
        };
        let item = todo_add_core("老条目", &ctx).expect("合法文本必须成功");
        let dir = temp_images_dir();
        let folder = {
            let storage = ctx.lock_storage().expect("锁必须可用");
            let base = storage
                .set_blocks(BlockOwner::Note, &dir, item.id, &[text_block("文字")])
                .expect("写块必须成功");
            let with_img = storage
                .add_block_image(
                    BlockOwner::Note,
                    &dir,
                    item.id,
                    base[0].id,
                    "",
                    "",
                    &fixture_png(),
                    None,
                    "261024000003",
                )
                .expect("插图必须成功");
            let rel = with_img
                .iter()
                .find(|b| b.kind == BlockKind::Image)
                .and_then(|b| b.image_file.clone())
                .expect("图块必须有文件");
            dir.join(rel.rsplit_once('/').expect("含子目录").0)
        };
        todo_toggle_core(item.id, &ctx).expect("勾选必须成功"); // done_at = t0
        clock.store(
            t0 + crate::todo::ARCHIVE_RETENTION_MS + 1,
            std::sync::atomic::Ordering::SeqCst,
        );
        let view = todo_archive_list_core(&ctx, &dir).expect("归档读必须成功");
        assert!(view.is_empty(), "超期条目在出视图前已回收");
        assert!(!folder.is_dir(), "归档回收必须释放图片文件夹");
    }

    #[test]
    fn reorder_core_roundtrip_and_mismatch() {
        let ctx = test_context();
        let a = todo_add_core("甲", &ctx).expect("合法文本必须成功");
        let b = todo_add_core("乙", &ctx).expect("合法文本必须成功");
        let c = todo_add_core("丙", &ctx).expect("合法文本必须成功");
        todo_reorder_core(&[c.id, b.id, a.id], &ctx).expect("全量重排必须成功");
        let ids: Vec<i64> = todo_list_core(&ctx)
            .expect("读命令必须成功")
            .into_iter()
            .map(|v| v.item.id)
            .collect();
        assert_eq!(ids, vec![c.id, b.id, a.id]);
        // 部分集 / 幽灵 id：错误跨命令层可见
        assert!(todo_reorder_core(&[a.id], &ctx).is_err());
        assert!(todo_reorder_core(&[a.id, b.id, 99], &ctx).is_err());
    }

    #[test]
    fn blocks_save_roundtrip_for_note_owner() {
        // PL028：清单详情切到 blocks_* 后命令层往返（红点 / 视图 / 校验错误仍可见）
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = todo_add_core("任务", &ctx).expect("合法文本必须成功");
        let saved = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[input(0, "第一行"), input(0, "第二行")],
            &dir,
            &ctx,
        )
        .expect("保存必须成功");
        assert_eq!(saved.len(), 2);
        let view = todo_list_core(&ctx).expect("读命令必须成功");
        assert!(view[0].item.has_note, "有文本块 → has_note 亮");
        let listed =
            crate::commands::blocks::blocks_list_core(BlockOwner::Note, item.id, &dir, &ctx)
                .expect("读块必须成功");
        assert_eq!(listed.len(), 2);
    }

    #[test]
    fn note_image_paste_core_splits_blocks() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = todo_add_core("任务", &ctx).expect("合法文本必须成功");
        let saved = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[input(0, "前半后半")],
            &dir,
            &ctx,
        )
        .expect("保存必须成功");
        let captured = crate::clipboard_image::CapturedImage {
            bytes: fixture_png(),
            file_name: None,
        };
        let out = blocks_insert_image_core(
            BlockOwner::Note,
            item.id,
            saved[0].id,
            "前半",
            "后半",
            &captured,
            &dir,
            &ctx,
        )
        .expect("插图必须成功");
        let NotePasteOutcome::Image { blocks } = out else {
            panic!("必须命中图");
        };
        assert_eq!(blocks.len(), 3, "块变 3 个");
        assert_eq!(blocks[0].text, "前半");
        assert_eq!(blocks[2].text, "后半");
    }
}
