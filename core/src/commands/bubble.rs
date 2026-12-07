//! 气泡命令：捕获剪贴板/列表/复制回/删除/清空（操作即落库，单一事实源 = db）。
//! PL028 起气泡内容 = `blocks(owner_kind='bubble')` 块序列：捕获按 CF_HTML → 位图 →
//! 纯文本切块，整条签名去重；列表预览 = 首块派生 + 含图角标；详情只读（块命令在
//! commands/blocks.rs）。clipboard 读写留命令薄壳（不可注入直测），文本链路核心抽自由
//! 函数直测内存库。

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_clipboard_manager::ClipboardExt;

use super::blocks::{self, NoteCopyBlockInput, PendingImageJob};
use super::{AppContext, CommandError};
use crate::block::{validate_blocks, Block, BlockKind, BlockOwner};
use crate::bubble::{BubbleError, BubbleItem, BubbleSnapshot};
use crate::storage::{BubbleAddOutcome, NewBlockSpec};

/// 广播气泡变更（PL025.8.2：详情删除/清空后驱动气泡页列表重拉；emit 失败落日志不阻断）
pub(crate) fn emit_bubble_changed(app: &AppHandle) {
    if let Err(err) = app.emit("bubble-changed", ()) {
        crate::diag::warn_diag(&format!("bubble-changed 事件发送失败：{err}"));
    }
}

/// PL029：捕获返回的新条目预览按当前设置语言重派生（入库预览只用于上屏，
/// 不影响块数据）；duplicate 原样返回。
fn localize_capture_outcome(
    outcome: BubbleCaptureOutcome,
    ctx: &AppContext,
) -> Result<BubbleCaptureOutcome, CommandError> {
    let BubbleCaptureOutcome::Added { item } = outcome else {
        return Ok(BubbleCaptureOutcome::Duplicate);
    };
    let locale = {
        let settings = ctx.lock_settings()?;
        crate::locale::resolve(&settings.language)
    };
    let storage = ctx.lock_storage()?;
    let item = storage.get_bubble_with_locale(item.id, locale)?;
    Ok(BubbleCaptureOutcome::Added { item })
}

/// 捕获结果（跨 IPC，去重）：added 携带新条目；duplicate 供前端捕获钮切换
/// "重复捕获，无效！"占字态（热键路径静默）
#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BubbleCaptureOutcome {
    Added { item: BubbleItem },
    Duplicate,
}

impl BubbleCaptureOutcome {
    /// 测试辅助：取新增条目（Duplicate panic——调用方应先分支；生产路径一律 match）
    #[cfg(test)]
    pub fn added_item(self) -> BubbleItem {
        match self {
            BubbleCaptureOutcome::Added { item } => item,
            BubbleCaptureOutcome::Duplicate => panic!("气泡捕获意外重复"),
        }
    }
}

/// 纯文本按段落 / 换行切块（trim 后；空行跳过）；空内容 → 可见错误。
pub fn bubble_capture_text_core(
    text: &str,
    ctx: &AppContext,
) -> Result<BubbleCaptureOutcome, CommandError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(CommandError::Bubble(BubbleError::EmptyText.to_string()));
    }
    let specs: Vec<NewBlockSpec> = trimmed
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.trim().is_empty())
        .map(NewBlockSpec::text)
        .collect();
    if specs.is_empty() {
        return Err(CommandError::Bubble(BubbleError::EmptyText.to_string()));
    }
    let (outcome, _) = ingest_bubble_specs(specs, ctx)?;
    Ok(outcome)
}

/// 图片捕获核心（PL025 落盘化 / PL028 块化）：格式嗅探校验 + 落盘入库（整条签名去重）。
/// source = 'file' | 'screenshot'（由文件名推）。
pub fn bubble_capture_image_core(
    images_dir: &std::path::Path,
    captured: &crate::clipboard_image::CapturedImage,
    ctx: &AppContext,
) -> Result<BubbleCaptureOutcome, CommandError> {
    // FIX016.2 / FIX017.12：一次解码同时完成校验与预览。
    let preview = crate::clipboard_image::prepare_captured_image(&captured.bytes)?;
    let stamp = crate::util::local_stamp();
    let outcome = {
        let storage = ctx.lock_storage()?;
        storage.add_image_bubble_prepared(
            images_dir,
            &captured.bytes,
            captured.file_name.as_deref(),
            &stamp,
            preview.as_deref(),
            None,
        )?
    };
    match outcome {
        BubbleAddOutcome::Added(item) => Ok(BubbleCaptureOutcome::Added { item }),
        BubbleAddOutcome::Duplicate => {
            // FIX017.11：duplicate 不重复入库，但若已有气泡文件/预览损坏，按本次字节补建。
            let hash = crate::storage::fnv1a_hex(&captured.bytes);
            let rel = {
                let storage = ctx.lock_storage()?;
                storage.bubble_image_rel_by_hash(&hash)?
            };
            if let Some(rel) = rel {
                crate::storage::ensure_existing_bubble_image(
                    images_dir,
                    &rel,
                    &captured.bytes,
                    preview.as_deref(),
                );
            }
            Ok(BubbleCaptureOutcome::Duplicate)
        }
    }
}

/// HTML 捕获核心：解析 → 文件准备 → 整条签名去重 → 入库；返回 None 表示 HTML 无可用段
/// （调用方回落位图/纯文本）。`pending` 为已入库占位块的后台下载任务。
pub fn bubble_capture_html_core(
    html: &str,
    images_dir: &std::path::Path,
    ctx: &AppContext,
) -> Result<Option<(BubbleCaptureOutcome, Vec<PendingImageJob>)>, CommandError> {
    let (parts, previews) = blocks::html_parts(html);
    if parts.is_empty() {
        return Ok(None);
    }
    let stamp = crate::util::local_stamp();
    let mut existing: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    {
        let storage = ctx.lock_storage()?;
        for part in &parts {
            if let crate::storage::NotePastePart::Image { bytes, .. } = part {
                let hash = crate::storage::fnv1a_hex(bytes);
                if let Some(rel) = storage.image_rel_by_hash(BlockOwner::Bubble, &hash)? {
                    existing.insert(hash, rel);
                }
            }
        }
    }
    let (mut images, prepared) = crate::storage::prepare_block_parts_files(
        BlockOwner::Bubble,
        images_dir,
        &parts,
        &stamp,
        &previews,
        &existing,
    )?;
    // 锁外准备后二次复核 hash：并发捕获若已落库，改用已有文件（保持同内容一份文件）。
    {
        let storage = ctx.lock_storage()?;
        for (i, part) in parts.iter().enumerate() {
            if let crate::storage::NotePastePart::Image { bytes, .. } = part {
                let hash = crate::storage::fnv1a_hex(bytes);
                if let Some(rel) = storage.image_rel_by_hash(BlockOwner::Bubble, &hash)? {
                    let current = images
                        .get(i)
                        .and_then(|pair| pair.as_ref())
                        .map(|(_, rel)| rel.as_str());
                    if current != Some(rel.as_str()) {
                        images[i] = Some((hash, rel));
                    }
                }
            }
        }
    }
    let specs = blocks::specs_from_parts(&parts, &images);
    let result = ingest_bubble_specs(specs, ctx);
    match result {
        Ok((outcome, pending)) => {
            // 预生成但未被任何图块引用的文件（同 hash 并发命中 / 去重拒收）锁外回收。
            if matches!(outcome, BubbleCaptureOutcome::Duplicate) {
                crate::storage::cleanup_prepared_images(images_dir, &prepared);
            } else {
                let used: Vec<String> = images
                    .iter()
                    .flatten()
                    .map(|(_, rel)| rel.clone())
                    .collect();
                for file in &prepared {
                    if !used.contains(&file.rel) {
                        crate::storage::cleanup_prepared_image(images_dir, file);
                    }
                }
            }
            Ok(Some((outcome, pending)))
        }
        Err(err) => {
            crate::storage::cleanup_prepared_images(images_dir, &prepared);
            Err(err)
        }
    }
}

/// 气泡块规格收口：至少一个文本块、末块不为图；再按 `validate_blocks` 五条校验。
/// 图片-only 由规范补一个尾部空文本块（沿 note 粘贴同款）。
fn normalize_bubble_specs(mut specs: Vec<NewBlockSpec>) -> Result<Vec<NewBlockSpec>, CommandError> {
    if !specs.iter().any(|spec| spec.kind == BlockKind::Text) {
        specs.push(NewBlockSpec::text(""));
    }
    if specs
        .last()
        .is_some_and(|spec| spec.kind == BlockKind::Image)
    {
        specs.push(NewBlockSpec::text(""));
    }
    let model: Vec<Block> = specs
        .iter()
        .map(|spec| Block {
            id: 0,
            kind: spec.kind,
            text: spec.text.clone(),
            image_file: None,
        })
        .collect();
    if let Err(err) = validate_blocks(&model) {
        return Err(CommandError::Bubble(err.to_string()));
    }
    Ok(specs)
}

/// 入库单点：规格校验 → 整条签名去重 → 返回（结果, pending 任务）。pending 块 id
/// 由入库后块序列与规格同序对齐（占位块 id 即后台任务锚点）。
fn ingest_bubble_specs(
    specs: Vec<NewBlockSpec>,
    ctx: &AppContext,
) -> Result<(BubbleCaptureOutcome, Vec<PendingImageJob>), CommandError> {
    let specs = normalize_bubble_specs(specs)?;
    let outcome = {
        let storage = ctx.lock_storage()?;
        storage.add_bubble_with_blocks(&specs)?
    };
    match outcome {
        BubbleAddOutcome::Duplicate => Ok((BubbleCaptureOutcome::Duplicate, Vec::new())),
        BubbleAddOutcome::Added(item) => {
            let blocks = {
                let storage = ctx.lock_storage()?;
                storage.bubble_blocks(item.id)?
            };
            let pending = specs
                .iter()
                .zip(blocks)
                .filter_map(|(spec, block)| {
                    spec.source_url.as_ref().map(|url| PendingImageJob {
                        block_id: block.id,
                        url: url.clone(),
                    })
                })
                .collect();
            Ok((BubbleCaptureOutcome::Added { item }, pending))
        }
    }
}

/// 启动后台下载（气泡捕获内部触发；前端无需再拿 pending 列表）。
fn start_capture_pending(
    app: &AppHandle,
    outcome: &BubbleCaptureOutcome,
    pending: Vec<PendingImageJob>,
    images_dir: &std::path::Path,
) {
    if pending.is_empty() {
        return;
    }
    let BubbleCaptureOutcome::Added { item } = outcome else {
        return;
    };
    blocks::start_pending_image_jobs(
        app,
        BlockOwner::Bubble,
        item.id,
        pending,
        images_dir.to_path_buf(),
    );
}

/// 热键触发路径（PL028 热键 B）：富内容（HTML / 位图）预检 → 直接捕获剪贴板；
/// 无富内容 → 合成 Ctrl+C 捕选区。全程失败落日志静默（反馈静默定案：桌面常驻面板即所见）
pub fn bubble_capture_from_clipboard_quiet(app: &AppHandle) {
    #[cfg(target_os = "windows")]
    {
        capture_quiet_windows(app);
    }
    #[cfg(not(target_os = "windows"))]
    {
        capture_quiet_direct(app);
    }
}

/// 捕获收尾（纯文本）：校验 + 去重 + 入库；新增发 bubble-changed 驱动失焦实时刷新。
fn finish_quiet_capture(app: &AppHandle, text: &str) {
    let ctx = app.state::<AppContext>();
    match bubble_capture_text_core(text, &ctx) {
        Ok(BubbleCaptureOutcome::Added { .. }) => emit_bubble_changed(app),
        Ok(BubbleCaptureOutcome::Duplicate) => {}
        Err(err) => crate::diag::warn_diag(&format!("热键捕获失败：{err}")),
    }
}

/// 图片捕获收尾（热键路径）：落盘入库 + 广播；失败静默落日志。
#[cfg(target_os = "windows")]
fn finish_quiet_capture_image(app: &AppHandle, captured: &crate::clipboard_image::CapturedImage) {
    let ctx = app.state::<AppContext>();
    let images_dir = match crate::paths::images_dir() {
        Ok(d) => d,
        Err(err) => {
            crate::diag::warn_diag(&format!("热键图片捕获失败：图片目录解析失败：{err}"));
            return;
        }
    };
    match bubble_capture_image_core(&images_dir, captured, &ctx) {
        Ok(BubbleCaptureOutcome::Added { .. }) => emit_bubble_changed(app),
        Err(err) => crate::diag::warn_diag(&format!("热键图片捕获失败：{err}")),
        Ok(BubbleCaptureOutcome::Duplicate) => {}
    }
}

/// HTML 捕获收尾（热键路径）：返回是否已处理（None/错误均视为未处理，回落下一入口）。
#[cfg(target_os = "windows")]
fn finish_quiet_capture_html(app: &AppHandle, html: &str) -> bool {
    let ctx = app.state::<AppContext>();
    let Ok(images_dir) = crate::paths::images_dir() else {
        return false;
    };
    match bubble_capture_html_core(html, &images_dir, &ctx) {
        Ok(Some((outcome, pending))) => {
            if matches!(outcome, BubbleCaptureOutcome::Added { .. }) {
                emit_bubble_changed(app);
            }
            start_capture_pending(app, &outcome, pending, &images_dir);
            true
        }
        Ok(None) => false,
        Err(err) => {
            crate::diag::warn_diag(&format!("热键 HTML 捕获失败：{err}"));
            false
        }
    }
}

/// Windows 热键语义 B：富内容预检直接捕获；否则合成 Ctrl+C 捕选区（覆盖“复制后直接
/// 按热键”与“选中内容按热键”两种用法）。
#[cfg(target_os = "windows")]
fn capture_quiet_windows(app: &AppHandle) {
    // ① 富内容预检：CF_HTML → 位图（用户定案 B：有富内容直接捕获，不再合成 Ctrl+C）
    if let Some(html) = crate::clipboard_image::read_clipboard_html() {
        if finish_quiet_capture_html(app, &html) {
            return;
        }
    }
    if let Some(captured) = crate::clipboard_image::read_clipboard_image() {
        finish_quiet_capture_image(app, &captured);
        return;
    }
    // ② 无富内容：合成 Ctrl+C 捕选区；终端无选区时 Ctrl+C = 中断信号，不能合成
    if crate::capture::foreground_is_console() {
        return;
    }
    let before_text = app.clipboard().read_text().ok();
    let baseline_sequence = crate::capture::clipboard_sequence();
    crate::capture::synthesize_ctrl_c();
    let start = std::time::Instant::now();
    let picked = crate::capture::wait_clipboard_capture_with_sequence(
        before_text.as_deref(),
        None,
        baseline_sequence,
        crate::capture::WAIT_TIMEOUT_MS,
        crate::capture::POLL_INTERVAL_MS,
        || start.elapsed().as_millis() as u64,
        crate::capture::clipboard_sequence,
        || app.clipboard().read_text().ok(),
        crate::clipboard_image::read_clipboard_image,
    );
    let Some(hit) = picked else {
        return;
    };
    // 选区可能带 CF_HTML（网页/Office 富文本）：先按 HTML 捕，失败再按命中类型回落。
    let html = crate::clipboard_image::read_clipboard_html();
    // 恢复原剪贴板（圈选复制动作污染了用户剪贴板；失败落日志不阻断——捕获已成立）
    if let Some(old) = &before_text {
        if let Err(err) = app.clipboard().write_text(old) {
            crate::diag::warn_diag(&format!("热键捕获：原剪贴板恢复失败：{err}"));
        }
    }
    if let Some(html) = html {
        if finish_quiet_capture_html(app, &html) {
            return;
        }
    }
    match hit {
        crate::capture::CaptureHit::Text(text) => finish_quiet_capture(app, &text),
        crate::capture::CaptureHit::Image { bytes, file_name } => {
            let captured = crate::clipboard_image::CapturedImage { bytes, file_name };
            finish_quiet_capture_image(app, &captured);
        }
    }
}

/// 非 Windows 直读剪贴板捕获（无合成能力平台保持旧行为）
#[cfg(not(target_os = "windows"))]
fn capture_quiet_direct(app: &AppHandle) {
    match app.clipboard().read_text() {
        Ok(text) => finish_quiet_capture(app, &text),
        Err(err) => crate::diag::warn_diag(&format!("热键捕获：剪贴板读取失败（{err}）")),
    }
}

/// 捕获剪贴板为新气泡（手动入口）：CF_HTML 优先 → 位图 → 纯文本；失败可见报错。
#[tauri::command]
pub async fn bubble_capture(app: AppHandle) -> Result<BubbleCaptureOutcome, CommandError> {
    // FIX016.2：读剪贴板 / 解码 / 预览 / 落盘全部移到阻塞线程，命令壳不再冻结 UI。
    let task_app = app;
    tauri::async_runtime::spawn_blocking(move || {
        let ctx = task_app.state::<AppContext>();
        let images_dir = crate::paths::images_dir()
            .map_err(|err| CommandError::Storage(format!("图片目录解析失败：{err}")))?;
        if let Some(html) = crate::clipboard_image::read_clipboard_html() {
            if let Some((outcome, pending)) = bubble_capture_html_core(&html, &images_dir, &ctx)? {
                let outcome = localize_capture_outcome(outcome, &ctx)?;
                start_capture_pending(&task_app, &outcome, pending, &images_dir);
                return Ok(outcome);
            }
        }
        if let Some(captured) = crate::clipboard_image::read_clipboard_image() {
            let outcome = bubble_capture_image_core(&images_dir, &captured, &ctx)?;
            return localize_capture_outcome(outcome, &ctx);
        }
        let text = task_app
            .clipboard()
            .read_text()
            .map_err(|err| CommandError::Clipboard(format!("剪贴板读取失败：{err}")))?;
        bubble_capture_text_core(&text, &ctx)
    })
    .await
    .map_err(|err| CommandError::Storage(format!("气泡捕获任务失败：{err}")))?
}

/// 气泡列表（sort_order 升序拖拽序，新捕获排头插入；预览 = 首块派生 + 含图角标）
#[tauri::command]
pub fn bubble_list(ctx: State<'_, AppContext>) -> Result<BubbleSnapshot, CommandError> {
    let locale = {
        let settings = ctx.lock_settings()?;
        crate::locale::resolve(&settings.language)
    };
    bubble_list_core_with_locale(&ctx, locale)
}

/// bubble_list 核心实现（默认中文，测试 / 非 UI 调用）：出快照。
pub fn bubble_list_core(ctx: &AppContext) -> Result<BubbleSnapshot, CommandError> {
    bubble_list_core_with_locale(ctx, crate::locale::Locale::ZhCn)
}

/// 按指定语言派生图片气泡预览（PL029）。
pub fn bubble_list_core_with_locale(
    ctx: &AppContext,
    locale: crate::locale::Locale,
) -> Result<BubbleSnapshot, CommandError> {
    let storage = ctx.lock_storage()?;
    let items = storage.list_bubbles_with_locale(locale)?;
    Ok(BubbleSnapshot { items })
}

/// 复制回取数路由结果（PL028 块模型：整条 = 全部块；单文件图仍保留 CF_HDROP 语义）
pub enum BubbleCopyPayload {
    /// 纯文本（全部文本块按行拼接）
    Text(String),
    /// 单个文件来源图块 → 把落盘副本放剪贴板（CF_HDROP）
    ImageFile(std::path::PathBuf),
    /// 富内容（文本 + 图块：CF_HTML 内联 + 首图位图）
    Rich {
        /// 复制入参（与块同序）
        blocks: Vec<NoteCopyBlockInput>,
        /// 图块相对路径（与 blocks 同序；非图段 None）
        rels: Vec<Option<String>>,
    },
}

/// 复制回取数路由核心（直测面；写剪贴板动作留命令薄壳不直测）：文本整条回原文；
/// 单个文件图回文件引用；其余（多图 / 截图 / 粘贴图）回富内容。
pub fn bubble_copy_payload_core(
    id: i64,
    images_dir: &std::path::Path,
    ctx: &AppContext,
) -> Result<BubbleCopyPayload, CommandError> {
    bubble_copy_payload_core_with(id, images_dir, ctx, |path| path.is_file())
}

/// FIX018.20：复制载荷路径检查的可注入版本；生产传 `Path::is_file`。
fn bubble_copy_payload_core_with<F>(
    id: i64,
    images_dir: &std::path::Path,
    ctx: &AppContext,
    exists: F,
) -> Result<BubbleCopyPayload, CommandError>
where
    F: FnOnce(&std::path::Path) -> bool,
{
    // FIX018.20：锁内只取条目与块/路径，文件检查在出锁后做。
    let (blocks, images) = {
        let storage = ctx.lock_storage()?;
        let _ = storage.get_bubble(id)?;
        let blocks = storage.bubble_blocks(id)?;
        let images = storage.bubble_image_blocks(id)?;
        (blocks, images)
    };
    if blocks.iter().all(|block| block.kind == BlockKind::Text) {
        let text = blocks
            .iter()
            .map(|block| block.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(BubbleCopyPayload::Text(text));
    }
    // 单个文件来源图（其余文本块为空）保留 CF_HDROP 原语义。
    if images.len() == 1
        && images[0].2.as_deref() == Some("file")
        && blocks
            .iter()
            .filter(|block| block.kind == BlockKind::Text)
            .all(|block| block.text.is_empty())
    {
        let rel = images[0].1.clone();
        let abs = images_dir.join(&rel);
        if !exists(&abs) {
            return Err(CommandError::Bubble("图片文件已移动或删除".to_string()));
        }
        return Ok(BubbleCopyPayload::ImageFile(abs));
    }
    let rel_by_block: std::collections::HashMap<i64, String> = images
        .into_iter()
        .map(|(block_id, rel, _)| (block_id, rel))
        .collect();
    let inputs: Vec<NoteCopyBlockInput> = blocks
        .iter()
        .map(|block| NoteCopyBlockInput {
            kind: block.kind,
            text: block.text.clone(),
            block_id: block.id,
        })
        .collect();
    let rels = inputs
        .iter()
        .map(|input| {
            if input.kind == BlockKind::Image {
                rel_by_block.get(&input.block_id).cloned()
            } else {
                None
            }
        })
        .collect();
    Ok(BubbleCopyPayload::Rich {
        blocks: inputs,
        rels,
    })
}

/// 复制气泡内容回剪贴板（捕获→粘贴走→清理闭环的回程；PL028 块化路由）。
/// PATCH002.71：写剪贴板（含大图三格式解码）移到阻塞线程，复制图片气泡不再冻结 UI
#[tauri::command]
pub async fn bubble_copy(
    id: i64,
    app: AppHandle,
    ctx: State<'_, AppContext>,
) -> Result<(), CommandError> {
    let images_dir = crate::paths::images_dir()
        .map_err(|err| CommandError::Storage(format!("图片目录解析失败：{err}")))?;
    let payload = bubble_copy_payload_core(id, &images_dir, &ctx)?;
    tauri::async_runtime::spawn_blocking(move || write_bubble_copy(payload, &app, &images_dir))
        .await
        .map_err(|err| CommandError::Clipboard(format!("复制任务失败：{err}")))?
}

/// 写气泡剪贴板（阻塞线程侧；图片三格式的解码不再占用 UI 主线程）
fn write_bubble_copy(
    payload: BubbleCopyPayload,
    app: &AppHandle,
    images_dir: &std::path::Path,
) -> Result<(), CommandError> {
    match payload {
        BubbleCopyPayload::Text(text) => app
            .clipboard()
            .write_text(&text)
            .map_err(|err| CommandError::Clipboard(format!("写入剪贴板失败：{err}"))),
        BubbleCopyPayload::ImageFile(path) => {
            crate::clipboard_image::write_clipboard_files(&[path.as_path()])
                .map_err(|err| CommandError::Clipboard(format!("文件写回剪贴板失败：{err}")))
        }
        BubbleCopyPayload::Rich { blocks, rels } => {
            let payload = blocks::copy_payload(&blocks, &rels, images_dir)?;
            let (png, pixels) = match payload.first {
                Some(image) => (Some(image.png), Some(image.rgba)),
                None => (None, None),
            };
            crate::clipboard_image::write_clipboard_rich_with_pixels(
                &payload.html,
                png.as_deref(),
                pixels,
                &payload.text,
            )
            .map_err(|err| CommandError::Clipboard(format!("写入剪贴板失败：{err}")))
        }
    }
}

/// 删除单条气泡（命令薄壳：解析图片目录 + 调核心 + 广播；不存在严格报错）
#[tauri::command]
pub fn bubble_remove(
    id: i64,
    app: AppHandle,
    ctx: State<'_, AppContext>,
) -> Result<(), CommandError> {
    let images_dir = crate::paths::images_dir()
        .map_err(|err| CommandError::Storage(format!("图片目录解析失败：{err}")))?;
    bubble_remove_core(id, &images_dir, &ctx)?;
    emit_bubble_changed(&app);
    Ok(())
}

/// bubble_remove 核心实现：同事务删壳 + 块；锁外按 owner 引用复核释放图片文件夹。
pub fn bubble_remove_core(
    id: i64,
    images_dir: &std::path::Path,
    ctx: &AppContext,
) -> Result<(), CommandError> {
    let folders = {
        let storage = ctx.lock_storage()?;
        storage.remove_bubble(id)?
    };
    // FIX015.6：文件删除在 storage 锁外执行。
    if !folders.is_empty() {
        match ctx.lock_storage() {
            Ok(storage) => {
                if let Err(err) = storage.release_image_folders_if_unreferenced(
                    BlockOwner::Bubble,
                    images_dir,
                    &folders,
                ) {
                    crate::diag::warn_diag(&format!(
                        "删除气泡后图片释放失败（best-effort 不阻断）：{err}"
                    ));
                }
            }
            Err(err) => {
                crate::diag::warn_diag(&format!("删除气泡后图片复核锁失败（跳过释放）：{err}"));
            }
        }
    }
    Ok(())
}

/// 一键清空气泡，返回清除条数（满额提醒后的清理出口）
#[tauri::command]
pub fn bubble_clear(app: AppHandle, ctx: State<'_, AppContext>) -> Result<usize, CommandError> {
    let images_dir = crate::paths::images_dir()
        .map_err(|err| CommandError::Storage(format!("图片目录解析失败：{err}")))?;
    let removed = bubble_clear_core(&images_dir, &ctx)?;
    emit_bubble_changed(&app);
    Ok(removed)
}

/// bubble_clear 核心实现：同事务清空壳 + 块；锁外按 owner 引用复核释放图片文件夹。
pub fn bubble_clear_core(
    images_dir: &std::path::Path,
    ctx: &AppContext,
) -> Result<usize, CommandError> {
    let (removed, folders) = {
        let storage = ctx.lock_storage()?;
        storage.clear_bubbles()?
    };
    // FIX015.6：文件删除在 storage 锁外执行。
    if !folders.is_empty() {
        match ctx.lock_storage() {
            Ok(storage) => {
                if let Err(err) = storage.release_image_folders_if_unreferenced(
                    BlockOwner::Bubble,
                    images_dir,
                    &folders,
                ) {
                    crate::diag::warn_diag(&format!(
                        "清空气泡后图片释放失败（best-effort 不阻断）：{err}"
                    ));
                }
            }
            Err(err) => {
                crate::diag::warn_diag(&format!("清空气泡后图片复核锁失败（跳过释放）：{err}"));
            }
        }
    }
    Ok(removed)
}

/// 气泡重排（拖拽落点提交）：ids = 全量气泡的目标顺序（一致性校验在 storage 层）
#[tauri::command]
pub fn bubble_reorder(ids: Vec<i64>, ctx: State<'_, AppContext>) -> Result<(), CommandError> {
    bubble_reorder_core(&ids, &ctx)
}

/// bubble_reorder 核心实现：透传 storage.reorder_bubbles（校验+事务在存储层）
pub fn bubble_reorder_core(ids: &[i64], ctx: &AppContext) -> Result<(), CommandError> {
    let storage = ctx.lock_storage()?;
    Ok(storage.reorder_bubbles(ids)?)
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

    /// 临时图片目录（禁触真实 data/images；FIX017.14 RAII 收尾）
    fn temp_images_dir() -> crate::test_support::TempImagesDir {
        crate::test_support::TempImagesDir::new("capsule-todo-cmd-images")
    }

    /// 独立夹具：image crate 直接编码 1×1 PNG（合法格式，供格式嗅探过闸）
    fn fixture_png() -> Vec<u8> {
        let img = image::RgbaImage::new(1, 1);
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .expect("夹具编码必须成功");
        out
    }

    /// 截图来源捕获（file_name=None）
    fn screenshot_capture(bytes: Vec<u8>) -> crate::clipboard_image::CapturedImage {
        crate::clipboard_image::CapturedImage {
            bytes,
            file_name: None,
        }
    }

    #[test]
    fn capture_text_splits_lines_and_derives_preview() {
        let ctx = test_context();
        let item = bubble_capture_text_core("第一行\n第二行", &ctx)
            .expect("合法文本必须成功")
            .added_item();
        assert_eq!(item.text, "第一行", "预览 = 首块文本");
        assert_eq!(item.kind, crate::bubble::BubbleKind::Text);
        assert!(!item.has_image);
        let blocks = ctx
            .lock_storage()
            .expect("锁必须可用")
            .bubble_blocks(item.id)
            .expect("读块必须成功");
        assert_eq!(blocks.len(), 2, "按行拆块");
    }

    #[test]
    fn capture_text_trims_and_dedupes_by_signature() {
        let ctx = test_context();
        bubble_capture_text_core("  复制的内容  ", &ctx)
            .expect("首次必须成功")
            .added_item();
        let second = bubble_capture_text_core("复制的内容", &ctx).expect("重复不是错误");
        assert!(matches!(second, BubbleCaptureOutcome::Duplicate));
        assert_eq!(
            bubble_list_core(&ctx).expect("读命令必须成功").items.len(),
            1
        );
    }

    #[test]
    fn capture_blank_text_is_visible_error() {
        let ctx = test_context();
        let err = bubble_capture_text_core("   ", &ctx).expect_err("空文本必须被拒");
        assert!(matches!(err, CommandError::Bubble(_)));
    }

    #[test]
    fn capture_image_persists_with_derived_label_and_dedupes() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let captured = screenshot_capture(fixture_png());
        let a = bubble_capture_image_core(&dir, &captured, &ctx)
            .expect("合法图片必须成功")
            .added_item();
        assert!(a.text.starts_with("🖼️ 截图 "), "截图占位派生");
        assert_eq!(a.kind, crate::bubble::BubbleKind::Image);
        assert!(a.has_image);
        let dup = bubble_capture_image_core(&dir, &captured, &ctx).expect("去重判定必须成功");
        assert!(matches!(dup, BubbleCaptureOutcome::Duplicate));
        let view = bubble_list_core(&ctx).expect("读命令必须成功");
        assert_eq!(view.items.len(), 1, "同图去重后仅一条");
        let blocks = ctx
            .lock_storage()
            .expect("锁必须可用")
            .bubble_blocks(a.id)
            .expect("读块必须成功");
        assert_eq!(blocks.len(), 2, "图块 + 尾部空文本块");
        assert_eq!(blocks[0].kind, BlockKind::Image);
        assert_eq!(blocks[1].kind, BlockKind::Text);
    }

    #[test]
    fn capture_image_file_source_labels_with_name() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let captured = crate::clipboard_image::CapturedImage {
            bytes: fixture_png(),
            file_name: Some("示例.png".to_string()),
        };
        let item = bubble_capture_image_core(&dir, &captured, &ctx)
            .expect("合法图片必须成功")
            .added_item();
        assert_eq!(item.text, "🖼️ 图片 示例.png");
    }

    #[test]
    fn capture_image_rejects_garbage_bytes() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let err = bubble_capture_image_core(&dir, &screenshot_capture(b"garbage".to_vec()), &ctx)
            .expect_err("垃圾字节必须被拒");
        assert!(
            matches!(err, CommandError::Bubble(ref msg) if msg.contains("图片格式暂不支持")),
            "文案必须可见且指向格式"
        );
    }

    #[test]
    fn capture_html_builds_mixed_blocks_and_pending_jobs() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let html = "<p>前文</p><img src=\"https://example.com/a.png\"><p>后文</p>";
        let (outcome, pending) = bubble_capture_html_core(html, &dir, &ctx)
            .expect("HTML 解析必须成功")
            .expect("必须形成块集");
        let item = outcome.added_item();
        assert!(!item.has_image, "远端占位是文本块 → 升级前无图角标");
        assert_eq!(pending.len(), 1, "一张远端图一个后台任务");
        let blocks = ctx
            .lock_storage()
            .expect("锁必须可用")
            .bubble_blocks(item.id)
            .expect("读块必须成功");
        assert!(blocks.iter().any(|b| b.text == "前文"));
        assert!(blocks.iter().any(|b| b.text == "后文"));
        assert!(blocks
            .iter()
            .any(|b| b.id == pending[0].block_id && b.text == crate::storage::PENDING_IMAGE_TEXT));
        // 同一 HTML 再捕获 → 整条签名重复（pending 占位 + URL 一致）
        let (dup, dup_pending) = bubble_capture_html_core(html, &dir, &ctx)
            .expect("重复判定必须成功")
            .expect("必须形成块集");
        assert!(matches!(dup, BubbleCaptureOutcome::Duplicate));
        assert!(dup_pending.is_empty());
        // 后台图升级后 → 图块存在，列表 has_image 亮
        ctx.lock_storage()
            .expect("锁必须可用")
            .complete_pending_image(
                BlockOwner::Bubble,
                &dir,
                item.id,
                pending[0].block_id,
                &pending[0].url,
                &fixture_png(),
                Some("pasted.png"),
                None,
                "261206000000",
                None,
                None,
            )
            .expect("升级必须成功")
            .expect("占位仍在必须命中");
        let view = bubble_list_core(&ctx).expect("读列表必须成功");
        assert!(view.items[0].has_image, "升级后含图角标亮");
    }

    #[test]
    fn capture_html_returns_none_when_no_parts() {
        let ctx = test_context();
        let dir = temp_images_dir();
        assert!(bubble_capture_html_core(
            "<html><body><!--StartFragment--><!--EndFragment--></body></html>",
            &dir,
            &ctx
        )
        .expect("解析必须成功")
        .is_none());
    }

    #[test]
    fn capture_html_image_only_gets_tail_text_block() {
        use base64::Engine as _;
        let ctx = test_context();
        let dir = temp_images_dir();
        let png = base64::engine::general_purpose::STANDARD.encode(fixture_png());
        let html = format!("<img src=\"data:image/png;base64,{png}\">");
        let (outcome, _) = bubble_capture_html_core(&html, &dir, &ctx)
            .expect("data: 图必须成功")
            .expect("必须形成块集");
        let item = outcome.added_item();
        let blocks = ctx
            .lock_storage()
            .expect("锁必须可用")
            .bubble_blocks(item.id)
            .expect("读块必须成功");
        assert_eq!(blocks.len(), 2, "图块 + 尾部空文本块");
        assert_eq!(blocks[1].kind, BlockKind::Text);
    }

    #[test]
    fn capture_html_degrades_unsupported_image_without_aborting() {
        use base64::Engine as _;
        let ctx = test_context();
        let dir = temp_images_dir();
        let svg = base64::engine::general_purpose::STANDARD
            .encode("<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>");
        let png = base64::engine::general_purpose::STANDARD.encode(fixture_png());
        let html = format!(
            "<p>前文</p><img src=\"data:image/svg+xml;base64,{svg}\">\
             <img src=\"data:image/png;base64,{png}\"><p>后文</p>"
        );
        let (outcome, _) = bubble_capture_html_core(&html, &dir, &ctx)
            .expect("含 SVG 也不得整条失败")
            .expect("必须形成块集");
        let item = outcome.added_item();
        let blocks = ctx
            .lock_storage()
            .expect("锁必须可用")
            .bubble_blocks(item.id)
            .expect("读块必须成功");
        assert!(
            blocks
                .iter()
                .any(|b| b.text == crate::storage::DEGRADED_IMAGE_TEXT),
            "SVG 短占位"
        );
        assert!(blocks.iter().any(|b| b.kind == BlockKind::Image));
    }

    #[test]
    fn copy_payload_text_only_has_no_image_formats() {
        let dir = temp_images_dir();
        let blocks = [NoteCopyBlockInput {
            kind: BlockKind::Text,
            text: "甲".to_string(),
            block_id: 0,
        }];
        let payload = blocks::copy_payload(&blocks, &[None], &dir).expect("构建必须成功");
        assert_eq!(payload.text, "甲");
        assert!(
            payload.html.contains("<!--StartFragment-->甲"),
            "片段必须进 CF_HTML"
        );
        assert!(payload.first.is_none(), "纯文本不带图片格式");
    }

    #[test]
    fn copy_payload_inlines_image_and_keeps_png_passthrough() {
        let dir = temp_images_dir();
        let sub = dir.join("bubble_test_1");
        std::fs::create_dir_all(&sub).expect("子目录必须可建");
        let png = fixture_png();
        std::fs::write(sub.join("a.png"), &png).expect("夹具必须可写");
        let blocks = [
            NoteCopyBlockInput {
                kind: BlockKind::Text,
                text: "前".to_string(),
                block_id: 0,
            },
            NoteCopyBlockInput {
                kind: BlockKind::Image,
                text: String::new(),
                block_id: 7,
            },
        ];
        let rels = [None, Some("bubble_test_1/a.png".to_string())];
        let payload = blocks::copy_payload(&blocks, &rels, &dir).expect("构建必须成功");
        assert!(payload.html.contains("data:image/png;base64,"), "图要内联");
        let first = payload.first.expect("首图必须解码");
        assert_eq!(first.png, png, "PNG 源必须原样直通");
    }

    #[test]
    fn copy_payload_missing_file_degrades_to_placeholder() {
        let dir = temp_images_dir();
        let blocks = [NoteCopyBlockInput {
            kind: BlockKind::Image,
            text: String::new(),
            block_id: 9,
        }];
        let rels = [Some("bubble_missing/a.png".to_string())];
        let payload = blocks::copy_payload(&blocks, &rels, &dir).expect("缺文件不中断");
        assert!(
            payload.html.contains(crate::storage::DEGRADED_IMAGE_TEXT),
            "缺文件降级占位"
        );
        assert!(payload.first.is_none(), "无图不带图片格式");
    }

    #[test]
    fn remove_and_clear_shrink_list() {
        let ctx = test_context();
        let a = bubble_capture_text_core("一", &ctx)
            .expect("合法文本必须成功")
            .added_item();
        bubble_capture_text_core("二", &ctx)
            .expect("合法文本必须成功")
            .added_item();
        let dir = temp_images_dir();
        bubble_remove_core(a.id, &dir, &ctx).expect("刚添加的条目必须存在");
        assert_eq!(
            bubble_list_core(&ctx).expect("读命令必须成功").items.len(),
            1
        );
        let cleared = bubble_clear_core(&dir, &ctx).expect("清空必须成功");
        assert_eq!(cleared, 1);
        assert!(bubble_list_core(&ctx)
            .expect("读命令必须成功")
            .items
            .is_empty());
    }

    #[test]
    fn reorder_core_roundtrip_and_mismatch() {
        let ctx = test_context();
        let a = bubble_capture_text_core("一", &ctx)
            .expect("合法文本必须成功")
            .added_item();
        let b = bubble_capture_text_core("二", &ctx)
            .expect("合法文本必须成功")
            .added_item();
        let c = bubble_capture_text_core("三", &ctx)
            .expect("合法文本必须成功")
            .added_item();
        bubble_reorder_core(&[c.id, a.id, b.id], &ctx).expect("全量重排必须成功");
        let ids: Vec<i64> = bubble_list_core(&ctx)
            .expect("读命令必须成功")
            .items
            .into_iter()
            .map(|it| it.id)
            .collect();
        assert_eq!(ids, vec![c.id, a.id, b.id]);
        assert!(bubble_reorder_core(&[a.id], &ctx).is_err());
        assert!(bubble_reorder_core(&[a.id, 99], &ctx).is_err());
    }

    #[test]
    fn capture_outcome_preview_follows_language() {
        let ctx = test_context();
        {
            let mut settings = ctx.settings.lock().expect("设置锁");
            settings.language = "en-US".to_string();
        }
        let dir = temp_images_dir();
        let outcome = bubble_capture_image_core(&dir, &screenshot_capture(fixture_png()), &ctx)
            .expect("截图捕获必须成功");
        let item = localize_capture_outcome(outcome, &ctx)
            .expect("预览本地化必须成功")
            .added_item();
        assert!(
            item.text.starts_with("🖼️ Screenshot"),
            "英文截图预览，实际：{}",
            item.text
        );
    }

    #[test]
    fn bubble_list_with_locale_derives_english_preview() {
        let ctx = test_context();
        let dir = temp_images_dir();
        let item = bubble_capture_image_core(&dir, &screenshot_capture(fixture_png()), &ctx)
            .expect("截图捕获必须成功")
            .added_item();
        let listed = bubble_list_core_with_locale(&ctx, crate::locale::Locale::EnUs)
            .expect("英文列表必须成功");
        assert_eq!(
            listed.items[0].text,
            item.text.replace("🖼️ 截图", "🖼️ Screenshot")
        );
        let fetched = ctx
            .lock_storage()
            .expect("存储锁")
            .get_bubble_with_locale(item.id, crate::locale::Locale::EnUs)
            .expect("英文取气泡必须成功");
        assert!(fetched.text.starts_with("🖼️ Screenshot"));
    }
}
