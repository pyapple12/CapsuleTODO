//! 多态块命令（PL028）：清单详情 / 气泡 / 白板三域共用的 `blocks_*` 命令族。
//! 业务在存储层（owner 双条件隔离），本层只做取数 / 校验单点 / 广播 / 剪贴板薄壳。
//! 原 `note_blocks_*` / `note_paste_*` / `note_fetch_pending_images` / `note_copy_selection` /
//! `note_open_image` / `note_reorder` / `note_blocks_purge_deleted` 全部退役，统一走
//! `blocks_*(ownerKind, ownerId, …)`；气泡捕获与白板共用同一套解析 / 降级 / pending 链。

use tauri::{Emitter, Manager, State};

use super::{AppContext, CommandError};
use crate::block::{validate_blocks, Block, BlockError, BlockKind, BlockOwner};
use crate::storage::{NewBlockSpec, NotePastePart};

/// 块视图（跨 IPC）：图块带**绝对路径**（前端 `convertFileSrc` 直用）；大图预览优先
#[derive(Debug, Clone, serde::Serialize)]
pub struct BlockView {
    /// 块唯一标识（本地新块在保存前为 0）
    pub id: i64,
    /// 块类型
    pub kind: BlockKind,
    /// 文本内容（图块恒空串）
    pub text: String,
    /// 图片绝对路径（图块专用；文本块 = None）——有 `preview.png` 时回预览（详情秒开）
    pub image_path: Option<String>,
}

/// 块保存入参（前端回传：id > 0 = 既有块、0 = 新块；图块文件信息在库内，无需回传）
#[derive(Debug, serde::Deserialize)]
pub struct BlockInput {
    /// 块 id（0 = 新块）
    pub id: i64,
    /// 块类型
    pub kind: BlockKind,
    /// 文本内容
    pub text: String,
}

/// 粘贴插图结果（跨 IPC）：命中图 → 新块列表（前端整体替换本地态）；未命中 → 回落文本粘贴
#[derive(Debug, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum NotePasteOutcome {
    /// 命中剪贴板图片并已插入
    Image { blocks: Vec<BlockView> },
    /// 剪贴板无图片（前端回落文本粘贴）
    NoImage,
}

/// 远端图后台任务：blockId = 占位文本块 id；url 已规范化
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingImageJob {
    /// 占位文本块 id
    pub block_id: i64,
    /// 规范化后的 http(s) URL
    pub url: String,
}

/// HTML 粘贴结果：outcome 立即回前端；pending 由前端随后启动后台下载
#[derive(Debug, serde::Serialize)]
pub struct PasteHtmlResult {
    /// 粘贴结果（占位块已入库）
    pub outcome: NotePasteOutcome,
    /// 待后台下载的远端图任务
    pub pending: Vec<PendingImageJob>,
}

/// 复制入参：文本块原文 + 图块 id（文件信息在库内，路径不过 IPC）
#[derive(Debug, serde::Deserialize)]
pub struct NoteCopyBlockInput {
    /// 块类型
    pub kind: BlockKind,
    /// 文本内容（图块恒空串）
    pub text: String,
    /// 块 id（图块取文件用；0 = 尚未落库 → 无图可带）
    pub block_id: i64,
}

/// 后台图片就绪事件（PL028 泛化 owner）：前端按 owner + blockId/url 校验后把占位替换为图块
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BlockImageReady {
    owner_kind: BlockOwner,
    owner_id: i64,
    block: BlockView,
    url: String,
}

/// 后台图片失败事件（PL028 泛化 owner）：前端把“下载中…”占位替换为 URL 文本
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BlockImageFailed {
    owner_kind: BlockOwner,
    owner_id: i64,
    block_id: i64,
    url: String,
}

/// 块 → 视图（解析绝对路径 + 预览优先）；三域共用
pub(crate) fn to_block_view(block: Block, images_dir: &std::path::Path) -> BlockView {
    let image_path = block.image_file.as_ref().map(|rel| {
        let abs = images_dir.join(rel);
        match abs.parent().map(|dir| dir.join("preview.png")) {
            Some(preview) if crate::storage::preview_is_usable(&preview) => {
                preview.to_string_lossy().into_owned()
            }
            _ => abs.to_string_lossy().into_owned(),
        }
    });
    BlockView {
        id: block.id,
        kind: block.kind,
        text: block.text,
        image_path,
    }
}

/// 解析图片目录（命令薄壳共用）
fn resolve_images_dir() -> Result<std::path::PathBuf, CommandError> {
    crate::paths::images_dir()
        .map_err(|err| CommandError::Storage(format!("图片目录解析失败：{err}")))
}

/// 读某 owner 的块列表（开板 / 白板按需拉，**不进清单载荷**）
#[tauri::command]
pub fn blocks_list(
    owner_kind: BlockOwner,
    owner_id: i64,
    ctx: State<'_, AppContext>,
) -> Result<Vec<BlockView>, CommandError> {
    let images_dir = resolve_images_dir()?;
    blocks_list_core(owner_kind, owner_id, &images_dir, &ctx)
}

/// blocks_list 核心实现：出块视图（预览优先）
pub fn blocks_list_core(
    owner: BlockOwner,
    owner_id: i64,
    images_dir: &std::path::Path,
    ctx: &AppContext,
) -> Result<Vec<BlockView>, CommandError> {
    let blocks = {
        let storage = ctx.lock_storage()?;
        storage.require_owner(owner, owner_id)?;
        storage.blocks(owner, owner_id)?
    };
    Ok(blocks
        .into_iter()
        .map(|b| to_block_view(b, images_dir))
        .collect())
}

/// 全量覆盖保存块（前端防抖后调用；note 保存后广播 todo-changed 刷新红点）
#[tauri::command]
pub fn blocks_save(
    window: tauri::Window,
    owner_kind: BlockOwner,
    owner_id: i64,
    blocks: Vec<BlockInput>,
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
) -> Result<Vec<BlockView>, CommandError> {
    let images_dir = resolve_images_dir()?;
    let saved = blocks_save_core(owner_kind, owner_id, &blocks, &images_dir, &ctx)?;
    match owner_kind {
        BlockOwner::Note => super::todo::emit_todo_changed(&window, &app),
        BlockOwner::Bubble => super::bubble::emit_bubble_changed(&app),
        BlockOwner::Board => {}
    }
    Ok(saved)
}

/// blocks_save 核心实现：不变量校验（单点在 block::validate_blocks）+ 差分落库
pub fn blocks_save_core(
    owner: BlockOwner,
    owner_id: i64,
    blocks: &[BlockInput],
    images_dir: &std::path::Path,
    ctx: &AppContext,
) -> Result<Vec<BlockView>, CommandError> {
    let model: Vec<Block> = blocks
        .iter()
        .map(|b| Block {
            id: b.id,
            kind: b.kind,
            text: b.text.clone(),
            image_file: None,
        })
        .collect();
    validate_blocks(&model)?;
    // FIX016.5：保存只收集待释放图片夹，锁外逐个复核释放。
    let (saved, folders) = {
        let storage = ctx.lock_storage()?;
        storage.set_blocks_collecting(owner, owner_id, &model)?
    };
    if !folders.is_empty() {
        match ctx.lock_storage() {
            Ok(storage) => {
                if let Err(err) =
                    storage.release_image_folders_if_unreferenced(owner, images_dir, &folders)
                {
                    crate::diag::warn_diag(&format!(
                        "块保存后图片释放失败（best-effort 不阻断）：{err}"
                    ));
                }
            }
            Err(err) => {
                crate::diag::warn_diag(&format!("块保存后图片复核锁失败（跳过释放）：{err}"));
            }
        }
    }
    Ok(saved
        .into_iter()
        .map(|b| to_block_view(b, images_dir))
        .collect())
}

/// 关板 / 切源收口：硬删该 owner 软删除的块并释放原图；无墓碑时零操作。
#[tauri::command]
pub fn blocks_purge_deleted(
    owner_kind: BlockOwner,
    owner_id: i64,
    ctx: State<'_, AppContext>,
) -> Result<(), CommandError> {
    let images_dir = resolve_images_dir()?;
    blocks_purge_deleted_core(owner_kind, owner_id, &images_dir, &ctx)
}

/// blocks_purge_deleted 核心实现（关板/启动共用的存储层收口）。
pub fn blocks_purge_deleted_core(
    owner: BlockOwner,
    owner_id: i64,
    images_dir: &std::path::Path,
    ctx: &AppContext,
) -> Result<(), CommandError> {
    // FIX016.5：事务内只收集待释放文件夹；锁外逐个复核释放。
    let folders = {
        let storage = ctx.lock_storage()?;
        let (_, folders) = storage.purge_deleted_blocks_collecting(Some(owner), Some(owner_id))?;
        folders
    };
    if !folders.is_empty() {
        match ctx.lock_storage() {
            Ok(storage) => {
                if let Err(err) =
                    storage.release_image_folders_mixed_if_unreferenced(images_dir, &folders)
                {
                    crate::diag::warn_diag(&format!(
                        "软删除图片释放失败（best-effort 不阻断）：{err}"
                    ));
                }
            }
            Err(err) => {
                crate::diag::warn_diag(&format!("软删除图片复核锁失败（跳过释放）：{err}"));
            }
        }
    }
    Ok(())
}

/// 粘贴插图（**唯一插图入口**）：命中剪贴板图片 → 落盘/复用 + 光标处切分插入 → 广播。
#[tauri::command]
pub async fn blocks_paste_image(
    window: tauri::Window,
    owner_kind: BlockOwner,
    owner_id: i64,
    block_id: i64,
    before: String,
    after: String,
    app: tauri::AppHandle,
) -> Result<NotePasteOutcome, CommandError> {
    let images_dir = resolve_images_dir()?;
    let task_app = app.clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let ctx = task_app.state::<AppContext>();
        blocks_paste_image_core(
            owner_kind,
            owner_id,
            block_id,
            &before,
            &after,
            &images_dir,
            &ctx,
        )
    })
    .await
    .map_err(|err| CommandError::Storage(format!("图片粘贴任务失败：{err}")))??;
    if matches!(outcome, NotePasteOutcome::Image { .. }) {
        emit_owner_changed(owner_kind, &window, &app);
    }
    Ok(outcome)
}

/// 剪贴板读取薄壳（不可注入直测）：无图 → `NoImage`（前端回落文本粘贴）
pub fn blocks_paste_image_core(
    owner: BlockOwner,
    owner_id: i64,
    block_id: i64,
    before: &str,
    after: &str,
    images_dir: &std::path::Path,
    ctx: &AppContext,
) -> Result<NotePasteOutcome, CommandError> {
    match crate::clipboard_image::read_clipboard_image() {
        Some(captured) => blocks_insert_image_core(
            owner, owner_id, block_id, before, after, &captured, images_dir, ctx,
        ),
        None => Ok(NotePasteOutcome::NoImage),
    }
}

/// 插图核心（**可注入字节直测**）：格式校验/预览 → 锁外准备文件 → 最终块集校验 →
/// 存储层写入/复用 + 切分插入。`before` / `after` 由前端按光标/选区本地切好。
#[allow(clippy::too_many_arguments)]
pub fn blocks_insert_image_core(
    owner: BlockOwner,
    owner_id: i64,
    block_id: i64,
    before: &str,
    after: &str,
    captured: &crate::clipboard_image::CapturedImage,
    images_dir: &std::path::Path,
    ctx: &AppContext,
) -> Result<NotePasteOutcome, CommandError> {
    // FIX017.12：一次解码同时完成校验+预览，避免 validate + preview 两次解码。
    let preview = crate::clipboard_image::prepare_image(&captured.bytes)?;
    let stamp = crate::util::local_stamp();
    let hash = crate::storage::fnv1a_hex(&captured.bytes);
    let existing = {
        let storage = ctx.lock_storage()?;
        storage.image_rel_by_hash(owner, &hash)?
    };
    // FIX017.5：同 hash 命中只补文件；未命中时锁外写，锁内只写 DB。
    let prepared = if let Some(rel) = existing.as_deref() {
        crate::storage::ensure_existing_note_image(
            images_dir,
            rel,
            &captured.bytes,
            preview.as_deref(),
        );
        None
    } else {
        Some(crate::storage::prepare_owner_image_file(
            owner,
            images_dir,
            &captured.bytes,
            captured.file_name.as_deref(),
            &stamp,
            preview.as_deref(),
        )?)
    };
    // FIX014.52：单图与 HTML 共用最终块集校验（块数 / 总长 / 换行 / 文本块 / 末块）。
    let image_part = Block {
        id: 0,
        kind: BlockKind::Image,
        text: String::new(),
        image_file: None,
    };
    let result = (|| -> Result<(Vec<Block>, bool), CommandError> {
        let storage = ctx.lock_storage()?;
        validate_final_blocks(
            &storage,
            owner,
            owner_id,
            block_id,
            before,
            after,
            std::slice::from_ref(&image_part),
        )?;
        // FIX017.5：锁外准备后必须二次复核 hash；并发粘贴若已落库，改用已有文件。
        let existing_now = storage.image_rel_by_hash(owner, &hash)?;
        let use_prepared = existing_now.is_none();
        let blocks = storage.add_block_image_prepared(
            owner,
            images_dir,
            owner_id,
            block_id,
            before,
            after,
            &captured.bytes,
            captured.file_name.as_deref(),
            &stamp,
            preview.as_deref(),
            if use_prepared {
                prepared.as_ref()
            } else {
                None
            },
            existing_now.as_deref(),
        )?;
        Ok((blocks, !use_prepared))
    })();
    let (blocks, used_existing) = match result {
        Ok(value) => value,
        Err(err) => {
            if let Some(prepared) = &prepared {
                crate::storage::cleanup_prepared_image(images_dir, prepared);
            }
            return Err(err);
        }
    };
    if used_existing {
        if let Some(prepared) = &prepared {
            crate::storage::cleanup_prepared_image(images_dir, prepared);
        }
    }
    Ok(NotePasteOutcome::Image {
        blocks: blocks
            .into_iter()
            .map(|b| to_block_view(b, images_dir))
            .collect(),
    })
}

/// 块重排（图块拖拽落点提交）→ 广播变更
#[tauri::command]
pub fn blocks_reorder(
    window: tauri::Window,
    owner_kind: BlockOwner,
    owner_id: i64,
    ids: Vec<i64>,
    app: tauri::AppHandle,
    ctx: State<'_, AppContext>,
) -> Result<(), CommandError> {
    blocks_reorder_core(owner_kind, owner_id, &ids, &ctx)?;
    emit_owner_changed(owner_kind, &window, &app);
    Ok(())
}

/// blocks_reorder 核心实现：透传 storage.reorder_blocks（集合一致性校验在存储层）
pub fn blocks_reorder_core(
    owner: BlockOwner,
    owner_id: i64,
    ids: &[i64],
    ctx: &AppContext,
) -> Result<(), CommandError> {
    let storage = ctx.lock_storage()?;
    Ok(storage.reorder_blocks(owner, owner_id, ids)?)
}

/// 双击图块 → 系统默认程序打开**原图**（跳过预览）
#[tauri::command]
pub async fn blocks_open_image(
    owner_kind: BlockOwner,
    owner_id: i64,
    block_id: i64,
    ctx: State<'_, AppContext>,
) -> Result<(), CommandError> {
    let images_dir = resolve_images_dir()?;
    let abs = blocks_open_image_path_core(owner_kind, owner_id, block_id, &images_dir, &ctx)?;
    // FIX015.6：ShellExecuteW 不持 storage 锁；锁内只解析路径，外部进程调用移到阻塞线程。
    tauri::async_runtime::spawn_blocking(move || crate::util::open_path_with_default(&abs))
        .await
        .map_err(|err| CommandError::Todo(format!("打开原图任务失败：{err}")))?
        .map_err(CommandError::Todo)
}

/// blocks_open_image 的路径解析核心：锁内只读块并校验文件存在，返回原图绝对路径。
pub fn blocks_open_image_path_core(
    owner: BlockOwner,
    owner_id: i64,
    block_id: i64,
    images_dir: &std::path::Path,
    ctx: &AppContext,
) -> Result<std::path::PathBuf, CommandError> {
    blocks_open_image_path_core_with(owner, owner_id, block_id, images_dir, ctx, |path| {
        path.is_file()
    })
}

/// FIX018.20：原图路径检查的可注入版本；生产传 `Path::is_file`。
fn blocks_open_image_path_core_with<F>(
    owner: BlockOwner,
    owner_id: i64,
    block_id: i64,
    images_dir: &std::path::Path,
    ctx: &AppContext,
    exists: F,
) -> Result<std::path::PathBuf, CommandError>
where
    F: FnOnce(&std::path::Path) -> bool,
{
    // FIX018.20：锁内只取 rel，文件检查在出锁后做。
    let rel = {
        let storage = ctx.lock_storage()?;
        let block = storage.get_block(owner, owner_id, block_id)?;
        block
            .image_file
            .ok_or_else(|| CommandError::Todo("该块不是图片块".to_string()))?
    };
    let abs = images_dir.join(&rel);
    if !exists(&abs) {
        return Err(CommandError::Todo("图片文件已移动或删除".to_string()));
    }
    Ok(abs)
}

// —— 复制选区 / 图块（纯文本 + CF_HTML + 首图三格式，一次写入剪贴板）——

/// CF_HTML 内联图体积上限（单张 / 合计）：超限的图降级为文本占位，**不阻断复制**
const COPY_INLINE_MAX_ONE: u64 = 3 * 1024 * 1024;
const COPY_INLINE_MAX_ALL: u64 = 8 * 1024 * 1024;

/// 落盘图片 → CF_HTML 内联 data URL 的 MIME（与落盘格式白名单一致；未知回落 PNG）
fn image_mime(name: &str) -> &'static str {
    match std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        _ => "image/png",
    }
}

/// HTML 文本转义（`&`/`<`/`>`/`"`）；换行由调用方转 `<br>`
fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// 首图三格式所需数据（PATCH002.71：**只解码一次**，PNG / DIB / DIBV5 全部同源）
pub struct NoteCopyFirstImage {
    /// PNG 注册格式载荷（源为 PNG 原样直通；其余按旧 `to_png` 同路径重编码）
    pub png: Vec<u8>,
    /// 已解码像素（行序 RGBA）
    pub rgba: (u32, u32, Vec<u8>),
}

/// 复制载荷（**锁外**构建的纯函数产出：CF_HTML + 纯文本 + 首图数据）
pub struct NoteCopyPayload {
    pub html: String,
    pub text: String,
    pub first: Option<NoteCopyFirstImage>,
}

/// 首图 → 三格式数据：**1 次解码**（PNG 源直通；其余解码后按旧口径重编码）
fn first_image_formats(bytes: &[u8]) -> Result<NoteCopyFirstImage, CommandError> {
    if crate::clipboard_image::image_extension(bytes).is_none() {
        return Err(CommandError::Clipboard("不支持的图片格式".to_string()));
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        let (w, h, rgba) = crate::clipboard_image::decode_to_rgba(bytes)
            .map_err(|err| CommandError::Clipboard(format!("图片解码失败：{err}")))?;
        return Ok(NoteCopyFirstImage {
            png: bytes.to_vec(),
            rgba: (w, h, rgba),
        });
    }
    let img = image::load_from_memory(bytes)
        .map_err(|err| CommandError::Clipboard(format!("图片解码失败：{err}")))?;
    let (w, h) = (img.width(), img.height());
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)
        .map_err(|err| CommandError::Clipboard(format!("图片转 PNG 失败：{err}")))?;
    Ok(NoteCopyFirstImage {
        png: out.into_inner(),
        rgba: (w, h, img.to_rgba8().into_raw()),
    })
}

/// 收集图块对应的图片相对路径（**锁内只此一步**；owner 域内校验块归属）
pub(crate) fn copy_image_rels(
    owner: BlockOwner,
    owner_id: i64,
    blocks: &[NoteCopyBlockInput],
    storage: &crate::storage::Storage,
) -> Vec<Option<String>> {
    blocks
        .iter()
        .map(|block| {
            if !matches!(block.kind, BlockKind::Image) || block.block_id <= 0 {
                return None;
            }
            storage
                .get_block(owner, owner_id, block.block_id)
                .ok()
                .filter(|b| b.kind == BlockKind::Image)
                .and_then(|b| b.image_file)
        })
        .collect()
}

/// 构建复制载荷（**入参自带块集与图块路径、不读剪贴板、不持库 → 可直测**）：
/// 拼纯文本 + CF_HTML（应用内图**内联 base64 data URL**，超上限降级占位）+ 首图三格式数据。
/// 图块文件缺失 → 该图降级占位，不中断整体复制
pub fn copy_payload(
    blocks: &[NoteCopyBlockInput],
    rels: &[Option<String>],
    images_dir: &std::path::Path,
) -> Result<NoteCopyPayload, CommandError> {
    use base64::Engine as _;
    let mut texts: Vec<String> = Vec::new();
    let mut htmls: Vec<String> = Vec::new();
    let mut first: Option<NoteCopyFirstImage> = None;
    let mut inline_total: u64 = 0;
    for (i, block) in blocks.iter().enumerate() {
        if matches!(block.kind, BlockKind::Text) {
            texts.push(block.text.clone());
            htmls.push(escape_html(&block.text).replace('\n', "<br>"));
            continue;
        }
        texts.push(crate::storage::DEGRADED_IMAGE_TEXT.to_string());
        let Some(rel) = rels.get(i).and_then(|rel| rel.as_deref()) else {
            htmls.push(crate::storage::DEGRADED_IMAGE_TEXT.to_string());
            continue;
        };
        let abs = images_dir.join(rel);
        let Ok(bytes) = std::fs::read(&abs) else {
            htmls.push(crate::storage::DEGRADED_IMAGE_TEXT.to_string()); // 文件缺失 → 占位，不中断整体复制
            continue;
        };
        if first.is_none() {
            // FIX015.14：首图坏只降级该图，不把整条复制（文本/HTML）一起报错。
            match first_image_formats(&bytes) {
                Ok(image) => first = Some(image),
                Err(err) => {
                    crate::diag::warn_diag(&format!("复制首图解码失败（降级占位）：{err}"));
                    htmls.push(crate::storage::DEGRADED_IMAGE_TEXT.to_string());
                    continue;
                }
            }
        }
        let len = bytes.len() as u64;
        if len > COPY_INLINE_MAX_ONE || inline_total + len > COPY_INLINE_MAX_ALL {
            htmls.push(crate::storage::DEGRADED_IMAGE_TEXT.to_string()); // 超限降级（免剪贴板爆量）
            continue;
        }
        inline_total += len;
        let name = abs
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("image.png");
        htmls.push(format!(
            "<img src=\"data:{};base64,{}\" alt=\"图片\">",
            image_mime(name),
            base64::engine::general_purpose::STANDARD.encode(&bytes)
        ));
    }
    Ok(NoteCopyPayload {
        html: crate::clipboard_image::build_cf_html(&htmls.join("<br>")),
        text: texts.join("\n"),
        first,
    })
}

/// 复制串行锁（PATCH002.71：异步化后两次复制并发会抢剪贴板，串行化保证后一次完整覆盖）
static COPY_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 复制选区 / 图块到系统剪贴板（**锁外构建 + 阻塞线程写剪贴板**）
#[tauri::command]
pub async fn blocks_copy_selection(
    owner_kind: BlockOwner,
    owner_id: i64,
    blocks: Vec<NoteCopyBlockInput>,
    ctx: State<'_, AppContext>,
) -> Result<(), CommandError> {
    let images_dir = resolve_images_dir()?;
    // 锁内只收集图块文件（毫秒级）；`MutexGuard` 不是 Send ⇒ 必须出锁再 await
    let rels = {
        let storage = ctx.lock_storage()?;
        copy_image_rels(owner_kind, owner_id, &blocks, &storage)
    };
    tauri::async_runtime::spawn_blocking(move || {
        let _serial = match COPY_SERIAL.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(), // 中毒恢复取值（复制不携状态，安全）
        };
        let NoteCopyPayload { html, text, first } = copy_payload(&blocks, &rels, &images_dir)?;
        let (png, pixels) = match first {
            Some(image) => (Some(image.png), Some(image.rgba)),
            None => (None, None),
        };
        crate::clipboard_image::write_clipboard_rich_with_pixels(
            &html,
            png.as_deref(),
            pixels,
            &text,
        )
        .map_err(|err| CommandError::Clipboard(format!("写入剪贴板失败：{err}")))
    })
    .await
    .map_err(|err| CommandError::Clipboard(format!("复制任务失败：{err}")))?
}

// —— 粘贴含图 HTML（CF_HTML 多图 → 文本块 / 图块按原序插入）——

/// `data:` 图体积上限（超限降级为文本链接，不阻断其余段）
const PASTE_HTML_MAX_ONE: usize = 10 * 1024 * 1024;

/// 与 parts 对齐的图片落点（None = 文本/远端占位）
type PreparedPartImages = Vec<Option<(String, String)>>;
/// HTML 粘贴插入结果（新块列表 / 与 parts 同序块 id / 最终图片落点）
type HtmlPasteInsert = (Vec<Block>, Vec<i64>, PreparedPartImages);

/// 粘贴含图 HTML（base64 解码 / 落盘 / 预览移到阻塞线程，不冻结 UI）
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn blocks_paste_html(
    window: tauri::Window,
    owner_kind: BlockOwner,
    owner_id: i64,
    block_id: i64,
    before: String,
    after: String,
    html: String,
    app: tauri::AppHandle,
) -> Result<PasteHtmlResult, CommandError> {
    let images_dir = resolve_images_dir()?;
    let task_app = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let ctx = task_app.state::<AppContext>();
        blocks_paste_html_core(
            owner_kind,
            owner_id,
            block_id,
            &before,
            &after,
            &html,
            &images_dir,
            &ctx,
        )
    })
    .await
    .map_err(|err| CommandError::Storage(format!("HTML 粘贴任务失败：{err}")))??;
    if matches!(result.outcome, NotePasteOutcome::Image { .. }) {
        emit_owner_changed(owner_kind, &window, &app);
    }
    Ok(result)
}

/// 构造粘贴后的最终块集并校验（FIX014.6 / FIX014.52 / PL028）：只读查询，不落盘、
/// 不写库。`parts` 只描述块类型与文本（图块不带字节）；单图与 HTML 两条路径共用。
fn validate_final_blocks(
    storage: &crate::storage::Storage,
    owner: BlockOwner,
    owner_id: i64,
    block_id: i64,
    before: &str,
    after: &str,
    parts: &[Block],
) -> Result<(), CommandError> {
    // 保留 FIX014.48 的入口约束：before/after 本身也不得带换行（即使会被 trim 掉）。
    if before.contains(['\n', '\r']) || after.contains(['\n', '\r']) {
        return Err(CommandError::Todo(
            BlockError::NewlineInTextBlock.to_string(),
        ));
    }
    let current = storage.blocks(owner, owner_id)?;
    let index = current
        .iter()
        .position(|block| block.id == block_id)
        .ok_or_else(|| CommandError::Storage(format!("目标块不存在：{block_id}")))?;
    // FIX020.1：pending 占位不可拆分；预览按“原占位保留 + 新内容整段前/后插”构造。
    if storage.pending_image_target(owner, owner_id, block_id)? {
        let insert_before = before.trim().is_empty();
        let target = current[index].clone();
        let mut final_blocks: Vec<Block> = current[..index].to_vec();
        if insert_before {
            final_blocks.extend(parts.iter().map(clone_blank_part));
            final_blocks.push(target.clone());
        } else {
            final_blocks.push(target.clone());
            final_blocks.extend(parts.iter().map(clone_blank_part));
        }
        final_blocks.extend_from_slice(&current[index + 1..]);
        // 原占位升级为图块后若没有其他文本块，按存储层同一口径补空文本块。
        if !final_blocks
            .iter()
            .any(|block| block.kind == BlockKind::Text && block.id != target.id)
        {
            final_blocks.push(Block {
                id: 0,
                kind: BlockKind::Text,
                text: String::new(),
                image_file: None,
            });
        }
        if final_blocks
            .last()
            .is_some_and(|block| block.kind == BlockKind::Image)
        {
            final_blocks.push(Block {
                id: 0,
                kind: BlockKind::Text,
                text: String::new(),
                image_file: None,
            });
        }
        return validate_blocks(&final_blocks).map_err(|err| CommandError::Todo(err.to_string()));
    }
    let follows = current.len().saturating_sub(index + 1);
    let keep_before = !before.trim().is_empty();
    let keep_after = !after.trim().is_empty();
    let last_is_image = parts
        .last()
        .is_some_and(|block| block.kind == BlockKind::Image);

    let mut final_blocks: Vec<Block> = current[..index].to_vec();
    if keep_before {
        final_blocks.push(Block {
            id: 0,
            kind: BlockKind::Text,
            text: before.to_string(),
            image_file: None,
        });
    }
    final_blocks.extend(parts.iter().map(clone_blank_part));
    if keep_after {
        final_blocks.push(Block {
            id: 0,
            kind: BlockKind::Text,
            text: after.to_string(),
            image_file: None,
        });
    }
    if !keep_after && follows == 0 && last_is_image {
        final_blocks.push(Block {
            id: 0,
            kind: BlockKind::Text,
            text: String::new(),
            image_file: None,
        });
    }
    final_blocks.extend_from_slice(&current[index + 1..]);
    // 存储层在结果无文本块时于末尾补空块；校验按同一口径兜底。
    if !final_blocks.iter().any(|b| b.kind == BlockKind::Text) {
        final_blocks.push(Block {
            id: 0,
            kind: BlockKind::Text,
            text: String::new(),
            image_file: None,
        });
    }
    validate_blocks(&final_blocks).map_err(|err| CommandError::Todo(err.to_string()))
}

/// 复制入参块为“无 id 预览块”（最终块集校验用；图块不带文件字节）
fn clone_blank_part(part: &Block) -> Block {
    Block {
        id: 0,
        kind: part.kind,
        text: part.text.clone(),
        image_file: None,
    }
}

/// HTML → 段落/图片/远端占位段（note 粘贴与气泡捕获共用）：`data:` 直解入库；
/// http(s) 图先落 `🖼 …` 占位 + 返回 pending 任务；其他 scheme / 相对路径降级文本。
/// 段落内残留换行按行再切（块不变量：文本段无换行）。返回与 parts 对齐的预览。
pub(crate) fn html_parts(html: &str) -> (Vec<NotePastePart>, Vec<Option<Vec<u8>>>) {
    let mut parts: Vec<NotePastePart> = Vec::new();
    let mut previews: Vec<Option<Vec<u8>>> = Vec::new();
    for part in crate::html_paste::parse(crate::html_paste::cf_html_fragment(html)) {
        match part {
            crate::html_paste::HtmlPart::Text(text) => {
                for line in text.split('\n') {
                    // FIX015.23：只判空，不 trim；保留行首缩进与行尾空格。
                    let line = line.trim_end_matches('\r');
                    if !line.trim().is_empty() {
                        parts.push(NotePastePart::Text(line.to_string()));
                        previews.push(None);
                    }
                }
            }
            crate::html_paste::HtmlPart::Image(src) => {
                if let Some((bytes, orig_name)) = decode_data_url(&src) {
                    if bytes.len() <= PASTE_HTML_MAX_ONE {
                        // FIX017.12：一次解码同时完成校验+预览。
                        match crate::clipboard_image::prepare_image(&bytes) {
                            Ok(preview) => {
                                parts.push(NotePastePart::Image { bytes, orig_name });
                                previews.push(preview);
                            }
                            Err(_) => {
                                // data: 解码失败 / 非法字节（SVG、截断 PNG…）→ 短占位
                                parts.push(NotePastePart::Text(paste_fallback_text(&src)));
                                previews.push(None);
                            }
                        }
                    } else {
                        // data: 超限 → 短占位
                        parts.push(NotePastePart::Text(paste_fallback_text(&src)));
                        previews.push(None);
                    }
                    continue;
                }
                match crate::image_fetch::normalize_url(&src) {
                    Some(url) => {
                        parts.push(NotePastePart::PendingImage { url });
                        previews.push(None);
                    }
                    // 其他 scheme / 相对路径 / 非法 URL → 原样文本链接
                    None => {
                        parts.push(NotePastePart::Text(paste_fallback_text(&src)));
                        previews.push(None);
                    }
                }
            }
        }
    }
    (parts, previews)
}

/// 粘贴核心（**不读剪贴板、不联网 → 可直测**）：HTML → 片段序列 → 多段插入。
#[allow(clippy::too_many_arguments)]
pub fn blocks_paste_html_core(
    owner: BlockOwner,
    owner_id: i64,
    block_id: i64,
    before: &str,
    after: &str,
    html: &str,
    images_dir: &std::path::Path,
    ctx: &AppContext,
) -> Result<PasteHtmlResult, CommandError> {
    let (parts, previews) = html_parts(html);
    if parts.is_empty() {
        return Ok(PasteHtmlResult {
            outcome: NotePasteOutcome::NoImage,
            pending: Vec::new(),
        });
    }
    let stamp = crate::util::local_stamp();
    let preview_parts: Vec<Block> = parts.iter().map(part_preview_block).collect();
    // FIX017.5：锁内只做最终块集校验与已有 hash 查询；文件写在锁外。
    let mut existing: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    {
        let storage = ctx.lock_storage()?;
        validate_final_blocks(
            &storage,
            owner,
            owner_id,
            block_id,
            before,
            after,
            &preview_parts,
        )?;
        for part in &parts {
            if let NotePastePart::Image { bytes, .. } = part {
                let hash = crate::storage::fnv1a_hex(bytes);
                if let Some(rel) = storage.image_rel_by_hash(owner, &hash)? {
                    existing.insert(hash, rel);
                }
            }
        }
    }
    let (images, prepared) = crate::storage::prepare_block_parts_files(
        owner, images_dir, &parts, &stamp, &previews, &existing,
    )?;
    let result = (|| -> Result<HtmlPasteInsert, CommandError> {
        let storage = ctx.lock_storage()?;
        // FIX017.5：锁外准备后二次复核 hash；并发粘贴若已落库，改用已有文件。
        let mut final_images = images.clone();
        for (i, part) in parts.iter().enumerate() {
            if let NotePastePart::Image { bytes, .. } = part {
                let hash = crate::storage::fnv1a_hex(bytes);
                if let Some(rel) = storage.image_rel_by_hash(owner, &hash)? {
                    let current = final_images
                        .get(i)
                        .and_then(|value| value.as_ref())
                        .map(|(_, rel)| rel.as_str());
                    if current != Some(rel.as_str()) {
                        final_images[i] = Some((hash, rel));
                    }
                }
            }
        }
        validate_final_blocks(
            &storage,
            owner,
            owner_id,
            block_id,
            before,
            after,
            &preview_parts,
        )?;
        let (blocks, part_ids) = storage.insert_block_parts_prepared(
            owner,
            images_dir,
            owner_id,
            block_id,
            before,
            after,
            &parts,
            &stamp,
            &previews,
            Some(&final_images),
        )?;
        Ok((blocks, part_ids, final_images))
    })();
    let (blocks, part_ids, final_images) = match result {
        Ok(value) => value,
        Err(err) => {
            crate::storage::cleanup_prepared_images(images_dir, &prepared);
            return Err(err);
        }
    };
    for file in &prepared {
        if !final_images
            .iter()
            .flatten()
            .any(|(_, rel)| rel == &file.rel)
        {
            crate::storage::cleanup_prepared_image(images_dir, file);
        }
    }
    let pending = parts
        .iter()
        .zip(part_ids)
        .filter_map(|(part, block_id)| match part {
            NotePastePart::PendingImage { url } => Some(PendingImageJob {
                block_id,
                url: url.clone(),
            }),
            _ => None,
        })
        .collect();
    Ok(PasteHtmlResult {
        outcome: NotePasteOutcome::Image {
            blocks: blocks
                .into_iter()
                .map(|b| to_block_view(b, images_dir))
                .collect(),
        },
        pending,
    })
}

/// 片段 → 无 id 预览块（图段/待下载段按图块算：升级后不能再占文本块名额）
fn part_preview_block(part: &NotePastePart) -> Block {
    match part {
        NotePastePart::Text(text) => Block {
            id: 0,
            kind: BlockKind::Text,
            text: text.clone(),
            image_file: None,
        },
        NotePastePart::Image { .. } | NotePastePart::PendingImage { .. } => Block {
            id: 0,
            kind: BlockKind::Image,
            text: String::new(),
            image_file: None,
        },
    }
}

/// 启动远端图后台下载：**立即返回**，不阻塞粘贴请求。每张成功/失败各发一个事件。
#[tauri::command]
pub async fn blocks_fetch_pending_images(
    owner_kind: BlockOwner,
    owner_id: i64,
    jobs: Vec<PendingImageJob>,
    app: tauri::AppHandle,
) -> Result<(), CommandError> {
    if jobs.is_empty() {
        return Ok(());
    }
    let images_dir = resolve_images_dir()?;
    start_pending_image_jobs(&app, owner_kind, owner_id, jobs, images_dir);
    Ok(())
}

/// 启动后台下载（命令与气泡捕获共用）：只接规范化 http(s)，上限沿块数上限。
pub(crate) fn start_pending_image_jobs(
    app: &tauri::AppHandle,
    owner: BlockOwner,
    owner_id: i64,
    jobs: Vec<PendingImageJob>,
    images_dir: std::path::PathBuf,
) {
    let jobs: Vec<PendingImageJob> = jobs
        .into_iter()
        .filter_map(|mut job| {
            let normalized = crate::image_fetch::normalize_url(&job.url)?;
            job.url = normalized;
            Some(job)
        })
        .take(crate::block::MAX_BLOCKS)
        .collect();
    if jobs.is_empty() {
        return;
    }
    let app = app.clone();
    // 后台任务脱离命令生命周期；JoinHandle 丢弃不取消任务
    std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
        run_pending_image_jobs(app, owner, owner_id, jobs, images_dir);
    }));
}

/// 后台任务主体：并发取图（模块内限 4/10s/10MB/20s/50MB）→ 逐张条件更新 → 发事件。
/// **失败一律降级**：能更新库就把占位换成 URL；库锁失败也发失败事件，让前端先降级、
/// 下一次保存再落库（不把“下载中…”永久留在板上）。
fn run_pending_image_jobs(
    app: tauri::AppHandle,
    owner: BlockOwner,
    owner_id: i64,
    jobs: Vec<PendingImageJob>,
    images_dir: std::path::PathBuf,
) {
    let urls: Vec<String> = jobs.iter().map(|job| job.url.clone()).collect();
    let fetched = crate::image_fetch::fetch_all(&urls);
    let stamp = crate::util::local_stamp();
    let ctx = app.state::<AppContext>();

    for (job, result) in jobs.into_iter().zip(fetched) {
        let bytes = match result {
            Ok(bytes) => bytes,
            Err(err) => {
                degrade_pending_image(
                    &app,
                    ctx.inner(),
                    owner,
                    owner_id,
                    &job,
                    &format!("下载失败：{err}"),
                );
                continue;
            }
        };
        if bytes.len() > crate::image_fetch::MAX_IMAGE_BYTES {
            degrade_pending_image(
                &app,
                ctx.inner(),
                owner,
                owner_id,
                &job,
                "下载图片超过单张上限",
            );
            continue;
        }
        let Some(ext) = crate::clipboard_image::image_extension(&bytes) else {
            degrade_pending_image(
                &app,
                ctx.inner(),
                owner,
                owner_id,
                &job,
                "下载内容不是受支持图片",
            );
            continue;
        };
        // FIX017.12：一次解码同时完成校验+预览。
        let preview = match crate::clipboard_image::prepare_image(&bytes) {
            Ok(preview) => preview,
            Err(_) => {
                degrade_pending_image(&app, ctx.inner(), owner, owner_id, &job, "下载内容图片损坏");
                continue;
            }
        };
        let orig_name = format!("pasted.{ext}");
        let hash = crate::storage::fnv1a_hex(&bytes);
        // FIX017.5：先锁内确认占位仍匹配 + 查已有同 hash 图；已有则不重复落盘。
        let matches = match ctx.lock_storage() {
            Ok(storage) => storage.pending_image_matches(owner, owner_id, job.block_id, &job.url),
            Err(err) => {
                crate::diag::warn_diag(&format!("图片后台任务取库锁失败（{}）：{err}", job.url));
                emit_block_image_failed(&app, owner, owner_id, job.block_id, &job.url);
                continue;
            }
        };
        match matches {
            Ok(true) => {}
            Ok(false) => {
                // FIX020.1：占位已变化时条件降级命中则写回 URL，未命中至少落日志并发失败事件。
                degrade_pending_image(&app, ctx.inner(), owner, owner_id, &job, "占位已变化");
                continue;
            }
            Err(err) => {
                crate::diag::warn_diag(&format!("图片后台任务匹配占位失败（{}）：{err}", job.url));
                emit_block_image_failed(&app, owner, owner_id, job.block_id, &job.url);
                continue;
            }
        }
        let existing_rel = match ctx.lock_storage() {
            Ok(storage) => match storage.image_rel_by_hash(owner, &hash) {
                Ok(rel) => rel,
                Err(err) => {
                    crate::diag::warn_diag(&format!(
                        "图片后台任务查同 hash 失败（{}）：{err}",
                        job.url
                    ));
                    continue;
                }
            },
            Err(err) => {
                crate::diag::warn_diag(&format!("图片后台任务取库锁失败（{}）：{err}", job.url));
                emit_block_image_failed(&app, owner, owner_id, job.block_id, &job.url);
                continue;
            }
        };
        // FIX018.5：同 hash 已有行时仍要锁外补齐原图/预览，再交给 complete_pending。
        if let Some(rel) = existing_rel.as_deref() {
            crate::storage::ensure_existing_note_image(
                &images_dir,
                rel,
                &bytes,
                preview.as_deref(),
            );
        }
        let prepared = if existing_rel.is_some() {
            None
        } else {
            match crate::storage::prepare_owner_image_file(
                owner,
                &images_dir,
                &bytes,
                Some(orig_name.as_str()),
                &stamp,
                preview.as_deref(),
            ) {
                Ok(prepared) => Some(prepared),
                Err(err) => {
                    degrade_pending_image(
                        &app,
                        ctx.inner(),
                        owner,
                        owner_id,
                        &job,
                        &format!("落盘失败：{err}"),
                    );
                    continue;
                }
            }
        };
        let (outcome, used_existing) = match ctx.lock_storage() {
            Ok(storage) => match storage.image_rel_by_hash(owner, &hash) {
                // FIX017.5：锁外准备后二次复核；并发落库则改用已有文件。
                Ok(Some(rel)) => (
                    storage.complete_pending_image(
                        owner,
                        &images_dir,
                        owner_id,
                        job.block_id,
                        &job.url,
                        &bytes,
                        Some(orig_name.as_str()),
                        preview.as_deref(),
                        &stamp,
                        None,
                        Some(rel.as_str()),
                    ),
                    true,
                ),
                Ok(None) => (
                    storage.complete_pending_image(
                        owner,
                        &images_dir,
                        owner_id,
                        job.block_id,
                        &job.url,
                        &bytes,
                        Some(orig_name.as_str()),
                        preview.as_deref(),
                        &stamp,
                        prepared.as_ref(),
                        None,
                    ),
                    false,
                ),
                Err(err) => (Err(err), false),
            },
            Err(err) => {
                if let Some(prepared) = &prepared {
                    crate::storage::cleanup_prepared_image(&images_dir, prepared);
                }
                crate::diag::warn_diag(&format!("图片后台任务取库锁失败（{}）：{err}", job.url));
                // 库锁失败：先让前端降级，下一次保存再落库
                emit_block_image_failed(&app, owner, owner_id, job.block_id, &job.url);
                continue;
            }
        };
        if let Some(prepared) = &prepared {
            if used_existing || !matches!(outcome, Ok(Some(_))) {
                crate::storage::cleanup_prepared_image(&images_dir, prepared);
            }
        }
        match outcome {
            Ok(Some(block)) => {
                let view = to_block_view(block, &images_dir);
                if let Err(err) = app.emit(
                    "block-image-ready",
                    BlockImageReady {
                        owner_kind: owner,
                        owner_id,
                        block: view,
                        url: job.url.clone(),
                    },
                ) {
                    crate::diag::warn_diag(&format!("block-image-ready 广播失败：{err}"));
                }
                if owner == BlockOwner::Bubble {
                    super::bubble::emit_bubble_changed(&app);
                }
            }
            Ok(None) => {
                // 用户已编辑/删除占位 → 不覆盖；刚落下的文件由清扫回收
            }
            Err(err) => {
                crate::diag::warn_diag(&format!("图片后台落库失败（{}）：{err}", job.url));
                degrade_pending_image(&app, ctx.inner(), owner, owner_id, &job, "图片后台落库失败");
            }
        }
    }
}

/// 失败降级：占位文本 → URL（条件更新，用户已改则不动），并通知前端。
fn degrade_pending_image(
    app: &tauri::AppHandle,
    ctx: &AppContext,
    owner: BlockOwner,
    owner_id: i64,
    job: &PendingImageJob,
    reason: &str,
) {
    crate::diag::warn_diag(&format!("HTML 粘贴图片降级（{}）：{reason}", job.url));
    let updated = ctx
        .lock_storage()
        .ok()
        .and_then(|storage| {
            storage
                .fail_pending_image(owner, owner_id, job.block_id, &job.url)
                .ok()
        })
        .unwrap_or(false);
    // updated = false 可能是用户已编辑/已删除；前端会按本地文本是否为占位自判
    if !updated {
        crate::diag::warn_diag(&format!(
            "图片占位未降级（用户已编辑/删除或库不可用）：{}",
            job.url
        ));
    }
    emit_block_image_failed(app, owner, owner_id, job.block_id, &job.url);
    if owner == BlockOwner::Bubble {
        super::bubble::emit_bubble_changed(app);
    }
}

/// 失败事件（前端把“下载中…”占位替换为 URL 文本）
fn emit_block_image_failed(
    app: &tauri::AppHandle,
    owner: BlockOwner,
    owner_id: i64,
    block_id: i64,
    url: &str,
) {
    if let Err(err) = app.emit(
        "block-image-failed",
        BlockImageFailed {
            owner_kind: owner,
            owner_id,
            block_id,
            url: url.to_string(),
        },
    ) {
        crate::diag::warn_diag(&format!("block-image-failed 广播失败：{err}"));
    }
}

/// 图片段无法入块时的降级文案（PATCH002.46）：`data:` 载荷是 base64 巨串，落成文本块会变成
/// 一整块乱码 → 用短占位；其余（http(s)/相对路径）原样留作文本链接。
fn paste_fallback_text(src: &str) -> String {
    if src.starts_with("data:") {
        crate::storage::DEGRADED_IMAGE_TEXT.to_string()
    } else {
        src.to_string()
    }
}

/// `data:` URL → 字节 + 内层名提示（仅 `;base64,` 形态；其余形态 None）
fn decode_data_url(src: &str) -> Option<(Vec<u8>, Option<String>)> {
    use base64::Engine as _;
    let rest = src.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    if !meta.contains(";base64") {
        return None;
    }
    let mime = meta.split(';').next().unwrap_or("image/png");
    let ext = match mime {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        _ => "png",
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload.trim())
        .ok()?;
    Some((bytes, Some(format!("pasted.{ext}"))))
}

/// 按 owner 广播变更：note → todo-changed（红点/预览刷新）；bubble → bubble-changed。
fn emit_owner_changed(owner: BlockOwner, window: &tauri::Window, app: &tauri::AppHandle) {
    match owner {
        BlockOwner::Note => super::todo::emit_todo_changed(window, app),
        BlockOwner::Bubble => super::bubble::emit_bubble_changed(app),
        BlockOwner::Board => {}
    }
}

/// 把 HTML 片段转成气泡块规格（气泡捕获单点；图段文件由调用方预先准备）
pub(crate) fn specs_from_parts(
    parts: &[NotePastePart],
    images: &[Option<(String, String)>],
) -> Vec<NewBlockSpec> {
    parts
        .iter()
        .enumerate()
        .map(|(i, part)| match part {
            NotePastePart::Text(text) => NewBlockSpec::text(text),
            NotePastePart::Image { .. } => {
                let (hash, rel) = images
                    .get(i)
                    .and_then(|pair| pair.clone())
                    .unwrap_or_default();
                NewBlockSpec {
                    kind: BlockKind::Image,
                    text: String::new(),
                    image_hash: Some(hash),
                    image_file: Some(rel),
                    image_origin: Some("paste"),
                    source_url: None,
                }
            }
            NotePastePart::PendingImage { url } => NewBlockSpec {
                kind: BlockKind::Text,
                text: crate::storage::PENDING_IMAGE_TEXT.to_string(),
                image_hash: None,
                image_file: None,
                image_origin: None,
                source_url: Some(url.clone()),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::storage::Storage;

    /// 测试上下文：内存库（禁触真实用户数据）
    fn test_context() -> AppContext {
        AppContext {
            storage: Mutex::new(Storage::open_in_memory().expect("内存库必须可开")),
            settings: Mutex::new(crate::settings::WindowSettings::default()),
        }
    }

    /// 临时图片目录（禁触真实 data/images）
    fn temp_images_dir() -> crate::test_support::TempImagesDir {
        crate::test_support::TempImagesDir::new("capsule-todo-blocks-images")
    }

    fn input(id: i64, kind: BlockKind, text: &str) -> BlockInput {
        BlockInput {
            id,
            kind,
            text: text.to_string(),
        }
    }

    #[test]
    fn board_save_roundtrip_and_fixed_owner() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let saved = blocks_save_core(
            BlockOwner::Board,
            crate::block::BOARD_OWNER_ID,
            &[
                input(0, BlockKind::Text, "板一"),
                input(0, BlockKind::Text, "板二"),
            ],
            &dir,
            &ctx,
        )
        .expect("白板保存必须成功");
        assert_eq!(saved.len(), 2);
        let listed = blocks_list_core(BlockOwner::Board, crate::block::BOARD_OWNER_ID, &dir, &ctx)
            .expect("读板必须成功");
        assert_eq!(listed[0].text, "板一");
        // 白板单实例：非 1 号 owner 拒绝
        assert!(blocks_save_core(
            BlockOwner::Board,
            2,
            &[input(0, BlockKind::Text, "x")],
            &dir,
            &ctx
        )
        .is_err());
    }

    #[test]
    fn save_rejects_missing_text_block() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = crate::commands::todo::todo_add_core("任务", &ctx).expect("写清单");
        // 末块为图是编辑期中间态（前端保存点归一化），后端接受；
        // 但“整集无文本块”仍拒绝。
        let err = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[input(0, BlockKind::Image, "")],
            &dir,
            &ctx,
        )
        .expect_err("无文本块必须拒绝");
        assert!(matches!(err, CommandError::Todo(_)));
    }

    #[test]
    fn reorder_rejects_cross_owner_ids() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let note = crate::commands::todo::todo_add_core("甲", &ctx).expect("写清单");
        let bubble = crate::commands::bubble::bubble_capture_text_core("乙", &ctx)
            .expect("写气泡")
            .added_item();
        blocks_save_core(
            BlockOwner::Note,
            note.id,
            &[input(0, BlockKind::Text, "n")],
            &dir,
            &ctx,
        )
        .expect("note 写块");
        let bubble_block = {
            let storage = ctx.lock_storage().expect("锁");
            storage.blocks(BlockOwner::Bubble, bubble.id).expect("读块")[0].id
        };
        assert!(blocks_reorder_core(BlockOwner::Note, note.id, &[bubble_block], &ctx).is_err());
    }

    /// 清单任务夹具
    fn note_item(ctx: &AppContext) -> crate::todo::TodoItem {
        crate::commands::todo::todo_add_core("任务", ctx).expect("写清单")
    }

    /// 剪贴板图夹具（可注入字节直测）
    fn captured_png() -> crate::clipboard_image::CapturedImage {
        crate::clipboard_image::CapturedImage {
            bytes: {
                let img = image::RgbaImage::new(1, 1);
                let mut out = Vec::new();
                image::DynamicImage::ImageRgba8(img)
                    .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
                    .expect("编码 PNG");
                out
            },
            file_name: None,
        }
    }

    #[test]
    fn paste_image_splits_and_reuses_same_file() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = note_item(&ctx);
        let saved = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[input(0, BlockKind::Text, "前半后半")],
            &dir,
            &ctx,
        )
        .expect("保存");
        let captured = captured_png();
        let NotePasteOutcome::Image { blocks } = blocks_insert_image_core(
            BlockOwner::Note,
            item.id,
            saved[0].id,
            "前半",
            "后半",
            &captured,
            &dir,
            &ctx,
        )
        .expect("插图") else {
            panic!("必须命中图");
        };
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].text, "前半");
        assert_eq!(blocks[2].text, "后半");
        assert!(blocks[1].image_path.is_some());
        let NotePasteOutcome::Image { blocks: second } = blocks_insert_image_core(
            BlockOwner::Note,
            item.id,
            blocks[0].id,
            "",
            "",
            &captured,
            &dir,
            &ctx,
        )
        .expect("再插") else {
            panic!("必须命中图");
        };
        let paths: Vec<String> = second.iter().filter_map(|b| b.image_path.clone()).collect();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], paths[1], "同内容复用同一文件");
    }

    #[test]
    fn paste_image_keeps_exact_block_count_at_limit() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = note_item(&ctx);
        let inputs: Vec<BlockInput> = (0..(crate::block::MAX_BLOCKS - 1))
            .map(|_| input(0, BlockKind::Text, "字"))
            .collect();
        let saved =
            blocks_save_core(BlockOwner::Note, item.id, &inputs, &dir, &ctx).expect("99 块保存");
        let NotePasteOutcome::Image { blocks } = blocks_insert_image_core(
            BlockOwner::Note,
            item.id,
            saved[0].id,
            "",
            "",
            &captured_png(),
            &dir,
            &ctx,
        )
        .expect("99 块插图仍合法") else {
            panic!("必须命中图");
        };
        assert_eq!(blocks.len(), crate::block::MAX_BLOCKS - 1);
        assert_eq!(
            blocks.iter().filter(|b| b.image_path.is_some()).count(),
            1,
            "目标块顶替为图块"
        );
    }

    #[test]
    fn paste_html_keeps_exact_block_count_at_limit() {
        use base64::Engine as _;
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = note_item(&ctx);
        let inputs: Vec<BlockInput> = (0..(crate::block::MAX_BLOCKS - 1))
            .map(|_| input(0, BlockKind::Text, "字"))
            .collect();
        let saved =
            blocks_save_core(BlockOwner::Note, item.id, &inputs, &dir, &ctx).expect("99 块保存");
        let png = base64::engine::general_purpose::STANDARD.encode(captured_png().bytes);
        let html = format!("<img src=\"data:image/png;base64,{png}\">");
        let out = blocks_paste_html_core(
            BlockOwner::Note,
            item.id,
            saved[0].id,
            "",
            "",
            &html,
            &dir,
            &ctx,
        )
        .expect("99 块 HTML 仍合法");
        let NotePasteOutcome::Image { blocks } = out.outcome else {
            panic!("必须命中图");
        };
        assert_eq!(blocks.len(), crate::block::MAX_BLOCKS - 1);
    }

    #[test]
    fn paste_image_tail_blank_when_image_is_last() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = note_item(&ctx);
        let saved = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[input(0, BlockKind::Text, "原文")],
            &dir,
            &ctx,
        )
        .expect("保存");
        let NotePasteOutcome::Image { blocks } = blocks_insert_image_core(
            BlockOwner::Note,
            item.id,
            saved[0].id,
            "",
            "",
            &captured_png(),
            &dir,
            &ctx,
        )
        .expect("末图插图") else {
            panic!("必须命中图");
        };
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].kind, BlockKind::Image);
        assert_eq!(blocks[1].kind, BlockKind::Text);
        assert_eq!(blocks[1].text, "");
    }

    #[test]
    fn paste_image_rejects_overlong_final_blocks_without_db_change() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = note_item(&ctx);
        let saved = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[input(0, BlockKind::Text, "原文")],
            &dir,
            &ctx,
        )
        .expect("保存");
        let before = "字".repeat(crate::block::MAX_BLOCK_TEXT_LEN + 1);
        let err = blocks_insert_image_core(
            BlockOwner::Note,
            item.id,
            saved[0].id,
            &before,
            "",
            &captured_png(),
            &dir,
            &ctx,
        )
        .expect_err("最终文本超长必须拒绝");
        assert!(matches!(err, CommandError::Todo(_)));
        let blocks = blocks_list_core(BlockOwner::Note, item.id, &dir, &ctx).expect("读块");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].text, "原文", "拒绝后原内容不得被改动");
    }

    #[test]
    fn paste_image_rejects_newline_in_before_or_after() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = note_item(&ctx);
        let saved = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[input(0, BlockKind::Text, "原文")],
            &dir,
            &ctx,
        )
        .expect("保存");
        let captured = captured_png();
        assert!(blocks_insert_image_core(
            BlockOwner::Note,
            item.id,
            saved[0].id,
            "前\n段",
            "后",
            &captured,
            &dir,
            &ctx
        )
        .is_err());
        assert!(blocks_insert_image_core(
            BlockOwner::Note,
            item.id,
            saved[0].id,
            "前",
            "后\r段",
            &captured,
            &dir,
            &ctx
        )
        .is_err());
        assert_eq!(
            blocks_list_core(BlockOwner::Note, item.id, &dir, &ctx)
                .expect("读块")
                .len(),
            1
        );
    }

    #[test]
    fn paste_html_degrades_svg_without_aborting() {
        use base64::Engine as _;
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = note_item(&ctx);
        let saved = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[input(0, BlockKind::Text, "")],
            &dir,
            &ctx,
        )
        .expect("保存");
        let png = base64::engine::general_purpose::STANDARD.encode(captured_png().bytes);
        let svg = base64::engine::general_purpose::STANDARD
            .encode("<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>");
        let html = format!(
            "<p>前文</p><img src=\"data:image/svg+xml;base64,{svg}\">\
             <img src=\"data:image/png;base64,{png}\"><p>后文</p>"
        );
        let out = blocks_paste_html_core(
            BlockOwner::Note,
            item.id,
            saved[0].id,
            "",
            "",
            &html,
            &dir,
            &ctx,
        )
        .expect("含 SVG 不得整条失败");
        let NotePasteOutcome::Image { blocks } = out.outcome else {
            panic!("必须命中块集");
        };
        let texts: Vec<&str> = blocks.iter().map(|b| b.text.as_str()).collect();
        assert!(texts.contains(&"前文"));
        assert!(texts.contains(&"后文"));
        assert!(
            texts.contains(&crate::storage::DEGRADED_IMAGE_TEXT),
            "SVG 降级短占位"
        );
        assert!(blocks.iter().any(|b| b.image_path.is_some()));
    }

    #[test]
    fn paste_html_preserves_leading_spaces() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = note_item(&ctx);
        let saved = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[input(0, BlockKind::Text, "")],
            &dir,
            &ctx,
        )
        .expect("保存");
        let out = blocks_paste_html_core(
            BlockOwner::Note,
            item.id,
            saved[0].id,
            "",
            "",
            "<p>  缩进  </p>",
            &dir,
            &ctx,
        )
        .expect("带缩进 HTML");
        let NotePasteOutcome::Image { blocks } = out.outcome else {
            panic!("必须命中块集");
        };
        assert!(blocks
            .iter()
            .any(|b| b.kind == BlockKind::Text && b.text == "  缩进  "));
    }

    #[test]
    fn paste_html_rejects_overlong_before_write() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = note_item(&ctx);
        let saved = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[input(0, BlockKind::Text, "原文")],
            &dir,
            &ctx,
        )
        .expect("保存");
        let html = format!(
            "<p>{}</p>",
            "字".repeat(crate::block::MAX_BLOCK_TEXT_LEN + 1)
        );
        let err = blocks_paste_html_core(
            BlockOwner::Note,
            item.id,
            saved[0].id,
            "",
            "",
            &html,
            &dir,
            &ctx,
        )
        .expect_err("超长必须拒绝");
        assert!(matches!(err, CommandError::Todo(_)));
        let blocks = blocks_list_core(BlockOwner::Note, item.id, &dir, &ctx).expect("读块");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].text, "原文");
    }

    #[test]
    fn paste_html_returns_pending_jobs_without_network() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = note_item(&ctx);
        let saved = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[input(0, BlockKind::Text, "")],
            &dir,
            &ctx,
        )
        .expect("保存");
        let html = "<p>前</p><img src=\"https://example.com/a.png?x=1&amp;y=2\"><p>后</p>";
        let out = blocks_paste_html_core(
            BlockOwner::Note,
            item.id,
            saved[0].id,
            "",
            "",
            html,
            &dir,
            &ctx,
        )
        .expect("占位粘贴");
        assert_eq!(out.pending.len(), 1);
        assert_eq!(out.pending[0].url, "https://example.com/a.png?x=1&y=2");
        let NotePasteOutcome::Image { blocks } = out.outcome else {
            panic!("必须命中占位");
        };
        assert!(blocks.iter().any(
            |b| b.id == out.pending[0].block_id && b.text == crate::storage::PENDING_IMAGE_TEXT
        ));
        assert!(blocks.iter().any(|b| b.text == "前"));
        assert!(blocks.iter().any(|b| b.text == "后"));
    }

    #[test]
    fn paste_html_around_pending_keeps_original_block() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = note_item(&ctx);
        let saved = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[input(0, BlockKind::Text, "")],
            &dir,
            &ctx,
        )
        .expect("保存");
        let first = blocks_paste_html_core(
            BlockOwner::Note,
            item.id,
            saved[0].id,
            "",
            "",
            "<img src=\"https://example.com/pending.png\">",
            &dir,
            &ctx,
        )
        .expect("远端占位");
        let pending = first.pending.first().expect("应有 pending").clone();
        blocks_paste_html_core(
            BlockOwner::Note,
            item.id,
            pending.block_id,
            "",
            crate::storage::PENDING_IMAGE_TEXT,
            "<p>插入文本</p>",
            &dir,
            &ctx,
        )
        .expect("占位起点粘贴");
        let storage = ctx.lock_storage().expect("锁");
        assert!(storage
            .pending_image_matches(BlockOwner::Note, item.id, pending.block_id, &pending.url)
            .expect("匹配"));
        assert!(storage
            .blocks(BlockOwner::Note, item.id)
            .expect("读块")
            .iter()
            .any(|b| b.id == pending.block_id
                && b.kind == BlockKind::Text
                && b.text == crate::storage::PENDING_IMAGE_TEXT));
    }

    #[test]
    fn reorder_core_roundtrip_and_mismatch() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = note_item(&ctx);
        let saved = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[
                input(0, BlockKind::Text, "甲"),
                input(0, BlockKind::Text, "乙"),
            ],
            &dir,
            &ctx,
        )
        .expect("保存");
        let ids: Vec<i64> = saved.iter().map(|b| b.id).collect();
        blocks_reorder_core(BlockOwner::Note, item.id, &[ids[1], ids[0]], &ctx)
            .expect("重排必须成功");
        let listed = blocks_list_core(BlockOwner::Note, item.id, &dir, &ctx).expect("读块");
        assert_eq!(listed[0].text, "乙");
        assert!(blocks_reorder_core(BlockOwner::Note, item.id, &[ids[0]], &ctx).is_err());
    }

    #[test]
    fn open_image_rejects_text_block_and_missing() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = note_item(&ctx);
        let saved = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[input(0, BlockKind::Text, "文字")],
            &dir,
            &ctx,
        )
        .expect("保存");
        let err = blocks_open_image_path_core(BlockOwner::Note, item.id, saved[0].id, &dir, &ctx)
            .expect_err("文本块必须报错");
        assert!(matches!(err, CommandError::Todo(ref msg) if msg.contains("不是图片块")));
        assert!(blocks_open_image_path_core(BlockOwner::Note, item.id, 999, &dir, &ctx).is_err());
    }

    #[test]
    fn open_image_path_check_runs_after_storage_lock_released() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = note_item(&ctx);
        let saved = blocks_save_core(
            BlockOwner::Note,
            item.id,
            &[input(0, BlockKind::Text, "文字")],
            &dir,
            &ctx,
        )
        .expect("保存");
        let NotePasteOutcome::Image { blocks } = blocks_insert_image_core(
            BlockOwner::Note,
            item.id,
            saved[0].id,
            "",
            "",
            &captured_png(),
            &dir,
            &ctx,
        )
        .expect("插图") else {
            panic!("必须命中图");
        };
        let image_id = {
            let storage = ctx.lock_storage().expect("锁");
            storage
                .blocks(BlockOwner::Note, item.id)
                .expect("读块")
                .iter()
                .find(|b| b.kind == BlockKind::Image)
                .expect("图块")
                .id
        };
        let _ = blocks;
        let path = blocks_open_image_path_core_with(
            BlockOwner::Note,
            item.id,
            image_id,
            &dir,
            &ctx,
            |path| {
                assert!(
                    ctx.storage.try_lock().is_ok(),
                    "原图路径检查不得持有 storage 锁"
                );
                path.is_file()
            },
        )
        .expect("路径解析");
        assert!(path.is_file());
    }

    #[test]
    fn copy_payload_bad_first_image_degrades() {
        let dir = temp_images_dir();
        let sub = dir.join("note_bad_1");
        std::fs::create_dir_all(&sub).expect("子目录");
        let bad = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];
        std::fs::write(sub.join("bad.png"), bad).expect("写坏图");
        let blocks = [
            NoteCopyBlockInput {
                kind: BlockKind::Text,
                text: "文本仍要复制".to_string(),
                block_id: 0,
            },
            NoteCopyBlockInput {
                kind: BlockKind::Image,
                text: String::new(),
                block_id: 7,
            },
        ];
        let rels = [None, Some("note_bad_1/bad.png".to_string())];
        let payload = copy_payload(&blocks, &rels, &dir).expect("坏图不得阻断文本复制");
        assert!(payload.text.contains("文本仍要复制"));
        assert!(payload.first.is_none());
        assert!(payload.html.contains(crate::storage::DEGRADED_IMAGE_TEXT));
    }
}
