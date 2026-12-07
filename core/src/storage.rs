//! SQLite 存储层（PL028 三域块模型）：**`todos` 清单 + `bubbles` 气泡薄壳 + `blocks`
//! 多态块表**增删改查（全参数化绑定，禁 SQL 拼接）。清单详情 / 气泡 / 白板三域共用
//! `blocks(owner_kind, owner_id, sort_order, …)`，所有块 SQL 强制 owner 双条件；
//! 图片按 owner 前缀落盘（note_ / bubble_ / board_），域内引用计数，不做跨域去重。
//! 单一事实源 = db（PL002 定案）：操作即落库，list 排序 = 未完成在前按 sort_order
//! 升序（拖拽序），id 兜底。
//! 迁移链（PL028）：`note_blocks` → `blocks(owner='note')`、`bubbles` 内容 →
//! `blocks(owner='bubble')`、`whiteboard.content` → `blocks(owner='board')`；
//! 迁移事务化 + 幂等 + 迁移前备份 `todo.db` + 计数日志；完成后旧表/旧列全 DROP。
//! 时间源注入（NowFn 默认系统时钟，测试注入固定值零真实等待）。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension};
use thiserror::Error;

use crate::block::{Block, BlockKind, BlockOwner, BOARD_OWNER_ID};
use crate::bubble::{image_placeholder, BubbleItem, BubbleKind};
use crate::locale::Locale;
use crate::todo::TodoItem;

// FIX017.5 / N-3：测试专用引用查询计数（线程本地，避免并行测试串扰）。
#[cfg(test)]
std::thread_local! {
    static NOTE_REF_QUERY_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn reset_note_ref_query_calls() {
    NOTE_REF_QUERY_CALLS.with(|calls| calls.set(0));
}

#[cfg(test)]
fn note_ref_query_calls() -> usize {
    NOTE_REF_QUERY_CALLS.with(std::cell::Cell::get)
}

/// 远端图下载占位文案（PATCH002.76 / PL028 三域共用 / PL029 中性）：与前端
/// `ui/types.ts` 的 `PENDING_IMAGE_TEXT` 同源——**改一处必须同步**。占位块是文本块，
/// 原 URL 存 `blocks.source_url`；成功后原位升格图块，失败/启动清扫时换成 URL 文本。
pub const PENDING_IMAGE_TEXT: &str = "🖼 …";
/// FIX018.6：启动降级时无 source_url 的孤儿占位使用的短文本（PL029 中性）。
pub const DEGRADED_IMAGE_TEXT: &str = "🖼";
/// PL029 旧占位（仅启动迁移使用）。
const LEGACY_PENDING_IMAGE_TEXT: &str = "🖼 下载中…";
/// PL029 旧失败占位（仅启动迁移使用）。
const LEGACY_DEGRADED_IMAGE_TEXT: &str = "🖼 图片";

/// 纯文本按行拆块（PL028 迁移与气泡纯文本捕获共用）：剥 `\r`；前导空行丢弃、
/// 连续空行合并（沿 PL027 note 迁移口径）；超出块数上限的余量并到最后一块（空格
/// 连接，保持文本块单行不变量）。空内容或全空行 → 一个空文本块（至少一个文本块）。
pub(crate) fn split_text_into_block_texts(text: &str, max_blocks: usize) -> Vec<String> {
    let max_blocks = max_blocks.max(1);
    let mut out: Vec<String> = Vec::new();
    let mut prev_blank = true;
    for source in text.split('\n') {
        let line = source.trim_end_matches('\r');
        let blank = line.trim().is_empty();
        if blank && prev_blank {
            continue;
        }
        if out.len() >= max_blocks {
            let Some(last) = out.last_mut() else { continue };
            if !last.is_empty() && !line.is_empty() {
                last.push(' ');
            }
            last.push_str(line);
        } else {
            out.push(line.to_string());
        }
        prev_blank = blank;
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// FIX018.5：预览校验缓存条目；键 = 绝对路径，值 = 文件长度/修改时间/可用性。
#[derive(Clone, Copy)]
struct PreviewCacheEntry {
    len: u64,
    modified: Option<SystemTime>,
    usable: bool,
}

/// FIX018.5：进程内预览校验缓存（只缓存结果，不缓存文件内容）。
fn preview_cache() -> &'static Mutex<HashMap<PathBuf, PreviewCacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, PreviewCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(test)]
std::thread_local! {
    /// FIX018.5：测试用解码次数（线程本地，避免并行测试串扰）。
    static PREVIEW_DECODE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// FIX018.5：让预览缓存失效（写入/替换预览后调用）。
fn invalidate_preview_cache(path: &Path) {
    if let Ok(mut cache) = preview_cache().lock() {
        cache.remove(path);
    }
}

/// 气泡新增结果（PL015.5 去重裁决）：重复文本拒入库不是错误——手动捕获据此切换
/// "重复捕获，无效！"占字态，热键路径据此静默；Added 携带回填 id 的新条目
#[derive(Debug, Clone)]
pub enum BubbleAddOutcome {
    /// 新增成功（含回填 id 的条目）
    Added(BubbleItem),
    /// 同文本气泡已存在，未入库
    Duplicate,
}

impl BubbleAddOutcome {
    /// 测试辅助：取新增条目（Duplicate 时 panic——调用方应先分支；生产路径一律 match）
    #[cfg(test)]
    pub fn added_item(self) -> BubbleItem {
        match self {
            BubbleAddOutcome::Added(item) => item,
            BubbleAddOutcome::Duplicate => panic!("气泡新增意外重复"),
        }
    }

    /// 是否重复拒入库（测试辅助，FIX005.30 沿 added_item 先例收敛——生产路径一律 match）
    #[cfg(test)]
    pub fn is_duplicate(&self) -> bool {
        matches!(self, BubbleAddOutcome::Duplicate)
    }
}

/// 存储层错误：SQLite 透传 / IO（目录自建失败）/ 指定条目不存在 / 重排 id 集合不合法
#[derive(Debug, Error)]
pub enum StorageError {
    /// SQLite 操作失败（打开/建表/读写）
    #[error("SQLite 错误：{0}")]
    Sqlite(#[from] rusqlite::Error),
    /// 数据目录创建或文件 IO 失败
    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),
    /// 指定 id 的条目不存在（更新/删除零行，零静默；待办/气泡共用故文案不带表语境）
    #[error("条目不存在：{0}")]
    NotFound(i64),
    /// 重排 id 集合与现存集合不一致（长度不符 / 幽灵 id / 重复 id——防丢行，拒绝执行）
    #[error("重排 id 集合不合法：{0}")]
    ReorderMismatch(String),
    /// 图片相对路径非法（空串 / 目录穿越 / 绝对路径——禁止据此删除文件）
    #[error("图片相对路径非法：{0}")]
    InvalidImagePath(String),
    /// 旧库迁移需要图片目录（存量气泡 BLOB 落盘），但打开通道未提供
    #[error("旧库迁移需要图片目录：{0}")]
    MigrationNeedsImages(String),
}

/// 时间源（注入可测：默认系统时钟 epoch 毫秒；测试注入固定值）
pub type NowFn = Arc<dyn Fn() -> i64 + Send + Sync>;

/// 系统时钟默认实现
pub fn system_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 表列名集合（PRAGMA table_info；只接受内部字面量表名）。
fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>, StorageError> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .collect();
    Ok(cols)
}

/// 旧库探测（**迁移前**、独立短连接）：note_blocks / whiteboard 表或 bubbles 内容列 /
/// todos.note 列任一存在即视为需要备份与迁移。探测失败按"无旧 schema"处理——
/// 真正的打开错误由随后 `Connection::open` 严格上抛。
fn db_has_legacy_schema(path: &Path) -> bool {
    let Ok(conn) = Connection::open(path) else {
        return false;
    };
    let table_exists = |table: &str| -> bool {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count > 0)
        .unwrap_or(false)
    };
    table_exists("note_blocks")
        || table_exists("whiteboard")
        || table_columns(&conn, "todos")
            .map(|cols| cols.contains("note"))
            .unwrap_or(false)
        || table_columns(&conn, "bubbles")
            .map(|cols| cols.contains("text"))
            .unwrap_or(false)
}

/// 迁移前备份 `todo.db`：同目录 `todo.db.bak-{stamp}`（撞名追加序号）。
/// 备份失败严格报错——不得在无备份的情况下改写用户库。
fn backup_before_migration(path: &Path) -> Result<PathBuf, StorageError> {
    let stamp = crate::util::local_stamp();
    let mut backup = path.with_file_name(format!("todo.db.bak-{stamp}"));
    let mut seq = 1u32;
    while backup.exists() {
        backup = path.with_file_name(format!("todo.db.bak-{stamp}-{seq}"));
        seq += 1;
    }
    std::fs::copy(path, &backup)?;
    crate::diag::warn_diag(&format!("PL028 迁移前已备份数据库：{}", backup.display()));
    Ok(backup)
}

/// FNV-1a 64 位内容哈希（hex 16 位）：图片去重判据（PL025，零新依赖手写）
pub(crate) fn fnv1a_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// FIX017.8：预览原子写。临时文件与目标同目录，成功后 rename 覆盖；
/// 失败删除临时文件，避免留下 0 字节/半截 `preview.png`。
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("preview.png");
    let tmp = path.with_file_name(format!(
        ".{name}.tmp.{}.{}",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let result = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    } else {
        invalidate_preview_cache(path);
    }
    result
}

/// FIX017.8 / FIX018.5：预览是否可用（存在、非空、可解码）；不可用则调用方回落原图。
/// 同 `(len, mtime)` 只完整解码一次：详情列表/保存会对每个图块重复问，缓存避免
/// 每次 IPC 都解一遍大图；文件被写入/替换时由 `write_atomic` 失效缓存。
pub(crate) fn preview_is_usable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() == 0 {
        return false;
    }
    let modified = meta.modified().ok();
    if let Ok(cache) = preview_cache().lock() {
        if let Some(entry) = cache.get(path) {
            if entry.len == meta.len() && entry.modified == modified {
                return entry.usable;
            }
        }
    }
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let usable = !bytes.is_empty() && image::load_from_memory(&bytes).is_ok();
    #[cfg(test)]
    PREVIEW_DECODE_CALLS.with(|calls| calls.set(calls.get() + 1));
    if let Ok(mut cache) = preview_cache().lock() {
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(
            path.to_path_buf(),
            PreviewCacheEntry {
                len: meta.len(),
                modified,
                usable,
            },
        );
    }
    usable
}

/// FIX017.8：同 hash 命中时确保原图与预览仍在；缺失则按本次字节补建。
fn ensure_existing_image_file(images_dir: &Path, rel: &str, bytes: &[u8], preview: Option<&[u8]>) {
    let abs = images_dir.join(rel);
    if !abs.is_file() {
        if let Some(parent) = abs.parent() {
            if let Err(err) = std::fs::create_dir_all(parent) {
                crate::diag::warn_diag(&format!("同 hash 图片目录补建失败：{err}"));
                return;
            }
        }
        if let Err(err) = std::fs::write(&abs, bytes) {
            crate::diag::warn_diag(&format!("同 hash 原图补写失败：{err}"));
            return;
        }
    }
    let Some(preview) = preview else {
        return;
    };
    let Some(parent) = abs.parent() else {
        return;
    };
    let preview_path = parent.join("preview.png");
    if preview_is_usable(&preview_path) {
        return;
    }
    if let Err(err) = write_atomic(&preview_path, preview) {
        crate::diag::warn_diag(&format!("详情图预览补写失败（降级用原图）：{err}"));
    }
}
/// FIX017.5：生产命令在锁外调用，补齐同 hash 命中的原图/预览。
pub(crate) fn ensure_existing_note_image(
    images_dir: &Path,
    rel: &str,
    bytes: &[u8],
    preview: Option<&[u8]>,
) {
    ensure_existing_image_file(images_dir, rel, bytes, preview);
}

/// FIX017.11：气泡 duplicate 命中时补建损坏/缺失的原图与预览。
pub(crate) fn ensure_existing_bubble_image(
    images_dir: &Path,
    rel: &str,
    bytes: &[u8],
    preview: Option<&[u8]>,
) {
    ensure_existing_image_file(images_dir, rel, bytes, preview);
}

/// FIX017.5：锁外准备的详情图文件（已落盘，尚未入库）。
pub(crate) struct PreparedImageFile {
    /// 内容哈希（FNV-1a）
    pub hash: String,
    /// 库内相对路径 `folder/inner`
    pub rel: String,
    /// 本次新建的文件夹名（DB 失败时锁外清理）
    pub folder: String,
}

/// FIX017.5 / PL028：锁外准备一张块图（owner 决定落盘前缀：note_ / bubble_ / board_）：
/// 唯一文件夹 + 原图 + 原子预览。调用方负责在 DB 事务成功后保留、失败时
/// `cleanup_prepared_image`。
pub(crate) fn prepare_owner_image_file(
    owner: BlockOwner,
    images_dir: &Path,
    bytes: &[u8],
    orig_name: Option<&str>,
    stamp: &str,
    preview: Option<&[u8]>,
) -> Result<PreparedImageFile, StorageError> {
    let hash = fnv1a_hex(bytes);
    let prefix = owner.image_prefix().trim_end_matches('_');
    let folder = next_seq_folder(images_dir, prefix, stamp)?;
    let seq = folder.rsplit('_').next().unwrap_or("1");
    let inner = image_inner_name(orig_name, stamp, seq);
    let dir = images_dir.join(&folder);
    if let Err(err) = std::fs::write(dir.join(&inner), bytes) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(err.into());
    }
    if let Some(preview) = preview {
        if let Err(err) = write_atomic(&dir.join("preview.png"), preview) {
            crate::diag::warn_diag(&format!("块图预览写入失败（降级用原图）：{err}"));
        }
    }
    Ok(PreparedImageFile {
        hash,
        rel: format!("{folder}/{inner}"),
        folder,
    })
}

/// FIX017.5：DB 失败时锁外清理本次新建的详情图文件夹。
pub(crate) fn cleanup_prepared_image(images_dir: &Path, prepared: &PreparedImageFile) {
    if let Err(err) = std::fs::remove_dir_all(images_dir.join(&prepared.folder)) {
        if err.kind() != std::io::ErrorKind::NotFound {
            crate::diag::warn_diag(&format!("详情图准备失败清理失败：{err}"));
        }
    }
}

/// FIX017.5：与 parts 对齐的 (hash, rel) 列表。
pub(crate) type PreparedPartFiles = Vec<Option<(String, String)>>;

/// FIX017.5 / PL028：锁外准备多段粘贴的全部图片（owner 决定落盘前缀）；
/// 返回与 parts 对齐的 (hash, rel) 和本次新建文件夹。
pub(crate) fn prepare_block_parts_files(
    owner: BlockOwner,
    images_dir: &Path,
    parts: &[NotePastePart],
    stamp: &str,
    previews: &[Option<Vec<u8>>],
    existing: &HashMap<String, String>,
) -> Result<(PreparedPartFiles, Vec<PreparedImageFile>), StorageError> {
    debug_assert_eq!(previews.len(), parts.len());
    let mut images: PreparedPartFiles = Vec::with_capacity(parts.len());
    let mut prepared = Vec::new();
    let mut batch: HashMap<String, (String, String)> = HashMap::new();
    for (i, part) in parts.iter().enumerate() {
        match part {
            NotePastePart::Image { bytes, orig_name } => {
                let hash = fnv1a_hex(bytes);
                if let Some(pair) = batch.get(&hash) {
                    images.push(Some(pair.clone()));
                    continue;
                }
                let pair = if let Some(rel) = existing.get(&hash) {
                    ensure_existing_image_file(
                        images_dir,
                        rel,
                        bytes,
                        previews.get(i).and_then(|p| p.as_deref()),
                    );
                    (hash.clone(), rel.clone())
                } else {
                    let file = match prepare_owner_image_file(
                        owner,
                        images_dir,
                        bytes,
                        orig_name.as_deref(),
                        stamp,
                        previews.get(i).and_then(|p| p.as_deref()),
                    ) {
                        Ok(file) => file,
                        Err(err) => {
                            cleanup_prepared_images(images_dir, &prepared);
                            return Err(err);
                        }
                    };
                    let pair = (file.hash.clone(), file.rel.clone());
                    prepared.push(file);
                    pair
                };
                batch.insert(hash, pair.clone());
                images.push(Some(pair));
            }
            NotePastePart::Text(_) | NotePastePart::PendingImage { .. } => images.push(None),
        }
    }
    Ok((images, prepared))
}

/// FIX017.5：DB 失败时锁外清理本次新建的全部详情图文件夹。
pub(crate) fn cleanup_prepared_images(images_dir: &Path, prepared: &[PreparedImageFile]) {
    for file in prepared {
        cleanup_prepared_image(images_dir, file);
    }
}
/// 同 stamp 已存在的图片文件夹最大序号（PL027 参数化：`prefix` 由调用域给——
/// 气泡传 `"bubble"`、详情传 `"note"`；无则 0）。`read_dir`/entry 错误必须上抛，
/// 不能静默回 0 导致重选既有目录（FIX017.7）。
pub(crate) fn max_seq(images_dir: &Path, prefix: &str, stamp: &str) -> Result<u32, StorageError> {
    let prefix = format!("{prefix}_{stamp}_");
    let mut max_n = 0u32;
    let entries = std::fs::read_dir(images_dir)?;
    for entry in entries {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str() {
            if let Some(rest) = name.strip_prefix(&prefix) {
                if let Ok(n) = rest.parse::<u32>() {
                    max_n = max_n.max(n);
                }
            }
        }
    }
    Ok(max_n)
}

/// 下一个图片文件夹名 `{prefix}_{stamp}_{n}`：n = 同 stamp 最大序号 + 1。
/// 用 `create_dir` 原子占位；撞名就递增重试，返回时目录已创建（FIX017.7）。
pub(crate) fn next_seq_folder(
    images_dir: &Path,
    prefix: &str,
    stamp: &str,
) -> Result<String, StorageError> {
    let mut seq = max_seq(images_dir, prefix, stamp)?.saturating_add(1);
    loop {
        let folder = format!("{prefix}_{stamp}_{seq}");
        match std::fs::create_dir(images_dir.join(&folder)) {
            Ok(()) => return Ok(folder),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                seq = seq
                    .checked_add(1)
                    .ok_or_else(|| StorageError::InvalidImagePath("图片序号耗尽".to_string()))?;
            }
            Err(err) => return Err(err.into()),
        }
    }
}

/// 净化文件名（PL025 文件图内层名）：取末段 + 替换 Windows 非法字符；空则回退 `image`
fn sanitize_file_name(name: &str) -> String {
    let base = std::path::Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(['.', ' ']);
    if trimmed.is_empty() {
        "image".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 从 image_file 相对路径取所属文件夹（PL025 删气泡删文件夹）
fn folder_of(rel: &str) -> String {
    rel.rsplit_once('/')
        .map(|(dir, _)| dir.to_string())
        .unwrap_or_else(|| rel.to_string())
}

/// 图片相对路径 → 去重文件夹列表（删除/软删收口共用，保稳定序）
fn collect_folders(paths: &[String]) -> Vec<String> {
    let mut folders = Vec::new();
    let mut seen = HashSet::new();
    for rel in paths {
        let folder = folder_of(rel);
        if seen.insert(folder.clone()) {
            folders.push(folder);
        }
    }
    folders
}

/// FIX016.22：通用画像目录孤儿扫描（note_* / bubble_* 共用）。调用方负责提供
/// 当前引用文件夹集合；只处理指定前缀，删除失败 best-effort 不阻断。
pub(crate) fn sweep_orphan_image_folders(
    images_dir: &Path,
    prefix: &str,
    referenced: &HashSet<String>,
) -> usize {
    let entries = match std::fs::read_dir(images_dir) {
        Ok(e) => e,
        Err(err) => {
            crate::diag::warn_diag(&format!("图片清扫跳过（目录不可读）：{err}"));
            return 0;
        }
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(prefix) || !entry.path().is_dir() {
            continue;
        }
        if referenced.contains(name) {
            continue;
        }
        if let Err(err) = std::fs::remove_dir_all(entry.path()) {
            crate::diag::warn_diag(&format!(
                "图片孤儿文件夹删除失败（best-effort 不阻断）：{err}"
            ));
            continue;
        }
        removed += 1;
    }
    removed
}

/// FIX014.16：原图内层名与固定预览名 `preview.png` 冲突时改用 `original.png`。
/// 预览文件仍固定写 `preview.png`，`image_file` 始终指向真正的原图。
fn image_inner_name(orig_name: Option<&str>, stamp: &str, seq: &str) -> String {
    let name = match orig_name {
        Some(name) => sanitize_file_name(name),
        None => format!("snap_{stamp}_{seq}.png"),
    };
    if name.eq_ignore_ascii_case("preview.png") {
        "original.png".to_string()
    } else {
        name
    }
}

/// FIX014.17：文件夹名只允许单个正常路径段（禁止空串、`.`、`..`、分隔符、盘符）。
pub(crate) fn is_safe_image_folder(name: &str, prefix: &str) -> bool {
    !name.is_empty()
        && name.starts_with(prefix)
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
}

/// 由图片文件夹名前缀推断 owner（note_ / bubble_ / board_）；未知前缀 None。
fn owner_of_image_folder(name: &str) -> Option<BlockOwner> {
    [BlockOwner::Note, BlockOwner::Bubble, BlockOwner::Board]
        .into_iter()
        .find(|owner| is_safe_image_folder(name, owner.image_prefix()))
}

/// FIX014.17：详情 `image_file` 必须是安全的 `note_* / 文件名` 两段路径。
/// FIX016.5 后生产释放走文件夹精确 helper；本精确路径 helper 仅供历史测试夹具。
#[cfg(test)]
fn safe_note_folder(rel: &str) -> Option<&str> {
    let (folder, file) = rel.split_once('/')?;
    if file.is_empty()
        || file == "."
        || file == ".."
        || file.contains('/')
        || file.contains('\\')
        || file.contains(':')
    {
        return None;
    }
    is_safe_image_folder(folder, "note_").then_some(folder)
}

/// 多段粘贴的一段（PATCH002.25）：文本段或图段（图段自带字节与来源名，落盘由存储层负责）
#[derive(Debug)]
pub enum NotePastePart {
    /// 文本段（**不得含换行**——块不变量；调用方按段落切好）
    Text(String),
    /// 图段（字节 + 可选原名；去重 / 命名 / 预览沿单图插入同款）
    Image {
        /// 图片字节（调用方须先 `prepare_image` / `prepare_captured_image`）
        bytes: Vec<u8>,
        /// 来源文件名（净化后作内层名；None = 截图式 `snap_…`）
        orig_name: Option<String>,
    },
    /// 远端图占位段（PATCH002.76）：先落 `PENDING_IMAGE_TEXT` 文本并记
    /// `source_url`；后台成功原位升格图块，失败/启动清扫换成 URL 文本。
    /// **末块/至少一个文本块不变量按图段对待**（升级后不能再占文本块名额）。
    PendingImage {
        /// 规范化后的 http(s) URL（`image_fetch::normalize_url` 产物）
        url: String,
    },
}

/// SQLite 清单存储（rusqlite Connection 非 Sync，跨线程共享须经 Mutex）
pub struct Storage {
    conn: Connection,
    now: NowFn,
}

impl Storage {
    /// 当前时刻（epoch 毫秒；时间源注入出口——命令层龄期裁决共用同一时钟）
    pub fn now_ms(&self) -> i64 {
        (self.now)()
    }

    /// 打开（或创建）库文件：父目录缺失自建，并确保表结构就位（系统时钟）。
    /// 旧库迁移需要图片目录时走 [`Storage::open_with_images`]（存量气泡 BLOB 落盘）。
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        Self::open_with_now_and_images(path, Arc::new(system_now), None)
    }

    /// 生产打开入口（PL028）：同时提供图片目录，供旧库 `bubbles.image` BLOB 落盘迁移。
    pub fn open_with_images(path: &Path, images_dir: &Path) -> Result<Self, StorageError> {
        Self::open_with_now_and_images(path, Arc::new(system_now), Some(images_dir))
    }

    /// 打开并注入时间源（测试通道；生产走 open）
    pub fn open_with_now(path: &Path, now: NowFn) -> Result<Self, StorageError> {
        Self::open_with_now_and_images(path, now, None)
    }

    /// 打开核心：迁移前探测旧 schema 并备份 `todo.db`（有旧表/旧列才备份）；
    /// 迁移事务化，失败不留下半迁移状态；启动时把上次未完成的“下载中…”占位降级为 URL。
    pub fn open_with_now_and_images(
        path: &Path,
        now: NowFn,
        images_dir: Option<&Path>,
    ) -> Result<Self, StorageError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // 备份必须在任何写入之前：先用短连接探测旧 schema，再拷贝库文件。
        if path.is_file() && db_has_legacy_schema(path) {
            backup_before_migration(path)?;
        }
        let conn = Connection::open(path)?;
        // PATCH002.66：写库快速失败（对齐 CapsulePulse PATCH005.14）——默认 5s 忙等
        // 会把一次点按拖成数秒；CT 现为单连接 + Mutex + 单实例，正常路径 app 是唯一写者，
        // 归零不误伤；外部第二写者/锁冲突立即 `SQLITE_BUSY`，UI 立即出错误行。
        conn.busy_timeout(std::time::Duration::from_millis(0))?;
        let storage = Self { conn, now };
        storage.init_with_images(images_dir)?;
        // PL029：旧占位文案先归一为中性文案，再做启动降级（否则旧字符串识别不出）。
        match storage.normalize_legacy_image_placeholders() {
            Ok((0, 0)) => {}
            Ok((pending, degraded)) => crate::diag::warn_diag(&format!(
                "PL029 旧占位归一：下载中 {pending} 行 / 失败 {degraded} 行"
            )),
            Err(err) => crate::diag::warn_diag(&format!("PL029 旧占位归一跳过：{err}")),
        }
        // PATCH002.76：上次进程退出时仍在“下载中…”的占位块 → 启动时降级为 URL
        // （不做续传；失败态与占位同源，用户可见且可编辑；PL028 三域统一处理）
        match storage.degrade_pending_images() {
            Ok(0) => {}
            Ok(count) => crate::diag::warn_diag(&format!(
                "启动清理未完成图片下载占位：{count} 块已降级为 URL"
            )),
            Err(err) => crate::diag::warn_diag(&format!("启动清理图片占位失败：{err}")),
        }
        Ok(storage)
    }

    /// 打开内存库（测试专用通道，禁触真实用户数据；系统时钟）。
    /// FIX010.10：#[cfg(test)] 门控（A004 收敛先例）——文档声明改编译期强制，
    /// release 二进制不再携带；集成测试 storage_probe.rs 直连 rusqlite 不受影响
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, StorageError> {
        Self::open_in_memory_with_now(Arc::new(system_now))
    }

    /// 打开内存库并注入时间源（龄期/done_at 测试用）；门控同上（FIX010.10）
    #[cfg(test)]
    pub fn open_in_memory_with_now(now: NowFn) -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        let storage = Self { conn, now };
        storage.init()?;
        Ok(storage)
    }

    /// 建表（幂等）+ 迁移入口（不带图片目录：内存库 / 无 BLOB 旧库）。
    pub fn init(&self) -> Result<(), StorageError> {
        self.init_with_images(None)
    }

    /// 建表（幂等：CREATE TABLE IF NOT EXISTS）+ 迁移：
    /// - `todos`：补齐 created_at/done_at/sort_order（note 列已退役）；
    /// - `bubbles`：**薄壳** `id`/`sort_order`（旧库内容列由迁移搬到 blocks 后 DROP）；
    /// - `blocks`：三域多态块表 + `(owner_kind, owner_id, sort_order)` / image 索引；
    /// - 旧 `note_blocks` / `whiteboard` 表迁完后 DROP。
    ///
    /// 新库与旧库都汇合到同一套 `migrate*` 函数；迁移整体事务化。
    fn init_with_images(&self, images_dir: Option<&Path>) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS todos (
                id   INTEGER PRIMARY KEY AUTOINCREMENT,
                text TEXT NOT NULL,
                done INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS bubbles (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                sort_order INTEGER
            );
            CREATE TABLE IF NOT EXISTS blocks (
                id           INTEGER PRIMARY KEY AUTOINCREMENT,
                owner_kind   TEXT NOT NULL,
                owner_id     INTEGER NOT NULL,
                sort_order   INTEGER NOT NULL,
                kind         TEXT NOT NULL DEFAULT 'text',
                text         TEXT NOT NULL DEFAULT '',
                image_hash   TEXT,
                image_file   TEXT,
                image_origin TEXT,
                source_url   TEXT,
                deleted_at   INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_blocks_owner_order
                ON blocks(owner_kind, owner_id, sort_order);
            CREATE INDEX IF NOT EXISTS idx_blocks_image_file
                ON blocks(image_file);
            CREATE INDEX IF NOT EXISTS idx_blocks_image_hash
                ON blocks(image_hash);",
        )?;
        self.migrate(images_dir)?;
        Ok(())
    }

    /// 探测表的列名集合（PRAGMA table_info 收敛：迁移幂等前置判定；table 仅内部
    /// 字面量传入，无外部注入面）
    fn column_set(&self, table: &str) -> Result<std::collections::HashSet<String>, StorageError> {
        table_columns(&self.conn, table)
    }

    /// FIX014.42：统一提交当前事务。COMMIT 失败时 SQLite 可能仍保留打开的事务，
    /// 必须尝试 ROLLBACK，否则后续 `BEGIN` 会持续失败；回滚失败只落日志，原错误上抛。
    fn commit_transaction(&self, label: &str) -> Result<(), StorageError> {
        match self.conn.execute_batch("COMMIT") {
            Ok(()) => Ok(()),
            Err(err) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("{label}事务提交失败且回滚失败：{rollback}"));
                }
                Err(StorageError::Sqlite(err))
            }
        }
    }

    /// PL010/PL028 数据迁移入口（整体事务化）：todos 补列 → 旧 `todos.note` 拆块 →
    /// `note_blocks` → `blocks(owner='note')` → `bubbles` 内容 → `blocks(owner='bubble')`
    /// → `whiteboard.content` → `blocks(owner='board')`。每个子迁移按表/列存在幂等；
    /// 旧表/旧列在迁完后 DROP（不留半迁移状态）。迁移计数落诊断日志。
    ///
    /// `images_dir` 仅旧 `bubbles.image` BLOB 落盘需要；缺省且遇到 BLOB 时严格报错
    /// （生产 `open_with_images` 必传）。
    fn migrate(&self, images_dir: Option<&Path>) -> Result<(), StorageError> {
        let legacy = self.has_legacy_schema()?;
        self.conn.execute_batch("BEGIN")?;
        let result = (|| -> Result<(usize, usize, usize), StorageError> {
            self.migrate_todo_columns()?;
            self.migrate_sort_order()?;
            let mut note_count = 0usize;
            // 先迁旧 note_blocks（若存在），再把 todos.note 单列按行拆块——顺序不可反：
            // 反了会给已有 note_blocks 的 todo 先补一个空块，造成重复。
            if let Some(count) = self.migrate_note_blocks_table()? {
                note_count += count;
            }
            note_count += self.migrate_todo_note_column()?;
            let bubble_count = self.migrate_bubbles_table(images_dir)?.unwrap_or_default();
            let board_count = self.migrate_whiteboard_table()?.unwrap_or_default();
            Ok((note_count, bubble_count, board_count))
        })();
        match result {
            Ok((note_count, bubble_count, board_count)) => {
                self.commit_transaction("块模型迁移")?;
                if legacy {
                    crate::diag::warn_diag(&format!(
                        "PL028 块迁移完成：note {note_count} / bubble {bubble_count} / \
                         board {board_count} 块；旧表/旧列已退役"
                    ));
                }
                Ok(())
            }
            Err(err) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("块模型迁移回滚失败：{rollback}"));
                }
                Err(err)
            }
        }
    }

    /// 是否存在旧块 schema（note_blocks / whiteboard 表，或 bubbles 内容列，
    /// 或 todos.note 列）——备份判定与迁移日志依据。
    fn has_legacy_schema(&self) -> Result<bool, StorageError> {
        if self.table_exists("note_blocks")?
            || self.table_exists("whiteboard")?
            || self.column_set("todos")?.contains("note")
        {
            return Ok(true);
        }
        Ok(self.column_set("bubbles")?.contains("text"))
    }

    /// 表是否存在（sqlite_master 探测；表名仅内部字面量传入）
    fn table_exists(&self, table: &str) -> Result<bool, StorageError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// PL010 数据迁移：todos 补 created_at/done_at 两列（幂等；NULL = 不模拟历史时间）。
    fn migrate_todo_columns(&self) -> Result<(), StorageError> {
        let existing = self.column_set("todos")?;
        if !existing.contains("created_at") {
            self.conn
                .execute("ALTER TABLE todos ADD COLUMN created_at INTEGER", [])?;
        }
        if !existing.contains("done_at") {
            self.conn
                .execute("ALTER TABLE todos ADD COLUMN done_at INTEGER", [])?;
        }
        Ok(())
    }

    /// PL013 数据迁移：todos/bubbles 各补 sort_order INTEGER 列（幂等），存量回填 =
    /// 现序号（todos 按 done 段内 id 升序 0..n；气泡按 id 倒序 0..n——升序输出即新
    /// 在前，保历史 unshift 展示序。读出重写幂等，列已在位时直接跳过不重算，避免
    /// 覆盖用户拖拽结果）
    fn migrate_sort_order(&self) -> Result<(), StorageError> {
        let todo_cols = self.column_set("todos")?;
        let bubble_cols = self.column_set("bubbles")?;
        let todo_missing = !todo_cols.contains("sort_order");
        let bubble_missing = !bubble_cols.contains("sort_order");
        if todo_missing {
            self.conn
                .execute("ALTER TABLE todos ADD COLUMN sort_order INTEGER", [])?;
        }
        if bubble_missing {
            self.conn
                .execute("ALTER TABLE bubbles ADD COLUMN sort_order INTEGER", [])?;
        }
        // 存量回填仅在补列的当次执行（幂等：列已在位 = 已有用户排序，禁覆盖）
        if todo_missing {
            self.conn.execute_batch(
                "UPDATE todos SET sort_order = (
                     SELECT COUNT(*) FROM todos t2
                     WHERE t2.done = todos.done AND t2.id < todos.id
                 );",
            )?;
        }
        if bubble_missing {
            self.conn.execute_batch(
                "UPDATE bubbles SET sort_order = (
                     SELECT COUNT(*) FROM bubbles b2 WHERE b2.id > bubbles.id
                 );",
            )?;
        }
        Ok(())
    }

    /// 补列（幂等；table/column/decl 仅内部字面量传入）
    fn ensure_column(&self, table: &str, column: &str, decl: &str) -> Result<(), StorageError> {
        if !self.column_set(table)?.contains(column) {
            self.conn.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"),
                [],
            )?;
        }
        Ok(())
    }

    /// 删列（幂等；列存在才删）
    fn drop_column_if_exists(&self, table: &str, column: &str) -> Result<(), StorageError> {
        if self.column_set(table)?.contains(column) {
            self.conn
                .execute(&format!("ALTER TABLE {table} DROP COLUMN {column}"), [])?;
        }
        Ok(())
    }

    /// PL028：`todos.note`（单列纯文本）→ `blocks(owner='note')` 文本块（一段一行一块）。
    /// 该 todo 已有 note 块时跳过；迁完 DROP `todos.note`。返回新建块数。
    fn migrate_todo_note_column(&self) -> Result<usize, StorageError> {
        if !self.column_set("todos")?.contains("note") {
            return Ok(0);
        }
        let rows: Vec<(i64, String)> = self
            .conn
            .prepare("SELECT id, note FROM todos")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut inserted = 0usize;
        for (todo_id, note) in rows {
            let existing: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM blocks WHERE owner_kind = ?1 AND owner_id = ?2",
                rusqlite::params![BlockOwner::Note.as_str(), todo_id],
                |row| row.get(0),
            )?;
            if existing > 0 {
                continue;
            }
            inserted += self.insert_text_blocks(BlockOwner::Note, todo_id, &note)?;
        }
        self.drop_column_if_exists("todos", "note")?;
        Ok(inserted)
    }

    /// 按行拆文本块并插入（迁移 / 白板共用的最小写入口；空文本也保留一个空块）。
    fn insert_text_blocks(
        &self,
        owner: BlockOwner,
        owner_id: i64,
        text: &str,
    ) -> Result<usize, StorageError> {
        let lines = split_text_into_block_texts(text, crate::block::MAX_BLOCKS);
        for (order, line) in lines.iter().enumerate() {
            self.conn.execute(
                "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text)
                 VALUES (?1, ?2, ?3, 'text', ?4)",
                rusqlite::params![owner.as_str(), owner_id, order as i64, line],
            )?;
        }
        Ok(lines.len())
    }

    /// PL028：`note_blocks` → `blocks(owner='note')`（保留 sort_order/kind/text/
    /// image_hash/image_file/source_url/deleted_at；id 换新——共享 blocks 主键空间，
    /// 不能沿用旧表 id）。无旧表返回 None；迁完 DROP。
    fn migrate_note_blocks_table(&self) -> Result<Option<usize>, StorageError> {
        if !self.table_exists("note_blocks")? {
            return Ok(None);
        }
        self.ensure_column("note_blocks", "image_hash", "TEXT")?;
        self.ensure_column("note_blocks", "image_file", "TEXT")?;
        self.ensure_column("note_blocks", "source_url", "TEXT")?;
        self.ensure_column("note_blocks", "deleted_at", "INTEGER")?;
        let rows: Vec<NoteBlockMigrationRow> = self
            .conn
            .prepare(
                "SELECT todo_id, sort_order, kind, text, image_hash, image_file,
                        source_url, deleted_at
                 FROM note_blocks",
            )?
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut count = 0usize;
        for (todo_id, order, kind, text, hash, file, source, deleted_at) in rows {
            self.conn.execute(
                "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text,
                     image_hash, image_file, image_origin, source_url, deleted_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9)",
                rusqlite::params![
                    BlockOwner::Note.as_str(),
                    todo_id,
                    order,
                    kind,
                    text,
                    hash,
                    file,
                    source,
                    deleted_at
                ],
            )?;
            count += 1;
        }
        self.conn.execute_batch("DROP TABLE note_blocks;")?;
        Ok(Some(count))
    }

    /// PL028：`bubbles` 内容列 → `blocks(owner='bubble')`（单气泡一段：文本按行拆块；
    /// 图片一块，image_source → image_origin，旧 BLOB 先落盘）。迁完 DROP 内容列，
    /// `bubbles` 只留 `id` / `sort_order` 薄壳。无内容列返回 None。
    fn migrate_bubbles_table(
        &self,
        images_dir: Option<&Path>,
    ) -> Result<Option<usize>, StorageError> {
        if !self.column_set("bubbles")?.contains("text") {
            return Ok(None);
        }
        self.ensure_column("bubbles", "kind", "TEXT NOT NULL DEFAULT 'text'")?;
        self.ensure_column("bubbles", "image_file", "TEXT")?;
        self.ensure_column("bubbles", "image_hash", "TEXT")?;
        self.ensure_column(
            "bubbles",
            "image_source",
            "TEXT NOT NULL DEFAULT 'screenshot'",
        )?;
        let has_blob = self.column_set("bubbles")?.contains("image");
        let sql = if has_blob {
            "SELECT id, text, kind, image_file, image_hash, image_source, image FROM bubbles"
        } else {
            "SELECT id, text, kind, image_file, image_hash, image_source, NULL FROM bubbles"
        };
        let rows: Vec<BubbleMigrationRow> = self
            .conn
            .prepare(sql)?
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let stamp = crate::util::local_stamp();
        let mut count = 0usize;
        for (id, text, kind, file, hash, source, blob) in rows {
            if kind.eq_ignore_ascii_case("image") {
                let mut rel = file.filter(|f| !f.trim().is_empty());
                let mut hash = hash;
                let blob = blob.filter(|bytes| !bytes.is_empty());
                if rel.is_none() {
                    let Some(bytes) = blob.as_deref() else {
                        // 幽灵图气泡（无文件无字节）→ 文本占位，保列表可见、不丢条目。
                        let placeholder = if text.trim().is_empty() {
                            DEGRADED_IMAGE_TEXT
                        } else {
                            text.as_str()
                        };
                        self.insert_text_blocks(BlockOwner::Bubble, id, placeholder)?;
                        count += 1;
                        continue;
                    };
                    let Some(images_dir) = images_dir else {
                        return Err(StorageError::MigrationNeedsImages(
                            "bubbles.image".to_string(),
                        ));
                    };
                    let prepared = prepare_owner_image_file(
                        BlockOwner::Bubble,
                        images_dir,
                        bytes,
                        None,
                        &stamp,
                        None,
                    )?;
                    hash = Some(prepared.hash);
                    rel = Some(prepared.rel);
                }
                let origin = match source.as_deref() {
                    Some("file") => "file",
                    _ => "screenshot",
                };
                self.conn.execute(
                    "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text,
                         image_hash, image_file, image_origin)
                     VALUES (?1, ?2, 0, 'image', '', ?3, ?4, ?5)",
                    rusqlite::params![BlockOwner::Bubble.as_str(), id, hash, rel, origin],
                )?;
                count += 1;
            } else {
                count += self.insert_text_blocks(BlockOwner::Bubble, id, &text)?;
            }
        }
        for column in [
            "text",
            "kind",
            "image_file",
            "image_hash",
            "image_source",
            "image",
        ] {
            self.drop_column_if_exists("bubbles", column)?;
        }
        Ok(Some(count))
    }

    /// PL028：`whiteboard.content` → `blocks(owner='board', owner_id=1)` 文本块
    /// （按行拆；空内容不建块——首开空态由前端呈现）。迁完 DROP 表。
    fn migrate_whiteboard_table(&self) -> Result<Option<usize>, StorageError> {
        if !self.table_exists("whiteboard")? {
            return Ok(None);
        }
        let content: Option<String> = self
            .conn
            .query_row("SELECT content FROM whiteboard WHERE id = 1", [], |row| {
                row.get(0)
            })
            .optional()?;
        let mut count = 0usize;
        if let Some(content) = content {
            if !content.trim().is_empty() {
                count = self.insert_text_blocks(BlockOwner::Board, BOARD_OWNER_ID, &content)?;
            }
        }
        self.conn.execute_batch("DROP TABLE whiteboard;")?;
        Ok(Some(count))
    }

    /// 新增待办（文本须先经 todo::validate_text 业务校验，且调用方须传 **trim 后**
    /// 文本——trim 执行点在命令层，直调本方法绕过命令层即失守此契约，FIX009.7
    /// 对齐 add_bubble 同款声明），返回含回填 id 的条目；
    /// created_at = 时间源 now（新建行非 NULL）；sort_order = 未完成段最小值 − 1
    /// （排头插入——2026-09-30 用户定案：新增置顶，与气泡排头插入语义对齐；
    /// 限定 done = 0 段取 MIN，不侵完成序）
    pub fn add(&self, text: &str) -> Result<TodoItem, StorageError> {
        let now = (self.now)();
        self.conn.execute(
            "INSERT INTO todos(text, done, created_at, sort_order)
             VALUES (?1, 0, ?2, (
                 SELECT COALESCE(MIN(sort_order), 0) - 1 FROM todos WHERE done = 0
             ))",
            rusqlite::params![text, now],
        )?;
        Ok(TodoItem {
            id: self.conn.last_insert_rowid(),
            text: text.to_string(),
            done: false,
            created_at: Some(now),
            done_at: None,
            has_note: false,
        })
    }

    /// 翻转完成态并返回更新后的条目；零行返回 NotFound（零静默）。
    /// done_at 随勾选语义落库：置 done = 时间源 now，退回 = NULL
    pub fn toggle(&self, id: i64) -> Result<TodoItem, StorageError> {
        let now = (self.now)();
        let changed = self.conn.execute(
            "UPDATE todos SET
                done = NOT done,
                done_at = CASE WHEN NOT done THEN ?2 ELSE NULL END
             WHERE id = ?1",
            rusqlite::params![id, now],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(id));
        }
        self.get(id)
    }

    /// 改标题（文本须先经 validate_text，且调用方须传 **trim 后**文本——trim
    /// 执行点在命令层，FIX009.7 同款契约声明）；零行返回 NotFound
    pub fn rename(&self, id: i64, text: &str) -> Result<TodoItem, StorageError> {
        let changed = self.conn.execute(
            "UPDATE todos SET text = ?2 WHERE id = ?1",
            rusqlite::params![id, text],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(id));
        }
        self.get(id)
    }

    /// 行映射（get/list 共用；NULL 时刻映射 Option::None；`has_note` 由 SELECT 里的
    /// EXISTS 子查询单点派生——PL027 改口径为「**任一块非空**」：存在图块 或 存在
    /// trim 非空文本块；toggle/rename 经 get(id) 自动覆盖）
    fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<TodoItem> {
        Ok(TodoItem {
            id: row.get(0)?,
            text: row.get(1)?,
            done: row.get::<_, i64>(2)? != 0,
            created_at: row.get(3)?,
            done_at: row.get(4)?,
            has_note: row.get::<_, i64>(5)? != 0,
        })
    }

    /// 条目查询列清单（get/list/list_done 三处共用；第 6 列 = has_note 的 EXISTS 子查询）。
    /// 仅内部字面量拼接（无外部注入面，沿 column_set 的 format! 先例）；PL028 起从
    /// `blocks(owner='note')` 派生，三域共享块表。
    const TODO_COLUMNS: &str = "id, text, done, created_at, done_at,
         EXISTS(SELECT 1 FROM blocks nb WHERE nb.owner_kind = 'note'
                AND nb.owner_id = todos.id
                AND nb.deleted_at IS NULL
                AND (nb.kind = 'image' OR TRIM(nb.text) <> ''))";

    /// 读取单条；不存在返回 NotFound
    pub fn get(&self, id: i64) -> Result<TodoItem, StorageError> {
        self.conn
            .query_row(
                &format!("SELECT {} FROM todos WHERE id = ?1", Self::TODO_COLUMNS),
                rusqlite::params![id],
                Self::row_to_item,
            )
            .map_err(|err| match err {
                rusqlite::Error::QueryReturnedNoRows => StorageError::NotFound(id),
                other => StorageError::Sqlite(other),
            })
    }

    /// 删除条目；零行删除返回 NotFound。内部收口到
    /// `remove_todo_and_collect_image_folders`，兼容只需删除结果的旧调用/测试。
    pub fn remove(&self, id: i64) -> Result<(), StorageError> {
        self.remove_todo_and_collect_image_folders(id).map(|_| ())
    }

    /// 删除条目并返回该条目图片所在的 `note_*` 文件夹（去重，事务提交后才返回）。
    /// 调用方在锁外逐个复核当前引用后释放；删除路径不再按旧引用集扫整目录。
    /// FIX016.1：保留软删除图块的 image_file，避免删除前漏掉待撤销文件。
    pub fn remove_todo_and_collect_image_folders(
        &self,
        id: i64,
    ) -> Result<Vec<String>, StorageError> {
        let owner = BlockOwner::Note;
        self.conn.execute_batch("BEGIN")?;
        let result = (|| -> Result<Vec<String>, StorageError> {
            let paths = self.block_image_paths(owner, id)?;
            let folders = collect_folders(&paths);
            self.conn.execute(
                "DELETE FROM blocks WHERE owner_kind = ?1 AND owner_id = ?2",
                rusqlite::params![owner.as_str(), id],
            )?;
            let changed = self
                .conn
                .execute("DELETE FROM todos WHERE id = ?1", rusqlite::params![id])?;
            if changed == 0 {
                return Err(StorageError::NotFound(id));
            }
            Ok(folders)
        })();
        match result {
            Ok(folders) => {
                self.commit_transaction("删除条目")?;
                Ok(folders)
            }
            Err(err) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("删除条目事务回滚失败：{rollback}"));
                }
                Err(err)
            }
        }
    }

    /// FIX017.5 / PL028：批量释放入口——按 owner 一次引用查询、一次锁；删除仍在锁内
    /// （check+delete 原子）。性能边界：单批文件夹数有限，每夹单次 `remove_dir_all`。
    pub(crate) fn release_image_folders_if_unreferenced(
        &self,
        owner: BlockOwner,
        images_dir: &Path,
        folders: &[String],
    ) -> Result<(), StorageError> {
        let referenced = self.referenced_image_folders(owner)?;
        for folder in folders {
            if !is_safe_image_folder(folder, owner.image_prefix()) {
                crate::diag::warn_diag(&format!("块图释放跳过非法夹名：{folder}"));
                continue;
            }
            if referenced.contains(folder) {
                continue;
            }
            let dir = images_dir.join(folder);
            if let Err(err) = std::fs::remove_dir_all(&dir) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    crate::diag::warn_diag(&format!(
                        "块图文件夹删除失败（best-effort 不阻断）：{err}"
                    ));
                }
            }
        }
        Ok(())
    }

    /// FIX016.1：在持有 storage 锁时复核文件夹当前引用；无引用才删精确的 owner 前缀
    /// 文件夹。新目录不进入调用方列表，整目录扫描不再参与删条目路径。
    pub(crate) fn release_image_folder_if_unreferenced(
        &self,
        owner: BlockOwner,
        images_dir: &Path,
        folder: &str,
    ) -> Result<(), StorageError> {
        if !is_safe_image_folder(folder, owner.image_prefix()) {
            return Err(StorageError::InvalidImagePath(folder.to_string()));
        }
        if self.referenced_image_folders(owner)?.contains(folder) {
            return Ok(());
        }
        let dir = images_dir.join(folder);
        if let Err(err) = std::fs::remove_dir_all(&dir) {
            crate::diag::warn_diag(&format!("块图文件夹删除失败（best-effort 不阻断）：{err}"));
        }
        Ok(())
    }

    /// 清单排序视图：未完成在前按 sort_order 升序（拖拽序）、已完成在后按 sort_order
    /// 升序（done 段 sort_order 沿勾选前快照，归档序另由 list_done 的 done_at 裁决；
    /// 非 NULL 同值按 id 次级排序——SQLite ASC 中 NULL 恒排最前，迁移满射回填后无
    /// NULL，此处为防御，FIX011.3 措辞精确化）
    pub fn list(&self) -> Result<Vec<TodoItem>, StorageError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM todos
             ORDER BY done ASC, sort_order ASC, id ASC",
            Self::TODO_COLUMNS
        ))?;
        let rows = stmt.query_map([], Self::row_to_item)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// 归档视图：已完成条目按 done_at 倒序（最新完成的在最上，V0.015 用户定案）；
    /// done_at 相同（同秒完成/迁移 NULL 行）按 id 倒序保持稳定序
    pub fn list_done(&self) -> Result<Vec<TodoItem>, StorageError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM todos
             WHERE done = 1
             ORDER BY done_at DESC, id DESC",
            Self::TODO_COLUMNS
        ))?;
        let rows = stmt.query_map([], Self::row_to_item)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// 归档回收（PATCH001）：删除已完成且 done_at 早于 cutoff 的条目，返回删除行数。
    /// `done_at IS NOT NULL` 谓词 = 迁移遗留 NULL 行永不回收（PL010"不模拟历史时间"
    /// 先例）；未完成条目（done = 0）不在谓词内。cutoff 由调用方按业务常量
    /// todo::ARCHIVE_RETENTION_MS 计算——存储层不持保留期策略。
    pub fn purge_expired_done(&self, cutoff: i64) -> Result<usize, StorageError> {
        self.purge_expired_done_and_collect_image_folders(cutoff)
            .map(|(count, _)| count)
    }

    /// FIX016.5：归档回收与图片夹收集同一事务；调用方锁外按精确文件夹释放。
    pub fn purge_expired_done_and_collect_image_folders(
        &self,
        cutoff: i64,
    ) -> Result<(usize, Vec<String>), StorageError> {
        // PL028：连带删除待回收条目的 note 块行（先删块再删条目——子查询须在条目还在时求值）。
        // FIX014.11：两次 DELETE 必须同事务，失败不得留下“块删了、条目还在”的半态。
        let owner = BlockOwner::Note;
        self.conn.execute_batch("BEGIN")?;
        let result = (|| -> Result<(usize, Vec<String>), StorageError> {
            let mut stmt = self.conn.prepare(
                "SELECT image_file FROM blocks
                 WHERE owner_kind = ?2 AND image_file IS NOT NULL AND owner_id IN (
                     SELECT id FROM todos WHERE done = 1 AND done_at IS NOT NULL AND done_at < ?1
                 )",
            )?;
            let paths: Vec<String> = stmt
                .query_map(rusqlite::params![cutoff, owner.as_str()], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<Result<Vec<_>, _>>()?;
            drop(stmt);
            let folders = collect_folders(&paths);
            self.conn.execute(
                "DELETE FROM blocks WHERE owner_kind = ?2 AND owner_id IN (
                     SELECT id FROM todos WHERE done = 1 AND done_at IS NOT NULL AND done_at < ?1
                 )",
                rusqlite::params![cutoff, owner.as_str()],
            )?;
            let changed = self.conn.execute(
                "DELETE FROM todos
                 WHERE done = 1 AND done_at IS NOT NULL AND done_at < ?1",
                rusqlite::params![cutoff],
            )?;
            Ok((changed, folders))
        })();
        match result {
            Ok((changed, folders)) => {
                self.commit_transaction("归档回收")?;
                Ok((changed, folders))
            }
            Err(err) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("归档回收事务回滚失败：{rollback}"));
                }
                Err(err)
            }
        }
    }

    // —— PL028 多态块（blocks：一段一行一块 + 图块混排；owner 双条件隔离三域）——

    /// 块行映射（读路径共用；kind 未知值宽容回落 Text，沿 row_to_bubble 先例）
    fn row_to_block(row: &rusqlite::Row<'_>) -> rusqlite::Result<Block> {
        Ok(Block {
            id: row.get(0)?,
            kind: match row.get::<_, String>(1)?.as_str() {
                "image" => BlockKind::Image,
                _ => BlockKind::Text,
            },
            text: row.get(2)?,
            image_file: row.get(3)?,
        })
    }

    /// 读某 owner 的块（sort_order 升序 = 展示序，id 兜底）；软删除行不返回
    pub fn blocks(&self, owner: BlockOwner, owner_id: i64) -> Result<Vec<Block>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, text, image_file FROM blocks
             WHERE owner_kind = ?1 AND owner_id = ?2 AND deleted_at IS NULL
             ORDER BY sort_order ASC, id ASC",
        )?;
        let rows = stmt.query_map(
            rusqlite::params![owner.as_str(), owner_id],
            Self::row_to_block,
        )?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// 读单个块（owner 域内）；不存在/已软删除/不属于该 owner 返回 NotFound
    pub fn get_block(
        &self,
        owner: BlockOwner,
        owner_id: i64,
        block_id: i64,
    ) -> Result<Block, StorageError> {
        self.conn
            .query_row(
                "SELECT id, kind, text, image_file FROM blocks
                 WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3 AND deleted_at IS NULL",
                rusqlite::params![block_id, owner.as_str(), owner_id],
                Self::row_to_block,
            )
            .map_err(|err| match err {
                rusqlite::Error::QueryReturnedNoRows => StorageError::NotFound(block_id),
                other => StorageError::Sqlite(other),
            })
    }

    /// 某 owner 全部图块的图片相对路径（释放/迁移用）。**包含软删除行**：关板前
    /// 被删图块仍占引用，防 sweep 提前删文件；真正的释放由 purge_deleted_blocks 收口。
    fn block_image_paths(
        &self,
        owner: BlockOwner,
        owner_id: i64,
    ) -> Result<Vec<String>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT image_file FROM blocks
             WHERE owner_kind = ?1 AND owner_id = ?2 AND image_file IS NOT NULL",
        )?;
        let rows = stmt.query_map(rusqlite::params![owner.as_str(), owner_id], |row| {
            row.get::<_, String>(0)
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// FIX014.2 / PL028：关板/启动收口——硬删软删除的块行并释放其图片。
    /// `owner=None` 用于启动清扫全部域；`owner=Some + owner_id=Some` 用于单宿主关板。
    /// 删除前收集路径，删除后按**剩余行引用数**释放文件（同图多块复用不会被误删）。
    /// 行删除失败回滚，文件释放 best-effort。
    pub fn purge_deleted_blocks(
        &self,
        owner: Option<BlockOwner>,
        owner_id: Option<i64>,
        images_dir: &Path,
    ) -> Result<usize, StorageError> {
        let (deleted, folders) = self.purge_deleted_blocks_collecting(owner, owner_id)?;
        if !folders.is_empty() {
            if let Err(err) = self.release_image_folders_mixed_if_unreferenced(images_dir, &folders)
            {
                crate::diag::warn_diag(&format!("软删除图片释放失败（best-effort）：{err}"));
            }
        }
        Ok(deleted)
    }

    /// FIX016.5 / PL028：软删除收口只返回待释放文件夹；生产调用方锁外复核释放。
    /// owner/owner_id 均为 None = 全部域（启动）；Some(owner) + None = 该域全部宿主。
    pub fn purge_deleted_blocks_collecting(
        &self,
        owner: Option<BlockOwner>,
        owner_id: Option<i64>,
    ) -> Result<(usize, Vec<String>), StorageError> {
        let owner_kind = owner.map(BlockOwner::as_str);
        let mut stmt = self.conn.prepare(
            "SELECT image_file FROM blocks
             WHERE deleted_at IS NOT NULL
               AND (?1 IS NULL OR owner_kind = ?1)
               AND (?2 IS NULL OR owner_id = ?2)
               AND image_file IS NOT NULL",
        )?;
        let paths: Vec<String> = stmt
            .query_map(rusqlite::params![owner_kind, owner_id], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        self.conn.execute_batch("BEGIN")?;
        let result = self.conn.execute(
            "DELETE FROM blocks
             WHERE deleted_at IS NOT NULL
               AND (?1 IS NULL OR owner_kind = ?1)
               AND (?2 IS NULL OR owner_id = ?2)",
            rusqlite::params![owner_kind, owner_id],
        );
        let deleted = match result {
            Ok(count) => {
                self.commit_transaction("软删除块清理")?;
                count
            }
            Err(err) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("软删除块清理回滚失败：{rollback}"));
                }
                return Err(StorageError::Sqlite(err));
            }
        };
        Ok((deleted, collect_folders(&paths)))
    }

    /// 查询某 owner 当前被引用的图片文件夹（锁内只做一次 DISTINCT 查询；FIX014.13）。
    /// **含软删除行**：墓碑仍占引用，防 sweep 提前删待撤销文件。
    pub fn referenced_image_folders(
        &self,
        owner: BlockOwner,
    ) -> Result<HashSet<String>, StorageError> {
        #[cfg(test)]
        NOTE_REF_QUERY_CALLS.with(|calls| calls.set(calls.get() + 1));
        Ok(self
            .conn
            .prepare(
                "SELECT DISTINCT image_file FROM blocks
                 WHERE owner_kind = ?1 AND image_file IS NOT NULL",
            )?
            .query_map([owner.as_str()], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|rel| folder_of(&rel))
            .collect())
    }

    /// 孤儿清扫式引用释放（PL028 三域共用）：删除 `images/` 下所有**已无块引用**的
    /// `{owner}_` 文件夹（与精确释放等价，且顺带清理崩溃遗留孤儿文件）；**只扫该域
    /// 前缀**（其它域一行不碰）。返回清理的文件夹数。
    /// FIX015.6：调用方可先取 `referenced_image_folders` 释放锁，再用 free helper 扫盘。
    pub fn sweep_orphan_images(
        &self,
        owner: BlockOwner,
        images_dir: &Path,
    ) -> Result<usize, StorageError> {
        let referenced = self.referenced_image_folders(owner)?;
        Ok(sweep_orphan_image_folders(
            images_dir,
            owner.image_prefix(),
            &referenced,
        ))
    }

    /// 混合域文件夹释放（软删除收口 / 启动清理）：按文件夹前缀推断 owner，逐域查引用，
    /// 无引用才删。未知前缀 skip 落日志（不 join/remove）。
    pub(crate) fn release_image_folders_mixed_if_unreferenced(
        &self,
        images_dir: &Path,
        folders: &[String],
    ) -> Result<(), StorageError> {
        let mut by_owner: HashMap<BlockOwner, Vec<&String>> = HashMap::new();
        for folder in folders {
            match owner_of_image_folder(folder) {
                Some(owner) => by_owner.entry(owner).or_default().push(folder),
                None => crate::diag::warn_diag(&format!("块图释放跳过无法识别域的夹名：{folder}")),
            }
        }
        for (owner, items) in by_owner {
            let referenced = self.referenced_image_folders(owner)?;
            for folder in items {
                if referenced.contains(folder) {
                    continue;
                }
                let dir = images_dir.join(folder);
                if let Err(err) = std::fs::remove_dir_all(&dir) {
                    if err.kind() != std::io::ErrorKind::NotFound {
                        crate::diag::warn_diag(&format!(
                            "块图文件夹删除失败（best-effort 不阻断）：{err}"
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// 启动清扫：删除 owner 不存在的孤儿块（清单已删的 note 块 / 气泡壳已删的 bubble 块 /
    /// 非 1 号 board 块）。返回删除行数；图片随后由三域 `sweep_orphan_images` 收回。
    pub fn sweep_orphan_blocks(&self) -> Result<usize, StorageError> {
        let deleted = self.conn.execute(
            "DELETE FROM blocks
             WHERE (owner_kind = 'note' AND owner_id NOT IN (SELECT id FROM todos))
                OR (owner_kind = 'bubble' AND owner_id NOT IN (SELECT id FROM bubbles))
                OR (owner_kind = 'board' AND owner_id <> ?1)
                OR owner_kind NOT IN ('note', 'bubble', 'board')",
            rusqlite::params![BOARD_OWNER_ID],
        )?;
        Ok(deleted)
    }

    /// 目标块必须存在且属于该 owner（PATCH002.46）：块 id 有三条路径会指向"库里不存在
    /// 的块"（空笔记的幻影块 id=0 / 跨宿主陈旧 id / 前端未回填的新块），此前它们都在
    /// **落盘之后**才失败 → 留下孤儿夹（PATCH002.41）。校验前移到任何文件写入之前。
    fn require_block(
        &self,
        owner: BlockOwner,
        owner_id: i64,
        block_id: i64,
    ) -> Result<(), StorageError> {
        let exists: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM blocks
                 WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3 AND deleted_at IS NULL",
                rusqlite::params![block_id, owner.as_str(), owner_id],
                |row| row.get(0),
            )
            .optional()?;
        exists.ok_or(StorageError::NotFound(block_id))?;
        Ok(())
    }

    /// 落盘后失败 → 补偿清扫（PATCH002.46）：把刚落下的图收回去，避免"粘贴失败却留下
    /// 孤儿夹"（只碰该 owner 前缀且只删零引用夹；best-effort 不阻断错误向上传播）
    fn sweep_after_failed_write(&self, owner: BlockOwner, images_dir: &Path) {
        if let Err(err) = self.sweep_orphan_images(owner, images_dir) {
            crate::diag::warn_diag(&format!(
                "粘贴失败后块图清扫失败（best-effort 不阻断）：{err}"
            ));
        }
    }

    /// 全量覆盖写块（PL028 泛化）：事务内**按 id 差分 upsert**（id > 0 = 更新、id = 0 =
    /// 新增），删除清单外的旧文本块；图块则**软删除保留行与文件到关板/启动 purge**
    /// （Ctrl+Z 可复活）。形态不变量由调用方经 `block::validate_blocks` 把关。
    /// 事务提交后仅对确认不再被引用的图文件做 best-effort 释放。返回落库后的新块列表。
    pub fn set_blocks(
        &self,
        owner: BlockOwner,
        images_dir: &Path,
        owner_id: i64,
        blocks: &[Block],
    ) -> Result<Vec<Block>, StorageError> {
        let (saved, folders) = self.set_blocks_collecting(owner, owner_id, blocks)?;
        for folder in folders {
            if let Err(err) = self.release_image_folder_if_unreferenced(owner, images_dir, &folder)
            {
                crate::diag::warn_diag(&format!(
                    "块提交后释放图片失败（best-effort 不阻断）：{err}"
                ));
            }
        }
        Ok(saved)
    }

    /// FIX016.5：块保存只返回旧图片待释放文件夹；生产调用方锁外复核释放。
    pub fn set_blocks_collecting(
        &self,
        owner: BlockOwner,
        owner_id: i64,
        blocks: &[Block],
    ) -> Result<(Vec<Block>, Vec<String>), StorageError> {
        // FIX014.12：正 id 重复会让同一行被多次更新，最终块数与内容可能静默丢失；
        // id=0 是新块占位，允许重复，不参与去重。
        let mut seen_ids = HashSet::new();
        for block in blocks {
            if block.id > 0 && !seen_ids.insert(block.id) {
                return Err(StorageError::ReorderMismatch(format!(
                    "块 id 重复：{}",
                    block.id
                )));
            }
        }
        let old_paths = self.block_image_paths(owner, owner_id)?;
        let keep_ids: Vec<i64> = blocks.iter().map(|b| b.id).filter(|id| *id > 0).collect();
        let deleted_at = (self.now)();
        let owner_kind = owner.as_str();
        self.conn.execute_batch("BEGIN")?;
        let result = (|| -> Result<(), StorageError> {
            // FIX014.12：迟到保存可能携带已删除宿主 id；blocks 无外键，必须在此显式
            // 拒绝，否则会写入永远不可见的孤儿块。
            self.require_owner(owner, owner_id)?;
            // FIX014.46：跨宿主陈旧 id 会命中后续“已删除行” INSERT 兜底，把别处内容
            // 静默复制过来。行不存在仍保留兜底（撤销已硬删除的文本行需要它）；
            // owner 指向其它宿主则整体拒绝。
            for block in blocks {
                if block.id > 0 {
                    let owner_row: Option<(String, i64)> = self
                        .conn
                        .query_row(
                            "SELECT owner_kind, owner_id FROM blocks WHERE id = ?1",
                            [block.id],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()?;
                    if let Some((kind, id)) = owner_row {
                        if kind != owner_kind || id != owner_id {
                            return Err(StorageError::ReorderMismatch(format!(
                                "块 id 属于其他宿主：{}",
                                block.id
                            )));
                        }
                    }
                }
            }
            let existing: HashMap<i64, (String, Option<String>, Option<String>)> = self
                .conn
                .prepare(
                    "SELECT id, kind, image_file, source_url
                     FROM blocks WHERE owner_kind = ?1 AND owner_id = ?2",
                )?
                .query_map(rusqlite::params![owner_kind, owner_id], |row| {
                    Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?)))
                })?
                .collect::<Result<HashMap<_, _>, _>>()?;
            for (id, (kind, _, source)) in &existing {
                let id = *id;
                if keep_ids.contains(&id) {
                    continue;
                }
                // FIX018.6：图块与“下载中”文本都软删除（后者保留 source_url 供撤销复活）；
                // 普通文本仍硬删除，避免无意义行堆积。
                if kind == "image" || (kind == "text" && source.is_some()) {
                    self.conn.execute(
                        "UPDATE blocks SET deleted_at = COALESCE(deleted_at, ?4)
                         WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
                        rusqlite::params![id, owner_kind, owner_id, deleted_at],
                    )?;
                } else {
                    self.conn.execute(
                        "DELETE FROM blocks WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
                        rusqlite::params![id, owner_kind, owner_id],
                    )?;
                }
            }
            for (i, block) in blocks.iter().enumerate() {
                match block.kind {
                    BlockKind::Text => {
                        let text = block.text.as_str();
                        if block.id > 0 {
                            // PATCH002.76 写序守卫：后台图已升级 / 失败降级后，切源或收场的
                            // 迟到保存可能仍带“下载中…”占位或原 URL —— 识别为旧态，只改序，
                            // 不把图块/降级文本写回旧占位。用户真正编辑（文本既非占位也非
                            // source_url）仍正常降级，不挡撤销。
                            let current: Option<(String, String, Option<String>)> = self
                                .conn
                                .query_row(
                                    "SELECT kind, text, source_url FROM blocks
                                     WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
                                    rusqlite::params![block.id, owner_kind, owner_id],
                                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                                )
                                .optional()?;
                            // FIX015.2：**本地图块**（无 source_url）id 不得原地降级为文本——
                            // 那会清 image_file 并在提交后释放原图，撤销/粘贴失败恢复都无法找回。
                            if current.as_ref().is_some_and(|(kind, _, source)| {
                                kind == "image" && source.is_none()
                            }) {
                                return Err(StorageError::ReorderMismatch(format!(
                                    "本地图块不能原地降级为文本块：{}",
                                    block.id
                                )));
                            }
                            if let Some((kind, cur_text, Some(source))) = current {
                                let stale = match kind.as_str() {
                                    "image" => {
                                        text == PENDING_IMAGE_TEXT || text == source.as_str()
                                    }
                                    "text" if cur_text == PENDING_IMAGE_TEXT => {
                                        text == PENDING_IMAGE_TEXT
                                    }
                                    "text" if cur_text == source.as_str() => {
                                        text == PENDING_IMAGE_TEXT || text == source.as_str()
                                    }
                                    _ => false,
                                };
                                if stale {
                                    if kind == "text" {
                                        self.conn.execute(
                                            "UPDATE blocks SET sort_order = ?4, deleted_at = NULL
                                             WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
                                            rusqlite::params![
                                                block.id, owner_kind, owner_id, i as i64
                                            ],
                                        )?;
                                    } else {
                                        self.conn.execute(
                                            "UPDATE blocks SET sort_order = ?4
                                             WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
                                            rusqlite::params![
                                                block.id, owner_kind, owner_id, i as i64
                                            ],
                                        )?;
                                    }
                                    continue;
                                }
                            }
                            let changed = self.conn.execute(
                                "UPDATE blocks SET sort_order = ?4, kind = 'text', text = ?5,
                                     image_hash = NULL, image_file = NULL, image_origin = NULL,
                                     source_url = CASE WHEN ?5 = ?6 AND source_url IS NOT NULL
                                                       THEN source_url ELSE NULL END,
                                     deleted_at = NULL
                                 WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
                                rusqlite::params![
                                    block.id,
                                    owner_kind,
                                    owner_id,
                                    i as i64,
                                    text,
                                    PENDING_IMAGE_TEXT
                                ],
                            )?;
                            if changed == 0 {
                                // PATCH002.72 C7：旧行可能已被删除（撤销“粘贴替换选区”要把
                                // 被删的行写回）→ 按新块插入（内容保真；id 换新）。
                                self.conn.execute(
                                    "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text)
                                     VALUES (?1, ?2, ?3, 'text', ?4)",
                                    rusqlite::params![owner_kind, owner_id, i as i64, text],
                                )?;
                            }
                        } else {
                            self.conn.execute(
                                "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text)
                                 VALUES (?1, ?2, ?3, 'text', ?4)",
                                rusqlite::params![owner_kind, owner_id, i as i64, text],
                            )?;
                        }
                    }
                    BlockKind::Image => {
                        // FIX015.18：图块只可能来自粘贴命令（落盘 + hash 已就位）——
                        // 必须命中原生图块行（kind=image 且 image_file 非空），
                        // 禁止把文本行改 kind 成幽灵图块，也禁止复用无文件图块。
                        let Some((kind, image_file, _)) = existing.get(&block.id) else {
                            return Err(StorageError::NotFound(block.id));
                        };
                        if kind != "image" || image_file.is_none() {
                            return Err(StorageError::ReorderMismatch(format!(
                                "图块 id 不是有效图块：{}",
                                block.id
                            )));
                        }
                        self.conn.execute(
                            "UPDATE blocks SET sort_order = ?4, kind = 'image',
                                 deleted_at = NULL
                             WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
                            rusqlite::params![block.id, owner_kind, owner_id, i as i64],
                        )?;
                    }
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => self.commit_transaction("块写入")?,
            Err(err) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("块写入事务回滚失败：{rollback}"));
                }
                return Err(err);
            }
        }
        // PATCH002.56 口径改定（2026-10-19）：storage **不自行补块** —— 末块不变量由**前端在保存点**
        // 唯一负责（两边都管会导致"补 → 下次保存被差分删"的来回抖动）
        // FIX016.5：提交后只收集不再被引用的文件夹，生产调用方锁外复核释放。
        let saved = self.blocks(owner, owner_id)?;
        let surviving = self.block_image_paths(owner, owner_id)?;
        let folders = collect_folders(
            &old_paths
                .into_iter()
                .filter(|rel| !surviving.contains(rel))
                .collect::<Vec<_>>(),
        );
        Ok((saved, folders))
    }

    /// 宿主存在性校验（PL028）：note → todos；bubble → bubbles 薄壳；board → 固定 1 号。
    pub(crate) fn require_owner(
        &self,
        owner: BlockOwner,
        owner_id: i64,
    ) -> Result<(), StorageError> {
        match owner {
            BlockOwner::Note => {
                let exists: Option<i64> = self
                    .conn
                    .query_row("SELECT id FROM todos WHERE id = ?1", [owner_id], |row| {
                        row.get(0)
                    })
                    .optional()?;
                exists.ok_or(StorageError::NotFound(owner_id))?;
            }
            BlockOwner::Bubble => {
                let exists: Option<i64> = self
                    .conn
                    .query_row("SELECT id FROM bubbles WHERE id = ?1", [owner_id], |row| {
                        row.get(0)
                    })
                    .optional()?;
                exists.ok_or(StorageError::NotFound(owner_id))?;
            }
            BlockOwner::Board => {
                if owner_id != BOARD_OWNER_ID {
                    return Err(StorageError::NotFound(owner_id));
                }
            }
        }
        Ok(())
    }

    /// 粘贴插图兼容入口：旧调用方在 storage 锁内直接调用；生产热路径走
    /// `add_block_image_prepared`（preview 在锁外预生成）。
    #[allow(clippy::too_many_arguments)]
    pub fn add_block_image(
        &self,
        owner: BlockOwner,
        images_dir: &Path,
        owner_id: i64,
        block_id: i64,
        before: &str,
        after: &str,
        bytes: &[u8],
        orig_name: Option<&str>,
        stamp: &str,
    ) -> Result<Vec<Block>, StorageError> {
        let preview = crate::clipboard_image::generate_preview(bytes);
        self.add_block_image_prepared(
            owner,
            images_dir,
            owner_id,
            block_id,
            before,
            after,
            bytes,
            orig_name,
            stamp,
            preview.as_deref(),
            None,
            None,
        )
    }

    /// 粘贴插图（PL028 泛化）：图片字节 → **同 owner 同 hash 复用同一文件**（域内引用
    /// 计数，命中不写盘）或新落盘 `{owner}_{stamp}_{n}/…` → 事务内把 `block_id` 的文本
    /// 按 `before` / `after` 切成两块 + 中间插图块（保持 sort_order 连续）→ 返回新块列表。
    /// 调用方须先 `prepare_image` 与 `validate_blocks`；`preview` 由调用方在锁外预生成。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add_block_image_prepared(
        &self,
        owner: BlockOwner,
        images_dir: &Path,
        owner_id: i64,
        block_id: i64,
        before: &str,
        after: &str,
        bytes: &[u8],
        orig_name: Option<&str>,
        stamp: &str,
        preview: Option<&[u8]>,
        prepared: Option<&PreparedImageFile>,
        existing_rel: Option<&str>,
    ) -> Result<Vec<Block>, StorageError> {
        // ⓪ 目标块必须先存在（PATCH002.46，同 `insert_block_parts`）——校验先于任何落盘
        self.require_block(owner, owner_id, block_id)?;
        // ① 落盘或复用：生产路径由调用方锁外准备（prepared Some）；兼容入口仍在此落盘。
        // FIX018.5：同 hash 已有文件时由调用方传入 existing_rel，锁内不再重复 ensure/解码。
        let (hash, rel) = if let Some(rel) = existing_rel {
            (fnv1a_hex(bytes), rel.to_string())
        } else {
            match prepared {
                Some(file) => (file.hash.clone(), file.rel.clone()),
                None => {
                    match self.write_block_image_prepared(
                        owner, images_dir, bytes, orig_name, stamp, preview,
                    ) {
                        Ok(pair) => pair,
                        Err(err) => {
                            self.sweep_after_failed_write(owner, images_dir); // 写盘半途失败：补偿清扫
                            return Err(err);
                        }
                    }
                }
            }
        };
        let origin = owner.paste_origin();
        let owner_kind = owner.as_str();
        let owns_files = prepared.is_none() && existing_rel.is_none();
        if let Err(err) = self.conn.execute_batch("BEGIN") {
            if owns_files {
                self.sweep_after_failed_write(owner, images_dir);
            }
            return Err(err.into());
        }
        let result = (|| -> Result<Vec<Block>, StorageError> {
            let order: Option<i64> = self
                .conn
                .query_row(
                    "SELECT sort_order FROM blocks
                     WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3 AND deleted_at IS NULL",
                    rusqlite::params![block_id, owner_kind, owner_id],
                    |row| row.get(0),
                )
                .optional()?;
            let order = order.ok_or(StorageError::NotFound(block_id))?;
            let follows: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM blocks
                 WHERE owner_kind = ?1 AND owner_id = ?2 AND sort_order > ?3
                   AND deleted_at IS NULL",
                rusqlite::params![owner_kind, owner_id, order],
                |row| row.get(0),
            )?;
            // FIX020.1：pending 占位是后台任务的 block_id 锚点，禁止顶替/切分/清 source_url。
            // 新图整体插在整段占位前（before 为空）或后（其余情况），原占位保持原样。
            if self.pending_image_target(owner, owner_id, block_id)? {
                let insert_before = before.trim().is_empty();
                if insert_before {
                    self.conn.execute(
                        "UPDATE blocks SET sort_order = sort_order + 1
                         WHERE owner_kind = ?1 AND owner_id = ?2 AND sort_order >= ?3
                           AND deleted_at IS NULL",
                        rusqlite::params![owner_kind, owner_id, order],
                    )?;
                } else {
                    self.conn.execute(
                        "UPDATE blocks SET sort_order = sort_order + 1
                         WHERE owner_kind = ?1 AND owner_id = ?2 AND sort_order > ?3
                           AND deleted_at IS NULL",
                        rusqlite::params![owner_kind, owner_id, order],
                    )?;
                }
                let image_order = if insert_before { order } else { order + 1 };
                self.conn.execute(
                    "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind,
                         image_hash, image_file, image_origin)
                     VALUES (?1, ?2, ?3, 'image', ?4, ?5, ?6)",
                    rusqlite::params![owner_kind, owner_id, image_order, hash, rel, origin],
                )?;
                self.ensure_text_block_after_pending(owner, owner_id, 1)?;
                self.ensure_trailing_text_block(owner, owner_id)?;
            } else {
                // PATCH002 建块规则：上段为空 → 原块**改图块**（顶替，不留前导空块）；
                // 下段为空 → 不留尾块，**但图成为整条最后一块时补一个空文本块**（否则图后无法输入）
                let keep_before = !before.trim().is_empty();
                let keep_after = !after.trim().is_empty();
                let tail_blank = !keep_after && follows == 0;
                let shift = i64::from(keep_before) + i64::from(keep_after) + i64::from(tail_blank);
                // 该块之后的块后移（腾出新增块的位置）
                self.conn.execute(
                    "UPDATE blocks SET sort_order = sort_order + ?4
                     WHERE owner_kind = ?1 AND owner_id = ?2 AND sort_order > ?3
                       AND deleted_at IS NULL",
                    rusqlite::params![owner_kind, owner_id, order, shift],
                )?;
                let mut next = order + 1;
                if keep_before {
                    // 原块保留为「上段」文本块，图块插在其后；若它仍是下载中占位，保留 source_url
                    self.conn.execute(
                        "UPDATE blocks SET text = ?4, kind = 'text',
                             image_hash = NULL, image_file = NULL, image_origin = NULL,
                             source_url = CASE WHEN ?4 = ?5 AND source_url IS NOT NULL
                                               THEN source_url ELSE NULL END,
                             deleted_at = NULL
                         WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
                        rusqlite::params![
                            block_id,
                            owner_kind,
                            owner_id,
                            before,
                            PENDING_IMAGE_TEXT
                        ],
                    )?;
                    self.conn.execute(
                        "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind,
                             image_hash, image_file, image_origin)
                         VALUES (?1, ?2, ?3, 'image', ?4, ?5, ?6)",
                        rusqlite::params![owner_kind, owner_id, next, hash, rel, origin],
                    )?;
                    next += 1;
                } else {
                    // 上段为空：原块直接变图块（顶替，不留前导空块）
                    self.conn.execute(
                        "UPDATE blocks SET kind = 'image', text = '',
                             image_hash = ?4, image_file = ?5, image_origin = ?6,
                             source_url = NULL, deleted_at = NULL
                         WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
                        rusqlite::params![block_id, owner_kind, owner_id, hash, rel, origin],
                    )?;
                }
                if keep_after {
                    self.conn.execute(
                        "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text)
                         VALUES (?1, ?2, ?3, 'text', ?4)",
                        rusqlite::params![owner_kind, owner_id, next, after],
                    )?;
                    next += 1;
                }
                if tail_blank {
                    self.conn.execute(
                        "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text)
                         VALUES (?1, ?2, ?3, 'text', '')",
                        rusqlite::params![owner_kind, owner_id, next],
                    )?;
                }
                self.ensure_text_block_after_pending(owner, owner_id, 0)?;
                self.ensure_trailing_text_block(owner, owner_id)?;
            }
            self.blocks(owner, owner_id)
        })();
        match result {
            Ok(saved) => {
                if let Err(err) = self.commit_transaction("插图写入") {
                    if owns_files {
                        self.sweep_after_failed_write(owner, images_dir);
                    }
                    return Err(err);
                }
                Ok(saved)
            }
            Err(err) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("插图事务回滚失败：{rollback}"));
                }
                if owns_files {
                    self.sweep_after_failed_write(owner, images_dir); // PATCH002.46 补偿：刚落下的图不留孤儿
                }
                Err(err)
            }
        }
    }

    /// FIX017.5 / PL028：按内容 hash 查同 owner 已有图片相对路径（只读 DB，供锁外
    /// 准备文件前使用；域内复用，不做跨域去重）。
    pub(crate) fn image_rel_by_hash(
        &self,
        owner: BlockOwner,
        hash: &str,
    ) -> Result<Option<String>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT image_file FROM blocks
                 WHERE owner_kind = ?1 AND image_hash = ?2 AND image_file IS NOT NULL
                 LIMIT 1",
                rusqlite::params![owner.as_str(), hash],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// 落盘一张块图（PATCH002.76 变体）：预览由调用方**在 storage 锁外**预生成，
    /// 锁内只做去重查询 + 写原图/预览，避免后台大图解码堵住 300ms 自动保存。
    fn write_block_image_prepared(
        &self,
        owner: BlockOwner,
        images_dir: &Path,
        bytes: &[u8],
        orig_name: Option<&str>,
        stamp: &str,
        preview: Option<&[u8]>,
    ) -> Result<(String, String), StorageError> {
        let hash = fnv1a_hex(bytes);
        if let Some(rel) = self.image_rel_by_hash(owner, &hash)? {
            ensure_existing_image_file(images_dir, &rel, bytes, preview);
            return Ok((hash, rel));
        }
        let prepared =
            prepare_owner_image_file(owner, images_dir, bytes, orig_name, stamp, preview)?;
        Ok((prepared.hash, prepared.rel))
    }

    /// 多段粘贴兼容入口：旧调用方在 storage 锁内直接调用；生产热路径走
    /// `insert_block_parts_prepared`（preview 在锁外预生成）。
    #[allow(clippy::too_many_arguments)]
    pub fn insert_block_parts(
        &self,
        owner: BlockOwner,
        images_dir: &Path,
        owner_id: i64,
        block_id: i64,
        before: &str,
        after: &str,
        parts: &[NotePastePart],
        stamp: &str,
    ) -> Result<(Vec<Block>, Vec<i64>), StorageError> {
        let previews: Vec<Option<Vec<u8>>> = parts
            .iter()
            .map(|part| match part {
                NotePastePart::Image { bytes, .. } => {
                    crate::clipboard_image::generate_preview(bytes)
                }
                NotePastePart::Text(_) | NotePastePart::PendingImage { .. } => None,
            })
            .collect();
        self.insert_block_parts_prepared(
            owner, images_dir, owner_id, block_id, before, after, parts, stamp, &previews, None,
        )
    }

    /// # 性能边界（FIX016.5）
    /// 本函数仍在**调用方 storage 锁内**写多图文件（依赖目标块快照、批内 hash 去重和
    /// 同一事务的排序原子性；两阶段拆分会扩大竞态面）。单次输入受 HTML 2MB / 100 块上限
    /// 约束，锁内 I/O 是有界成本；此处不拆事务，作为已登记的性能取舍。
    ///
    /// 多段粘贴（PL028 泛化）：把 `block_id` 的文本按 `before` / `after` 切开，中间按序
    /// 插入「文本段 / 图段 / 远端图占位段」（保持 sort_order 连续）→ 返回（新块列表,
    /// **与 parts 同序的块 id**）。建块规则沿单图插入同款：上段为空 → 原块**顶替**为序列
    /// 首段；下段为空 → 不留尾块，但序列末段是图（含远端占位）且其后无块时补一个空文本块；
    /// 保底 = 结果无文本块则补一个。**远端占位按“升级后”口径算文本块**。
    #[allow(clippy::too_many_arguments)]
    pub fn insert_block_parts_prepared(
        &self,
        owner: BlockOwner,
        images_dir: &Path,
        owner_id: i64,
        block_id: i64,
        before: &str,
        after: &str,
        parts: &[NotePastePart],
        stamp: &str,
        previews: &[Option<Vec<u8>>],
        prepared_images: Option<&[Option<(String, String)>]>,
    ) -> Result<(Vec<Block>, Vec<i64>), StorageError> {
        // ⓪ 目标块必须先存在（PATCH002.46）：幻影块 id=0 / 跨宿主陈旧 id 此前都在**落盘
        // 之后**才失败 → 留下孤儿夹（PATCH002.41）；校验前移到任何文件写入之前
        self.require_block(owner, owner_id, block_id)?;
        let owner_kind = owner.as_str();
        let origin = owner.paste_origin();
        let owns_files = prepared_images.is_none();
        let images: Vec<Option<(String, String)>> = if let Some(prepared) = prepared_images {
            debug_assert_eq!(prepared.len(), parts.len());
            prepared.to_vec()
        } else {
            // ① 先落盘全部图段（事务外：文件 IO 不该拖住事务；同 hash 去重保证幂等）。
            // FIX014.14：本批第一张图尚未入 DB，后续同图查库查不到——必须用批内
            // hash→rel 表复用，否则同一段 HTML 里的重复图片会落两份文件。
            let mut images: Vec<Option<(String, String)>> = Vec::with_capacity(parts.len());
            let mut batch_images: HashMap<String, (String, String)> = HashMap::new();
            let written = (|| -> Result<(), StorageError> {
                for (i, part) in parts.iter().enumerate() {
                    match part {
                        NotePastePart::Image { bytes, orig_name } => {
                            let hash = fnv1a_hex(bytes);
                            let pair = match batch_images.get(&hash) {
                                Some(pair) => pair.clone(),
                                None => {
                                    let pair = self.write_block_image_prepared(
                                        owner,
                                        images_dir,
                                        bytes,
                                        orig_name.as_deref(),
                                        stamp,
                                        previews.get(i).and_then(|p| p.as_deref()),
                                    )?;
                                    batch_images.insert(hash, pair.clone());
                                    pair
                                }
                            };
                            images.push(Some(pair));
                        }
                        NotePastePart::Text(_) | NotePastePart::PendingImage { .. } => {
                            images.push(None)
                        }
                    }
                }
                Ok(())
            })();
            if let Err(err) = written {
                self.sweep_after_failed_write(owner, images_dir); // 写盘半途失败：补偿清扫（不留半份）
                return Err(err);
            }
            images
        };
        if let Err(err) = self.conn.execute_batch("BEGIN") {
            if owns_files {
                self.sweep_after_failed_write(owner, images_dir);
            }
            return Err(err.into());
        }
        let result = (|| -> Result<(Vec<Block>, Vec<i64>), StorageError> {
            let order: Option<i64> = self
                .conn
                .query_row(
                    "SELECT sort_order FROM blocks
                     WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3 AND deleted_at IS NULL",
                    rusqlite::params![block_id, owner_kind, owner_id],
                    |row| row.get(0),
                )
                .optional()?;
            let order = order.ok_or(StorageError::NotFound(block_id))?;
            let follows: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM blocks
                 WHERE owner_kind = ?1 AND owner_id = ?2 AND sort_order > ?3
                   AND deleted_at IS NULL",
                rusqlite::params![owner_kind, owner_id, order],
                |row| row.get(0),
            )?;
            // PATCH002.76：与 parts 同序的块 id——后台任务按 id 精准定位占位块，
            // 不靠 URL 文本反查（重复 URL 会歧义）
            let mut part_ids: Vec<i64> = Vec::with_capacity(parts.len());
            // FIX020.1：pending 占位是后台任务锚点，粘贴只在其前后插入，绝不改写原块。
            if self.pending_image_target(owner, owner_id, block_id)? {
                let insert_before = before.trim().is_empty();
                let shift = parts.len() as i64;
                if insert_before {
                    self.conn.execute(
                        "UPDATE blocks SET sort_order = sort_order + ?4
                         WHERE owner_kind = ?1 AND owner_id = ?2 AND sort_order >= ?3
                           AND deleted_at IS NULL",
                        rusqlite::params![owner_kind, owner_id, order, shift],
                    )?;
                } else {
                    self.conn.execute(
                        "UPDATE blocks SET sort_order = sort_order + ?4
                         WHERE owner_kind = ?1 AND owner_id = ?2 AND sort_order > ?3
                           AND deleted_at IS NULL",
                        rusqlite::params![owner_kind, owner_id, order, shift],
                    )?;
                }
                let mut next = if insert_before { order } else { order + 1 };
                for (i, part) in parts.iter().enumerate() {
                    match part {
                        NotePastePart::Text(text) => {
                            self.conn.execute(
                                "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text)
                                 VALUES (?1, ?2, ?3, 'text', ?4)",
                                rusqlite::params![owner_kind, owner_id, next, text],
                            )?;
                            part_ids.push(self.conn.last_insert_rowid());
                            next += 1;
                        }
                        NotePastePart::Image { .. } => {
                            let (hash, rel) = images[i].clone().unwrap_or_default();
                            self.conn.execute(
                                "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind,
                                     image_hash, image_file, image_origin)
                                 VALUES (?1, ?2, ?3, 'image', ?4, ?5, ?6)",
                                rusqlite::params![owner_kind, owner_id, next, hash, rel, origin],
                            )?;
                            part_ids.push(self.conn.last_insert_rowid());
                            next += 1;
                        }
                        NotePastePart::PendingImage { url } => {
                            self.conn.execute(
                                "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind,
                                     text, source_url)
                                 VALUES (?1, ?2, ?3, 'text', ?4, ?5)",
                                rusqlite::params![
                                    owner_kind,
                                    owner_id,
                                    next,
                                    PENDING_IMAGE_TEXT,
                                    url
                                ],
                            )?;
                            part_ids.push(self.conn.last_insert_rowid());
                            next += 1;
                        }
                    }
                }
                let pending_to_upgrade = 1 + parts
                    .iter()
                    .filter(|part| matches!(part, NotePastePart::PendingImage { .. }))
                    .count() as i64;
                self.ensure_text_block_after_pending(owner, owner_id, pending_to_upgrade)?;
                self.ensure_trailing_text_block(owner, owner_id)?;
            } else {
                let keep_before = !before.trim().is_empty();
                let keep_after = !after.trim().is_empty();
                // 远端占位在“升级后”会变图块 → 末块/文本块兜底按图段口径算
                let last_is_image = matches!(
                    parts.last(),
                    Some(NotePastePart::Image { .. } | NotePastePart::PendingImage { .. })
                );
                let pending_count = parts
                    .iter()
                    .filter(|part| matches!(part, NotePastePart::PendingImage { .. }))
                    .count() as i64;
                let tail_blank = !keep_after && follows == 0 && last_is_image;
                let shift = i64::from(keep_before)
                    + i64::from(keep_after)
                    + i64::from(tail_blank)
                    + parts.len() as i64;
                self.conn.execute(
                    "UPDATE blocks SET sort_order = sort_order + ?4
                     WHERE owner_kind = ?1 AND owner_id = ?2 AND sort_order > ?3
                       AND deleted_at IS NULL",
                    rusqlite::params![owner_kind, owner_id, order, shift],
                )?;
                let mut next = order + 1;
                if keep_before {
                    // FIX018.6：占位上下文中插入图片时，上段仍是占位则保留 source_url。
                    self.conn.execute(
                        "UPDATE blocks SET text = ?4, kind = 'text',
                             image_hash = NULL, image_file = NULL, image_origin = NULL,
                             source_url = CASE WHEN ?4 = ?5 AND source_url IS NOT NULL
                                               THEN source_url ELSE NULL END,
                             deleted_at = NULL
                         WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
                        rusqlite::params![
                            block_id,
                            owner_kind,
                            owner_id,
                            before,
                            PENDING_IMAGE_TEXT
                        ],
                    )?;
                }
                for (i, part) in parts.iter().enumerate() {
                    // 上段为空时原块顶替为序列首段（不留前导空块）——文本 / 图 / 远端占位三态同款
                    let reuse_original = !keep_before && i == 0;
                    match part {
                        NotePastePart::Text(text) => {
                            if reuse_original {
                                self.conn.execute(
                                    "UPDATE blocks SET kind = 'text', text = ?4,
                                         image_hash = NULL, image_file = NULL, image_origin = NULL,
                                         source_url = CASE WHEN ?4 = ?5 AND source_url IS NOT NULL
                                                           THEN source_url ELSE NULL END
                                     WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
                                    rusqlite::params![
                                        block_id,
                                        owner_kind,
                                        owner_id,
                                        text,
                                        PENDING_IMAGE_TEXT
                                    ],
                                )?;
                                part_ids.push(block_id);
                                continue;
                            }
                            self.conn.execute(
                                "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text)
                                 VALUES (?1, ?2, ?3, 'text', ?4)",
                                rusqlite::params![owner_kind, owner_id, next, text],
                            )?;
                            part_ids.push(self.conn.last_insert_rowid());
                            next += 1;
                        }
                        NotePastePart::Image { .. } => {
                            let (hash, rel) = images[i].clone().unwrap_or_default();
                            if reuse_original {
                                self.conn.execute(
                                    "UPDATE blocks SET kind = 'image', text = '',
                                         image_hash = ?4, image_file = ?5, image_origin = ?6,
                                         source_url = NULL, deleted_at = NULL
                                     WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
                                    rusqlite::params![
                                        block_id, owner_kind, owner_id, hash, rel, origin
                                    ],
                                )?;
                                part_ids.push(block_id);
                                continue;
                            }
                            self.conn.execute(
                                "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind,
                                     image_hash, image_file, image_origin)
                                 VALUES (?1, ?2, ?3, 'image', ?4, ?5, ?6)",
                                rusqlite::params![owner_kind, owner_id, next, hash, rel, origin],
                            )?;
                            part_ids.push(self.conn.last_insert_rowid());
                            next += 1;
                        }
                        NotePastePart::PendingImage { url } => {
                            if reuse_original {
                                self.conn.execute(
                                    "UPDATE blocks SET kind = 'text', text = ?4,
                                         image_hash = NULL, image_file = NULL, image_origin = NULL,
                                         source_url = ?5
                                     WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
                                    rusqlite::params![
                                        block_id,
                                        owner_kind,
                                        owner_id,
                                        PENDING_IMAGE_TEXT,
                                        url
                                    ],
                                )?;
                                part_ids.push(block_id);
                                continue;
                            }
                            self.conn.execute(
                                "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind,
                                     text, source_url)
                                 VALUES (?1, ?2, ?3, 'text', ?4, ?5)",
                                rusqlite::params![
                                    owner_kind,
                                    owner_id,
                                    next,
                                    PENDING_IMAGE_TEXT,
                                    url
                                ],
                            )?;
                            part_ids.push(self.conn.last_insert_rowid());
                            next += 1;
                        }
                    }
                }
                if keep_after {
                    self.conn.execute(
                        "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text)
                         VALUES (?1, ?2, ?3, 'text', ?4)",
                        rusqlite::params![owner_kind, owner_id, next, after],
                    )?;
                    next += 1;
                }
                if tail_blank {
                    self.conn.execute(
                        "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text)
                         VALUES (?1, ?2, ?3, 'text', '')",
                        rusqlite::params![owner_kind, owner_id, next],
                    )?;
                }
                self.ensure_text_block_after_pending(owner, owner_id, pending_count)?;
                self.ensure_trailing_text_block(owner, owner_id)?;
            }
            let saved = self.blocks(owner, owner_id)?;
            Ok((saved, part_ids))
        })();
        match result {
            Ok((saved, part_ids)) => {
                if let Err(err) = self.commit_transaction("多段粘贴") {
                    if owns_files {
                        self.sweep_after_failed_write(owner, images_dir);
                    }
                    return Err(err);
                }
                Ok((saved, part_ids))
            }
            Err(err) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("多段粘贴事务回滚失败：{rollback}"));
                }
                if owns_files {
                    self.sweep_after_failed_write(owner, images_dir); // PATCH002.46 补偿：刚落下的图不留孤儿
                }
                Err(err)
            }
        }
    }

    /// FIX020.1 / PL028：判断目标块是否仍是待下载占位（文本 + 哨兵 + source_url 三条件）。
    /// 粘贴与保存路径据此把 pending 块当作不可拆分原子，避免后台任务按旧 block_id 失配。
    pub(crate) fn pending_image_target(
        &self,
        owner: BlockOwner,
        owner_id: i64,
        block_id: i64,
    ) -> Result<bool, StorageError> {
        let current: Option<(String, String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT kind, text, source_url FROM blocks
                 WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3 AND deleted_at IS NULL",
                rusqlite::params![block_id, owner.as_str(), owner_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        Ok(current.is_some_and(|(kind, text, source)| {
            kind == "text" && text == PENDING_IMAGE_TEXT && source.is_some()
        }))
    }

    /// FIX017.5：后台图前先锁内确认占位仍匹配（锁外准备文件前）。
    pub(crate) fn pending_image_matches(
        &self,
        owner: BlockOwner,
        owner_id: i64,
        block_id: i64,
        expected_url: &str,
    ) -> Result<bool, StorageError> {
        let current: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT text, source_url FROM blocks
                 WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3
                   AND kind = 'text' AND deleted_at IS NULL",
                rusqlite::params![block_id, owner.as_str(), owner_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(current.is_some_and(|(text, source)| {
            text == PENDING_IMAGE_TEXT && source.as_deref() == Some(expected_url)
        }))
    }

    /// FIX019.6：保证 owner 至少有一个 active 文本块。后台图升级后若原占位是唯一文本块，
    /// 升级会把 DB 留在“仅图块”状态；此处只在明确升级路径补一个空文本块，普通保存仍由
    /// 前端 `normalizeBlocks` 负责，避免两边重复补块。
    fn ensure_active_text_block(
        &self,
        owner: BlockOwner,
        owner_id: i64,
    ) -> Result<(), StorageError> {
        let owner_kind = owner.as_str();
        let has_text: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM blocks
             WHERE owner_kind = ?1 AND owner_id = ?2 AND kind = 'text' AND deleted_at IS NULL)",
            rusqlite::params![owner_kind, owner_id],
            |row| row.get(0),
        )?;
        if has_text {
            return Ok(());
        }
        let next_order: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM blocks
             WHERE owner_kind = ?1 AND owner_id = ?2",
            rusqlite::params![owner_kind, owner_id],
            |row| row.get(0),
        )?;
        self.conn.execute(
            "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text)
             VALUES (?1, ?2, ?3, 'text', '')",
            rusqlite::params![owner_kind, owner_id, next_order],
        )?;
        Ok(())
    }

    /// FIX020.1：事务内校验“至少一个文本块”，并按 **升级后** 口径扣除 pending 文本块。
    /// `pending_to_upgrade` = 本次会被后台任务改成图块的文本行数；普通保存传 0。
    fn ensure_text_block_after_pending(
        &self,
        owner: BlockOwner,
        owner_id: i64,
        pending_to_upgrade: i64,
    ) -> Result<(), StorageError> {
        let owner_kind = owner.as_str();
        let texts: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM blocks
             WHERE owner_kind = ?1 AND owner_id = ?2 AND kind = 'text' AND deleted_at IS NULL",
            rusqlite::params![owner_kind, owner_id],
            |row| row.get(0),
        )?;
        if texts - pending_to_upgrade > 0 {
            return Ok(());
        }
        let last: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM blocks
             WHERE owner_kind = ?1 AND owner_id = ?2 AND deleted_at IS NULL",
            rusqlite::params![owner_kind, owner_id],
            |row| row.get(0),
        )?;
        self.conn.execute(
            "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text)
             VALUES (?1, ?2, ?3, 'text', '')",
            rusqlite::params![owner_kind, owner_id, last],
        )?;
        Ok(())
    }

    /// PL028：保证末块不是图块（图后必须可继续输入）。后台升级 / pending 粘贴路径会
    /// 把占位或尾部改成图块，这里补一个尾部空文本块；普通保存仍由前端在保存点归一化。
    fn ensure_trailing_text_block(
        &self,
        owner: BlockOwner,
        owner_id: i64,
    ) -> Result<(), StorageError> {
        let owner_kind = owner.as_str();
        let last_kind: Option<String> = self
            .conn
            .query_row(
                "SELECT kind FROM blocks
                 WHERE owner_kind = ?1 AND owner_id = ?2 AND deleted_at IS NULL
                 ORDER BY sort_order DESC, id DESC LIMIT 1",
                rusqlite::params![owner_kind, owner_id],
                |row| row.get(0),
            )
            .optional()?;
        if last_kind.as_deref() != Some("image") {
            return Ok(());
        }
        let next: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM blocks
             WHERE owner_kind = ?1 AND owner_id = ?2 AND deleted_at IS NULL",
            rusqlite::params![owner_kind, owner_id],
            |row| row.get(0),
        )?;
        self.conn.execute(
            "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text)
             VALUES (?1, ?2, ?3, 'text', '')",
            rusqlite::params![owner_kind, owner_id, next],
        )?;
        Ok(())
    }

    /// 后台下载成功（PATCH002.76 / PL028 泛化）：占位文本块 → 图块。条件更新（文本仍为
    /// 占位、source_url 仍匹配）防用户已编辑/删除；失败返回 None，文件由补偿清扫回收。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn complete_pending_image(
        &self,
        owner: BlockOwner,
        images_dir: &Path,
        owner_id: i64,
        block_id: i64,
        expected_url: &str,
        bytes: &[u8],
        orig_name: Option<&str>,
        preview: Option<&[u8]>,
        stamp: &str,
        prepared: Option<&PreparedImageFile>,
        existing_rel: Option<&str>,
    ) -> Result<Option<Block>, StorageError> {
        let owner_kind = owner.as_str();
        let current: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT text, source_url FROM blocks
                 WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3
                   AND kind = 'text' AND deleted_at IS NULL",
                rusqlite::params![block_id, owner_kind, owner_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((text, source)) = current else {
            return Ok(None);
        };
        if text != PENDING_IMAGE_TEXT || source.as_deref() != Some(expected_url) {
            return Ok(None);
        }
        let owns_files = prepared.is_none() && existing_rel.is_none();
        let (hash, rel) = if let Some(rel) = existing_rel {
            (fnv1a_hex(bytes), rel.to_string())
        } else if let Some(file) = prepared {
            (file.hash.clone(), file.rel.clone())
        } else {
            match self
                .write_block_image_prepared(owner, images_dir, bytes, orig_name, stamp, preview)
            {
                Ok(pair) => pair,
                Err(err) => {
                    self.sweep_after_failed_write(owner, images_dir);
                    return Err(err);
                }
            }
        };
        let origin = owner.paste_origin();
        if let Err(err) = self.conn.execute_batch("BEGIN") {
            if owns_files {
                self.sweep_after_failed_write(owner, images_dir);
            }
            return Err(StorageError::Sqlite(err));
        }
        let result = (|| -> Result<Option<Block>, StorageError> {
            let changed = self.conn.execute(
                "UPDATE blocks SET kind = 'image', text = '',
                     image_hash = ?4, image_file = ?5, image_origin = ?6,
                     source_url = ?7, deleted_at = NULL
                 WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3
                   AND kind = 'text' AND text = ?8 AND source_url = ?7
                   AND deleted_at IS NULL",
                rusqlite::params![
                    block_id,
                    owner_kind,
                    owner_id,
                    hash,
                    rel,
                    origin,
                    expected_url,
                    PENDING_IMAGE_TEXT
                ],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            self.ensure_active_text_block(owner, owner_id)?;
            self.ensure_trailing_text_block(owner, owner_id)?;
            // 更新已成功：直接按已知值构造返回，不再做一次可能失败的读回；
            // 否则“更新成功但读回失败”会让调用方误判为未提交并清理已引用文件。
            Ok(Some(Block {
                id: block_id,
                kind: BlockKind::Image,
                text: String::new(),
                image_file: Some(rel),
            }))
        })();
        match result {
            Ok(Some(block)) => {
                if let Err(err) = self.commit_transaction("远端图升级") {
                    if owns_files {
                        self.sweep_after_failed_write(owner, images_dir);
                    }
                    return Err(err);
                }
                Ok(Some(block))
            }
            Ok(None) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("远端图升级事务回滚失败：{rollback}"));
                }
                if owns_files {
                    self.sweep_after_failed_write(owner, images_dir);
                }
                Ok(None)
            }
            Err(err) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("远端图升级事务回滚失败：{rollback}"));
                }
                if owns_files {
                    self.sweep_after_failed_write(owner, images_dir);
                }
                Err(err)
            }
        }
    }

    /// 后台下载失败（PATCH002.76 / PL028 泛化）：占位文本块 → URL 文本；保留
    /// `source_url` 供 `set_blocks` 识别迟到的“下载中…”保存。返回是否命中。
    pub fn fail_pending_image(
        &self,
        owner: BlockOwner,
        owner_id: i64,
        block_id: i64,
        url: &str,
    ) -> Result<bool, StorageError> {
        let changed = self.conn.execute(
            "UPDATE blocks SET text = ?4, source_url = ?4
             WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3
               AND kind = 'text' AND text = ?5 AND source_url = ?4 AND deleted_at IS NULL",
            rusqlite::params![block_id, owner.as_str(), owner_id, url, PENDING_IMAGE_TEXT],
        )?;
        Ok(changed > 0)
    }

    /// PL029 启动迁移：旧版占位文案归一为中性文案。旧 `🖼 下载中…` 不区分
    /// `source_url` 是否为空（空孤儿也要先归一，后续 orphan 降级才能识别）；
    /// 旧 `🖼 图片` 仅匹配无 `source_url` 的降级占位。返回 `(旧下载中, 旧图片)` 行数。
    fn normalize_legacy_image_placeholders(&self) -> Result<(usize, usize), StorageError> {
        let pending = self.conn.execute(
            "UPDATE blocks SET text = ?2
             WHERE kind = 'text' AND text = ?1 AND deleted_at IS NULL",
            [LEGACY_PENDING_IMAGE_TEXT, PENDING_IMAGE_TEXT],
        )?;
        let degraded = self.conn.execute(
            "UPDATE blocks SET text = ?2
             WHERE kind = 'text' AND text = ?1 AND source_url IS NULL
               AND deleted_at IS NULL",
            [LEGACY_DEGRADED_IMAGE_TEXT, DEGRADED_IMAGE_TEXT],
        )?;
        Ok((pending, degraded))
    }

    /// 启动清扫（PATCH002.76 / PL028 三域统一）：上次进程退出时仍在“下载中…”的占位 →
    /// URL 文本；不做续传（用户定案）。返回清理行数。
    fn degrade_pending_images(&self) -> Result<usize, StorageError> {
        let changed = self.conn.execute(
            "UPDATE blocks SET text = source_url, source_url = NULL
             WHERE kind = 'text' AND text = ?1 AND source_url IS NOT NULL
               AND deleted_at IS NULL",
            [PENDING_IMAGE_TEXT],
        )?;
        // FIX018.6：source_url 因旧路径/软删除丢失的孤儿占位也要降级，不能永久“下载中…”。
        let orphaned = self.conn.execute(
            "UPDATE blocks SET text = ?2, source_url = NULL
             WHERE kind = 'text' AND text = ?1 AND source_url IS NULL
               AND deleted_at IS NULL",
            [PENDING_IMAGE_TEXT, DEGRADED_IMAGE_TEXT],
        )?;
        Ok(changed + orphaned)
    }

    /// 块重排（图块拖拽落点提交）：id 集合须与该 owner 现存块完全一致（长度/幽灵/重复），
    /// 通过则按序 UPDATE sort_order（沿 reorder_todos 先例）。
    /// **不自行补块**（PATCH002.56 口径改定 2026-10-19）：末块不变量由**前端在保存点**唯一负责
    pub fn reorder_blocks(
        &self,
        owner: BlockOwner,
        owner_id: i64,
        ids: &[i64],
    ) -> Result<(), StorageError> {
        let owner_kind = owner.as_str();
        // FIX014.11：集合校验与全部 UPDATE 同事务——中途失败不得留下部分新序。
        self.conn.execute_batch("BEGIN")?;
        let result = (|| -> Result<(), StorageError> {
            let mut existing: Vec<i64> = self
                .conn
                .prepare(
                    "SELECT id FROM blocks
                     WHERE owner_kind = ?1 AND owner_id = ?2 AND deleted_at IS NULL",
                )?
                .query_map(rusqlite::params![owner_kind, owner_id], |row| row.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            existing.sort_unstable();
            Self::validate_reorder_ids(ids, &existing, "块集")?;
            for (i, id) in ids.iter().enumerate() {
                self.conn.execute(
                    "UPDATE blocks SET sort_order = ?4
                     WHERE id = ?1 AND owner_kind = ?2 AND owner_id = ?3
                       AND deleted_at IS NULL",
                    rusqlite::params![id, owner_kind, owner_id, i as i64],
                )?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.commit_transaction("块重排")?;
                Ok(())
            }
            Err(err) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("块重排事务回滚失败：{rollback}"));
                }
                Err(err)
            }
        }
    }

    /// 气泡预览行映射（get/list 共用）：首块派生前台字段 + 含图布尔。
    /// 首块为图 → 占位文案（截图/文件按 origin + 落盘路径派生，PL029 按 locale 双语）。
    fn row_to_bubble_preview(
        row: &rusqlite::Row<'_>,
        locale: Locale,
    ) -> rusqlite::Result<BubbleItem> {
        let first_kind: Option<String> = row.get(1)?;
        let first_text: Option<String> = row.get(2)?;
        let first_file: Option<String> = row.get(3)?;
        let first_origin: Option<String> = row.get(4)?;
        let has_image = row.get::<_, i64>(5)? != 0;
        let kind = match first_kind.as_deref() {
            Some("image") => BubbleKind::Image,
            _ => BubbleKind::Text,
        };
        let text = match kind {
            BubbleKind::Image => {
                image_placeholder(locale, first_origin.as_deref(), first_file.as_deref())
            }
            BubbleKind::Text => first_text.unwrap_or_default(),
        };
        Ok(BubbleItem {
            id: row.get(0)?,
            text,
            kind,
            has_image,
        })
    }

    /// 气泡预览查询列（get/list 共用；单查询取首块 + 含图，避免 N+1）：
    /// 首块 kind/text/file/origin 用相关子查询，has_image 用 EXISTS。
    const BUBBLE_PREVIEW_COLUMNS: &str = "
        b.id,
        (SELECT kind FROM blocks bl
          WHERE bl.owner_kind = 'bubble' AND bl.owner_id = b.id AND bl.deleted_at IS NULL
          ORDER BY bl.sort_order, bl.id LIMIT 1),
        (SELECT text FROM blocks bl
          WHERE bl.owner_kind = 'bubble' AND bl.owner_id = b.id AND bl.deleted_at IS NULL
          ORDER BY bl.sort_order, bl.id LIMIT 1),
        (SELECT image_file FROM blocks bl
          WHERE bl.owner_kind = 'bubble' AND bl.owner_id = b.id AND bl.deleted_at IS NULL
          ORDER BY bl.sort_order, bl.id LIMIT 1),
        (SELECT image_origin FROM blocks bl
          WHERE bl.owner_kind = 'bubble' AND bl.owner_id = b.id AND bl.deleted_at IS NULL
          ORDER BY bl.sort_order, bl.id LIMIT 1),
        EXISTS(SELECT 1 FROM blocks bl
          WHERE bl.owner_kind = 'bubble' AND bl.owner_id = b.id
            AND bl.kind = 'image' AND bl.deleted_at IS NULL)";

    /// 气泡列表：按 sort_order 升序（拖拽序；新捕获排头插入 = 展示序与实验场
    /// unshift 语义一致，历史 id 倒序语义由迁移回填保持）；预览 = 首块派生。
    /// 默认中文（测试 / 非 UI 调用）；UI 用 `list_bubbles_with_locale`。
    pub fn list_bubbles(&self) -> Result<Vec<BubbleItem>, StorageError> {
        self.list_bubbles_with_locale(Locale::ZhCn)
    }

    /// 按指定界面语言派生图片气泡预览（PL029）。
    pub fn list_bubbles_with_locale(
        &self,
        locale: Locale,
    ) -> Result<Vec<BubbleItem>, StorageError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM bubbles b ORDER BY b.sort_order ASC, b.id ASC",
            Self::BUBBLE_PREVIEW_COLUMNS
        ))?;
        let rows = stmt.query_map([], |row| Self::row_to_bubble_preview(row, locale))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// 读取单条气泡预览（复制回 / 捕获回执取数源）；不存在返回 NotFound。
    /// 默认中文；需要本地化预览时用 `get_bubble_with_locale`。
    pub fn get_bubble(&self, id: i64) -> Result<BubbleItem, StorageError> {
        self.get_bubble_with_locale(id, Locale::ZhCn)
    }

    /// 按指定界面语言读取单条气泡预览（PL029）。
    pub fn get_bubble_with_locale(
        &self,
        id: i64,
        locale: Locale,
    ) -> Result<BubbleItem, StorageError> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {} FROM bubbles b WHERE b.id = ?1",
                    Self::BUBBLE_PREVIEW_COLUMNS
                ),
                rusqlite::params![id],
                |row| Self::row_to_bubble_preview(row, locale),
            )
            .map_err(|err| match err {
                rusqlite::Error::QueryReturnedNoRows => StorageError::NotFound(id),
                other => StorageError::Sqlite(other),
            })
    }

    /// 气泡详情块（owner=bubble；只读渲染与复制回取数源）
    pub fn bubble_blocks(&self, id: i64) -> Result<Vec<Block>, StorageError> {
        self.blocks(BlockOwner::Bubble, id)
    }

    /// 气泡全部图块（block_id, image_file, image_origin；复制回按来源分派）
    pub fn bubble_image_blocks(
        &self,
        id: i64,
    ) -> Result<Vec<(i64, String, Option<String>)>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, image_file, image_origin FROM blocks
             WHERE owner_kind = 'bubble' AND owner_id = ?1 AND kind = 'image'
               AND image_file IS NOT NULL AND deleted_at IS NULL
             ORDER BY sort_order, id",
        )?;
        let rows = stmt.query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// FIX017.11：按 hash 取已有气泡图相对路径（duplicate 自愈用；域内复用）。
    pub(crate) fn bubble_image_rel_by_hash(
        &self,
        hash: &str,
    ) -> Result<Option<String>, StorageError> {
        self.image_rel_by_hash(BlockOwner::Bubble, hash)
    }

    /// 新增文本气泡（旧单文本入口；PL028 起按整条签名去重 + 写 blocks）。
    pub fn add_bubble(&self, text: &str) -> Result<BubbleAddOutcome, StorageError> {
        let spec = NewBlockSpec::text(text);
        self.add_bubble_with_blocks(&[spec])
    }

    /// 新增图片气泡（PL025 落盘化 / PL028 块化）：算内容哈希 → 落盘（未预生成时）→
    /// 写「图块 + 尾部空文本块」（块不变量：末块不为图）。`orig_name` = 文件来源原名
    /// （None = 截图）；bytes 须先过 clipboard_image::prepare_captured_image。
    pub fn add_image_bubble(
        &self,
        images_dir: &Path,
        _text: &str,
        bytes: &[u8],
        orig_name: Option<&str>,
        stamp: &str,
    ) -> Result<BubbleAddOutcome, StorageError> {
        let preview = crate::clipboard_image::generate_preview(bytes);
        self.add_image_bubble_prepared(
            images_dir,
            bytes,
            orig_name,
            stamp,
            preview.as_deref(),
            None,
        )
    }

    /// 新增图片气泡（预览/文件可锁外预生成）：同内容同签名去重；命中 Duplicate 时
    /// 调用方负责清理本次预生成文件。
    pub(crate) fn add_image_bubble_prepared(
        &self,
        images_dir: &Path,
        bytes: &[u8],
        orig_name: Option<&str>,
        stamp: &str,
        preview: Option<&[u8]>,
        prepared: Option<&PreparedImageFile>,
    ) -> Result<BubbleAddOutcome, StorageError> {
        let origin = if orig_name.is_some() {
            "file"
        } else {
            "screenshot"
        };
        let prepared_new: Option<PreparedImageFile> = if prepared.is_some() {
            None
        } else {
            Some(prepare_owner_image_file(
                BlockOwner::Bubble,
                images_dir,
                bytes,
                orig_name,
                stamp,
                preview,
            )?)
        };
        let (hash, rel) = match prepared {
            Some(file) => (file.hash.clone(), file.rel.clone()),
            None => {
                let file = prepared_new.as_ref().expect("未提供 prepared 时必已落盘");
                (file.hash.clone(), file.rel.clone())
            }
        };
        let result = {
            let specs = [
                NewBlockSpec {
                    kind: BlockKind::Image,
                    text: String::new(),
                    image_hash: Some(hash.clone()),
                    image_file: Some(rel.clone()),
                    image_origin: Some(origin),
                    source_url: None,
                },
                NewBlockSpec::text(""),
            ];
            self.add_bubble_with_blocks(&specs)
        };
        if !matches!(result, Ok(BubbleAddOutcome::Added(_))) {
            if let Some(file) = &prepared_new {
                cleanup_prepared_image(images_dir, file);
            }
        }
        result
    }

    /// 新块规格 → 签名序列（与库内签名同构比较）
    fn specs_signature(specs: &[NewBlockSpec]) -> Vec<BlockSig> {
        specs
            .iter()
            .map(|spec| BlockSig {
                kind: match spec.kind {
                    BlockKind::Text => "text".to_string(),
                    BlockKind::Image => "image".to_string(),
                },
                text: spec.text.clone(),
                image_hash: spec.image_hash.clone(),
                source_url: spec.source_url.clone(),
            })
            .collect()
    }

    /// 以新块序列新增气泡（PL028 捕获单点）：事务内**整条签名去重** → 插入薄壳 +
    /// 全部块（排头 sort_order）→ 返回派生预览。文件由调用方负责准备/清理。
    pub fn add_bubble_with_blocks(
        &self,
        specs: &[NewBlockSpec],
    ) -> Result<BubbleAddOutcome, StorageError> {
        let wanted = Self::specs_signature(specs);
        self.conn.execute_batch("BEGIN")?;
        let result = (|| -> Result<Option<i64>, StorageError> {
            let mut existing: HashMap<i64, Vec<BlockSig>> = HashMap::new();
            {
                let mut stmt = self.conn.prepare(
                    "SELECT owner_id, kind, text, image_hash, source_url FROM blocks
                     WHERE owner_kind = 'bubble' AND deleted_at IS NULL
                     ORDER BY owner_id, sort_order, id",
                )?;
                let rows = stmt.query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        BlockSig {
                            kind: row.get(1)?,
                            text: row.get(2)?,
                            image_hash: row.get(3)?,
                            source_url: row.get(4)?,
                        },
                    ))
                })?;
                for row in rows {
                    let (id, sig) = row?;
                    existing.entry(id).or_default().push(sig);
                }
            }
            if existing.values().any(|sig| *sig == wanted) {
                return Ok(None);
            }
            self.conn.execute(
                "INSERT INTO bubbles(sort_order)
                 VALUES ((SELECT COALESCE(MIN(sort_order), 0) - 1 FROM bubbles))",
                [],
            )?;
            let id = self.conn.last_insert_rowid();
            for (order, spec) in specs.iter().enumerate() {
                self.conn.execute(
                    "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text,
                         image_hash, image_file, image_origin, source_url)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    rusqlite::params![
                        BlockOwner::Bubble.as_str(),
                        id,
                        order as i64,
                        match spec.kind {
                            BlockKind::Text => "text",
                            BlockKind::Image => "image",
                        },
                        spec.text,
                        spec.image_hash,
                        spec.image_file,
                        spec.image_origin,
                        spec.source_url
                    ],
                )?;
            }
            Ok(Some(id))
        })();
        match result {
            Ok(Some(id)) => {
                self.commit_transaction("气泡入库")?;
                Ok(BubbleAddOutcome::Added(self.get_bubble(id)?))
            }
            Ok(None) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("气泡去重回滚失败：{rollback}"));
                }
                Ok(BubbleAddOutcome::Duplicate)
            }
            Err(err) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("气泡入库事务回滚失败：{rollback}"));
                }
                Err(err)
            }
        }
    }

    /// 清单重排（拖拽落点提交）：ids = 未完成条目的目标顺序（全量集）。
    /// 事务内三重校验——集合与现存未完成集长度一致、无幽灵 id、无重复 id——
    /// 任一不符整体回滚拒绝执行（防丢行/幽灵行）；校验通过逐条 UPDATE sort_order
    pub fn reorder_todos(&self, ids: &[i64]) -> Result<(), StorageError> {
        let mut active: Vec<i64> = self
            .conn
            .prepare("SELECT id FROM todos WHERE done = 0")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        active.sort_unstable();
        Self::validate_reorder_ids(ids, &active, "未完成集")?;
        self.reorder_in_transaction(ids, "todos")
    }

    /// 气泡重排（拖拽落点提交）：ids = 全量气泡的目标顺序。校验与事务语义同 reorder_todos
    pub fn reorder_bubbles(&self, ids: &[i64]) -> Result<(), StorageError> {
        let mut current: Vec<i64> = self
            .conn
            .prepare("SELECT id FROM bubbles")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        current.sort_unstable();
        Self::validate_reorder_ids(ids, &current, "气泡集")?;
        self.reorder_in_transaction(ids, "bubbles")
    }

    /// 重排 id 集三重校验（FIX005.27 收敛）：去重后与现存集长度一致、集合相等——
    /// 任一不符返回 ReorderMismatch（防丢行/幽灵行/重复 id，拒绝执行）
    fn validate_reorder_ids(
        ids: &[i64],
        active: &[i64],
        active_label: &str,
    ) -> Result<(), StorageError> {
        let mut given: Vec<i64> = ids.to_vec();
        given.sort_unstable();
        given.dedup();
        if given.len() != ids.len() || given != active {
            return Err(StorageError::ReorderMismatch(format!(
                "ids 长度 {}（去重 {}）与{} {} 不一致",
                ids.len(),
                given.len(),
                active_label,
                active.len()
            )));
        }
        Ok(())
    }

    /// 重排事务骨架（FIX005.27 收敛，两 reorder 共用）：表名按字面量拼定值子句
    ///（非用户输入，无注入面），逐条 UPDATE 后提交；失败回滚落日志并上抛
    fn reorder_in_transaction(&self, ids: &[i64], table: &str) -> Result<(), StorageError> {
        self.conn.execute_batch("BEGIN")?;
        let sql = format!("UPDATE {table} SET sort_order = ?1 WHERE id = ?2");
        let result = (|| -> Result<(), StorageError> {
            for (order, id) in ids.iter().enumerate() {
                self.conn
                    .execute(&sql, rusqlite::params![order as i64, id])?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.commit_transaction("重排")?;
                Ok(())
            }
            Err(err) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("重排事务回滚失败：{rollback}"));
                }
                Err(err)
            }
        }
    }

    /// 删除单条气泡（PL028 同事务删壳 + 块）；返回其图片**所属文件夹**（去重，
    /// 供调用方锁外复核释放）；壳不存在返回 NotFound。
    pub fn remove_bubble(&self, id: i64) -> Result<Vec<String>, StorageError> {
        let owner = BlockOwner::Bubble;
        self.conn.execute_batch("BEGIN")?;
        let result = (|| -> Result<Vec<String>, StorageError> {
            let paths = self.block_image_paths(owner, id)?;
            let folders = collect_folders(&paths);
            let changed = self
                .conn
                .execute("DELETE FROM bubbles WHERE id = ?1", rusqlite::params![id])?;
            if changed == 0 {
                return Err(StorageError::NotFound(id));
            }
            self.conn.execute(
                "DELETE FROM blocks WHERE owner_kind = ?1 AND owner_id = ?2",
                rusqlite::params![owner.as_str(), id],
            )?;
            Ok(folders)
        })();
        match result {
            Ok(folders) => {
                self.commit_transaction("删除气泡")?;
                Ok(folders)
            }
            Err(err) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("删除气泡事务回滚失败：{rollback}"));
                }
                Err(err)
            }
        }
    }

    /// 一键清空气泡：同事务删全部壳 + 块；返回（清除条数, 图片文件夹列表）。
    pub fn clear_bubbles(&self) -> Result<(usize, Vec<String>), StorageError> {
        let owner = BlockOwner::Bubble;
        self.conn.execute_batch("BEGIN")?;
        let result = (|| -> Result<(usize, Vec<String>), StorageError> {
            let paths: Vec<String> = self
                .conn
                .prepare(
                    "SELECT image_file FROM blocks
                     WHERE owner_kind = ?1 AND image_file IS NOT NULL",
                )?
                .query_map([owner.as_str()], |row| row.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            self.conn.execute(
                "DELETE FROM blocks WHERE owner_kind = ?1",
                rusqlite::params![owner.as_str()],
            )?;
            let removed = self.conn.execute("DELETE FROM bubbles", [])?;
            Ok((removed, collect_folders(&paths)))
        })();
        match result {
            Ok(value) => {
                self.commit_transaction("清空气泡")?;
                Ok(value)
            }
            Err(err) => {
                if let Err(rollback) = self.conn.execute_batch("ROLLBACK") {
                    crate::diag::warn_diag(&format!("清空气泡事务回滚失败：{rollback}"));
                }
                Err(err)
            }
        }
    }
}

/// 新块规格（气泡捕获 / 白板初始写入用；文件已由调用方锁外准备）
#[derive(Debug, Clone)]
pub struct NewBlockSpec {
    /// 块类型
    pub kind: BlockKind,
    /// 文本内容（图块恒空串）
    pub text: String,
    /// 图片内容哈希（图块）
    pub image_hash: Option<String>,
    /// 图片落盘相对路径（图块）
    pub image_file: Option<String>,
    /// 图片来源（screenshot / file / paste）
    pub image_origin: Option<&'static str>,
    /// 远端图占位 URL（pending 文本块）
    pub source_url: Option<String>,
}

impl NewBlockSpec {
    /// 文本块规格
    pub fn text(text: &str) -> Self {
        Self {
            kind: BlockKind::Text,
            text: text.to_string(),
            image_hash: None,
            image_file: None,
            image_origin: None,
            source_url: None,
        }
    }
}

/// 块签名（气泡整条去重；pending 占位把 source_url 纳入签名）
#[derive(Debug, Clone, PartialEq, Eq)]
struct BlockSig {
    kind: String,
    text: String,
    image_hash: Option<String>,
    source_url: Option<String>,
}

/// old `note_blocks` 行（迁移用；id 换新，不沿用旧表主键）
type NoteBlockMigrationRow = (
    i64,
    i64,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
);

/// old `bubbles` 内容行（迁移用；image 为旧 BLOB 列，缺失时读 NULL）
type BubbleMigrationRow = (
    i64,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<Vec<u8>>,
);

#[cfg(test)]
mod tests {
    use super::*;
    // FIX011.5：测试域时钟原子量统一 mod 级导入（取代各测试 fn 内散装 use）
    use std::sync::atomic::{AtomicI64, Ordering};

    // PL028 旧测试兼容层（仅 cfg(test)）：存储生产 API 已统一为 owner 参数；这里把
    // PL027 的 note 专用调用名映射到新 API，保留既有回归断言（不暴露生产面）。
    type NoteBlock = Block;
    type NoteBlockKind = BlockKind;

    #[allow(dead_code, clippy::too_many_arguments)]
    impl Storage {
        fn note_blocks(&self, todo_id: i64) -> Result<Vec<Block>, StorageError> {
            self.blocks(BlockOwner::Note, todo_id)
        }

        fn set_note_blocks(
            &self,
            images_dir: &Path,
            todo_id: i64,
            blocks: &[Block],
        ) -> Result<Vec<Block>, StorageError> {
            self.set_blocks(BlockOwner::Note, images_dir, todo_id, blocks)
        }

        fn set_note_blocks_collecting(
            &self,
            todo_id: i64,
            blocks: &[Block],
        ) -> Result<(Vec<Block>, Vec<String>), StorageError> {
            self.set_blocks_collecting(BlockOwner::Note, todo_id, blocks)
        }

        fn add_note_image_block(
            &self,
            images_dir: &Path,
            todo_id: i64,
            block_id: i64,
            before: &str,
            after: &str,
            bytes: &[u8],
            orig_name: Option<&str>,
            stamp: &str,
        ) -> Result<Vec<Block>, StorageError> {
            self.add_block_image(
                BlockOwner::Note,
                images_dir,
                todo_id,
                block_id,
                before,
                after,
                bytes,
                orig_name,
                stamp,
            )
        }

        fn insert_note_parts(
            &self,
            images_dir: &Path,
            todo_id: i64,
            block_id: i64,
            before: &str,
            after: &str,
            parts: &[NotePastePart],
            stamp: &str,
        ) -> Result<(Vec<Block>, Vec<i64>), StorageError> {
            self.insert_block_parts(
                BlockOwner::Note,
                images_dir,
                todo_id,
                block_id,
                before,
                after,
                parts,
                stamp,
            )
        }

        fn reorder_note_blocks(&self, todo_id: i64, ids: &[i64]) -> Result<(), StorageError> {
            self.reorder_blocks(BlockOwner::Note, todo_id, ids)
        }

        fn remove_and_collect_note_folders(
            &self,
            todo_id: i64,
        ) -> Result<Vec<String>, StorageError> {
            self.remove_todo_and_collect_image_folders(todo_id)
        }

        fn purge_deleted_note_blocks(
            &self,
            images_dir: &Path,
            todo_id: Option<i64>,
        ) -> Result<usize, StorageError> {
            self.purge_deleted_blocks(Some(BlockOwner::Note), todo_id, images_dir)
        }

        fn purge_deleted_note_blocks_collecting(
            &self,
            todo_id: Option<i64>,
        ) -> Result<(usize, Vec<String>), StorageError> {
            self.purge_deleted_blocks_collecting(Some(BlockOwner::Note), todo_id)
        }

        fn release_note_folders_if_unreferenced(
            &self,
            images_dir: &Path,
            folders: &[String],
        ) -> Result<(), StorageError> {
            self.release_image_folders_if_unreferenced(BlockOwner::Note, images_dir, folders)
        }

        fn release_note_folder_if_unreferenced(
            &self,
            images_dir: &Path,
            folder: &str,
        ) -> Result<(), StorageError> {
            self.release_image_folder_if_unreferenced(BlockOwner::Note, images_dir, folder)
        }

        fn referenced_note_image_folders(&self) -> Result<HashSet<String>, StorageError> {
            self.referenced_image_folders(BlockOwner::Note)
        }

        fn sweep_orphan_note_images(&self, images_dir: &Path) -> Result<usize, StorageError> {
            self.sweep_orphan_images(BlockOwner::Note, images_dir)
        }

        fn referenced_bubble_image_folders(&self) -> Result<HashSet<String>, StorageError> {
            self.referenced_image_folders(BlockOwner::Bubble)
        }

        fn sweep_orphan_bubble_images(&self, images_dir: &Path) -> Result<usize, StorageError> {
            self.sweep_orphan_images(BlockOwner::Bubble, images_dir)
        }

        fn bubble_image_hash_exists(&self, hash: &str) -> Result<bool, StorageError> {
            Ok(self.image_rel_by_hash(BlockOwner::Bubble, hash)?.is_some())
        }

        fn get_bubble_image_file(&self, id: i64) -> Result<Option<(String, String)>, StorageError> {
            self.get_bubble(id)?;
            Ok(self
                .bubble_image_blocks(id)?
                .first()
                .map(|(_, rel, origin)| {
                    (
                        rel.clone(),
                        origin.clone().unwrap_or_else(|| "screenshot".to_string()),
                    )
                }))
        }

        fn note_image_rel_by_hash(&self, hash: &str) -> Result<Option<String>, StorageError> {
            self.image_rel_by_hash(BlockOwner::Note, hash)
        }

        fn write_note_image_prepared(
            &self,
            images_dir: &Path,
            bytes: &[u8],
            orig_name: Option<&str>,
            stamp: &str,
            preview: Option<&[u8]>,
        ) -> Result<(String, String), StorageError> {
            self.write_block_image_prepared(
                BlockOwner::Note,
                images_dir,
                bytes,
                orig_name,
                stamp,
                preview,
            )
        }

        fn pending_note_image_target(
            &self,
            todo_id: i64,
            block_id: i64,
        ) -> Result<bool, StorageError> {
            self.pending_image_target(BlockOwner::Note, todo_id, block_id)
        }

        fn pending_note_image_matches(
            &self,
            todo_id: i64,
            block_id: i64,
            expected_url: &str,
        ) -> Result<bool, StorageError> {
            self.pending_image_matches(BlockOwner::Note, todo_id, block_id, expected_url)
        }

        fn complete_pending_note_image(
            &self,
            images_dir: &Path,
            todo_id: i64,
            block_id: i64,
            expected_url: &str,
            bytes: &[u8],
            orig_name: Option<&str>,
            preview: Option<&[u8]>,
            stamp: &str,
            prepared: Option<&PreparedImageFile>,
            existing_rel: Option<&str>,
        ) -> Result<Option<Block>, StorageError> {
            self.complete_pending_image(
                BlockOwner::Note,
                images_dir,
                todo_id,
                block_id,
                expected_url,
                bytes,
                orig_name,
                preview,
                stamp,
                prepared,
                existing_rel,
            )
        }

        fn fail_pending_note_image(
            &self,
            todo_id: i64,
            block_id: i64,
            url: &str,
        ) -> Result<bool, StorageError> {
            self.fail_pending_image(BlockOwner::Note, todo_id, block_id, url)
        }

        fn degrade_pending_note_images(&self) -> Result<usize, StorageError> {
            self.degrade_pending_images()
        }

        fn release_note_image(&self, images_dir: &Path, rel: &str) -> Result<(), StorageError> {
            let Some(folder) = safe_note_folder(rel) else {
                return Err(StorageError::InvalidImagePath(rel.to_string()));
            };
            let count: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM blocks WHERE image_file = ?1",
                [rel],
                |row| row.get(0),
            )?;
            if count > 0 {
                return Ok(());
            }
            let dir = images_dir.join(folder);
            if let Err(err) = std::fs::remove_dir_all(&dir) {
                crate::diag::warn_diag(&format!(
                    "详情图文件夹删除失败（best-effort 不阻断）：{err}"
                ));
            }
            Ok(())
        }
    }

    fn storage() -> Storage {
        Storage::open_in_memory().expect("内存库必须可开")
    }

    #[test]
    fn init_is_idempotent() {
        let st = storage();
        st.init().expect("重复建表必须幂等");
    }

    #[test]
    fn block_indexes_are_created_idempotently() {
        // PL028：blocks 复合 owner/order 索引 + image_file 索引；重复 init 不报错。
        let st = storage();
        st.init().expect("重复建表必须幂等");
        let indexes: Vec<String> = st
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'blocks'")
            .expect("查询索引必须成功")
            .query_map([], |row| row.get(0))
            .expect("读取索引必须成功")
            .collect::<Result<Vec<_>, _>>()
            .expect("收集索引必须成功");
        assert!(indexes.iter().any(|name| name == "idx_blocks_owner_order"));
        assert!(indexes.iter().any(|name| name == "idx_blocks_image_file"));
        assert!(indexes.iter().any(|name| name == "idx_blocks_image_hash"));
    }

    #[test]
    fn max_seq_reports_read_dir_errors_and_next_folder_skips_collisions() {
        // FIX017.7：read_dir 失败不得静默回 0；create_dir 撞名递增。
        let dir = temp_images_dir();
        let missing = dir.join("missing");
        assert!(matches!(
            max_seq(&missing, "note", "261024000000"),
            Err(StorageError::Io(_))
        ));
        let first = next_seq_folder(&dir, "note", "261024000000").expect("占位必须成功");
        let second = next_seq_folder(&dir, "note", "261024000000").expect("占位必须成功");
        assert_ne!(first, second, "撞名必须递增，不得复用");
        assert!(dir.join(&first).is_dir());
        assert!(dir.join(&second).is_dir());
    }

    #[test]
    fn preview_atomic_write_and_existing_file_repair() {
        // FIX017.8：0 字节预览不可用；原子写后可解码；同 hash 缺预览可补建。
        let dir = temp_images_dir();
        let p = dir.join("preview.png");
        std::fs::write(&p, b"").expect("写空预览");
        assert!(!preview_is_usable(&p), "0 字节预览必须判坏");
        let valid = valid_png();
        write_atomic(&p, &valid).expect("原子写预览");
        assert!(preview_is_usable(&p));

        let prepared = prepare_owner_image_file(
            BlockOwner::Note,
            &dir,
            &valid,
            None,
            "261024000000",
            Some(&valid),
        )
        .expect("准备图片");
        let preview = dir.join(&prepared.folder).join("preview.png");
        std::fs::remove_file(&preview).expect("删预览模拟缺失");
        ensure_existing_note_image(&dir, &prepared.rel, &valid, Some(&valid));
        assert!(preview_is_usable(&preview), "同 hash 命中必须补建预览");
    }

    /// 1×1 有效 PNG（仅测试用）。
    fn valid_png() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .expect("生成 PNG");
        out
    }

    #[test]
    fn add_and_list_roundtrip() {
        let st = storage();
        let a = st.add("任务一").expect("写入必须成功");
        let b = st.add("任务二").expect("写入必须成功");
        assert_eq!(a.id, 1);
        assert_eq!(b.id, 2);
        assert_eq!(a.text, "任务一");
        assert!(!a.done);
        assert_eq!(st.list().expect("读取必须成功").len(), 2);
    }

    #[test]
    fn toggle_roundtrip_and_get() {
        let st = storage();
        let item = st.add("任务一").expect("写入必须成功");
        let flipped = st.toggle(item.id).expect("更新必须成功");
        assert!(flipped.done);
        assert!(st.get(item.id).expect("读取必须成功").done);
        let back = st.toggle(item.id).expect("更新必须成功");
        assert!(!back.done);
    }

    #[test]
    fn remove_deletes_row() {
        let st = storage();
        let item = st.add("任务一").expect("写入必须成功");
        st.remove(item.id).expect("删除必须成功");
        assert!(st.list().expect("读取必须成功").is_empty());
    }

    #[test]
    fn missing_id_operations_are_errors() {
        let st = storage();
        assert!(matches!(st.toggle(9), Err(StorageError::NotFound(9))));
        assert!(matches!(st.get(9), Err(StorageError::NotFound(9))));
        assert!(matches!(st.remove(9), Err(StorageError::NotFound(9))));
    }

    #[test]
    fn remove_rolls_back_blocks_when_todo_delete_fails() {
        // FIX014.11：第二条 DELETE 失败不得留下“块没了、条目还在”。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        st.set_note_blocks(&dir, item.id, &[nb_text(0, "笔记")])
            .expect("写块必须成功");
        st.conn
            .execute_batch(
                "CREATE TRIGGER fail_todo_delete
                 BEFORE DELETE ON todos
                 WHEN OLD.id = 1
                 BEGIN
                     SELECT RAISE(ABORT, 'injected delete failure');
                 END;",
            )
            .expect("造触发器必须成功");
        assert!(st.remove(item.id).is_err(), "注入失败必须返回错误");
        assert_eq!(
            st.note_blocks(item.id).expect("读块必须成功").len(),
            1,
            "第一条 DELETE 必须回滚"
        );
        assert!(st.get(item.id).is_ok(), "条目必须保留");
    }

    #[test]
    fn purge_expired_rolls_back_blocks_when_todo_delete_fails() {
        // FIX014.11：归档回收的两次 DELETE 也必须整体原子。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("归档任务").expect("写入必须成功");
        st.set_note_blocks(&dir, item.id, &[nb_text(0, "笔记")])
            .expect("写块必须成功");
        st.toggle(item.id).expect("归档必须成功");
        st.conn
            .execute_batch(
                "CREATE TRIGGER fail_expired_delete
                 BEFORE DELETE ON todos
                 WHEN OLD.id = 1
                 BEGIN
                     SELECT RAISE(ABORT, 'injected purge failure');
                 END;",
            )
            .expect("造触发器必须成功");
        assert!(
            st.purge_expired_done(i64::MAX).is_err(),
            "注入失败必须返回错误"
        );
        assert_eq!(
            st.note_blocks(item.id).expect("读块必须成功").len(),
            1,
            "块删除必须回滚"
        );
        assert!(st.get(item.id).is_ok(), "归档条目必须保留");
    }

    #[test]
    fn reorder_note_blocks_rolls_back_partial_updates() {
        // FIX014.11：中途 UPDATE 失败不得留下部分新序。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let saved = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "甲"), nb_text(0, "乙")])
            .expect("写块必须成功");
        let first_id = saved[0].id;
        st.conn
            .execute_batch(&format!(
                "CREATE TRIGGER fail_sort_update
                 BEFORE UPDATE OF sort_order ON blocks
                 WHEN OLD.id = {first_id}
                 BEGIN
                     SELECT RAISE(ABORT, 'injected reorder failure');
                 END;"
            ))
            .expect("造触发器必须成功");
        assert!(
            st.reorder_note_blocks(item.id, &[saved[1].id, first_id])
                .is_err(),
            "注入失败必须返回错误"
        );
        let texts: Vec<String> = st
            .note_blocks(item.id)
            .expect("读块必须成功")
            .into_iter()
            .map(|b| b.text)
            .collect();
        assert_eq!(texts, vec!["甲", "乙"], "排序必须整体回滚");
    }

    #[test]
    fn list_orders_undone_first_by_id() {
        let st = storage();
        let a = st.add("任务一").expect("写入必须成功");
        let b = st.add("任务二").expect("写入必须成功");
        let c = st.add("任务三").expect("写入必须成功");
        st.toggle(a.id).expect("更新必须成功");
        st.toggle(c.id).expect("更新必须成功");
        let ids: Vec<i64> = st
            .list()
            .expect("读取必须成功")
            .into_iter()
            .map(|it| it.id)
            .collect();
        // 未完成段先行；完成段按勾选前 sort_order 快照升序——置顶插入后加入序
        // 倒挂（后加者更小），c 先于 a（2026-09-30 排序语义变更连带）
        assert_eq!(ids, vec![b.id, c.id, a.id]);
    }

    #[test]
    fn open_creates_parent_dir_and_file() {
        let root = std::env::temp_dir().join(format!("capsule-todo-test-{}", std::process::id()));
        let db = root.join("data").join("todo.db");
        {
            let st = Storage::open(&db).expect("打开必须成功（父目录自建）");
            st.add("落盘").expect("写入必须成功");
            assert!(db.exists());
        }
        // 先 drop 关闭连接再清理（Windows 下持有句柄时目录删不掉）
        std::fs::remove_dir_all(&root).expect("清理必须成功");
    }

    #[test]
    fn bubble_add_list_roundtrip() {
        let st = storage();
        let a = st.add_bubble("片段一").expect("写入必须成功").added_item();
        let b = st.add_bubble("片段二").expect("写入必须成功").added_item();
        assert_eq!(a.id, 1);
        assert_eq!(b.id, 2);
        let ids: Vec<i64> = st
            .list_bubbles()
            .expect("读取必须成功")
            .into_iter()
            .map(|it| it.id)
            .collect();
        // list_bubbles = sort_order 升序（拖拽序）：新捕获排头插入（design unshift
        // 语义）→ 后加的在前
        assert_eq!(ids, vec![b.id, a.id]);
    }

    #[test]
    fn bubble_remove_missing_is_error() {
        let st = storage();
        assert!(matches!(
            st.remove_bubble(9),
            Err(StorageError::NotFound(9))
        ));
        assert!(matches!(st.get_bubble(9), Err(StorageError::NotFound(9))));
    }

    #[test]
    fn bubble_clear_returns_count_and_empties() {
        let st = storage();
        st.add_bubble("一").expect("写入必须成功").added_item();
        st.add_bubble("二").expect("写入必须成功").added_item();
        let (removed, _rels) = st.clear_bubbles().expect("清空必须成功");
        assert_eq!(removed, 2);
        assert_eq!(st.list_bubbles().expect("读取必须成功").len(), 0);
    }

    #[test]
    fn bubble_add_duplicate_returns_duplicate_outcome() {
        // PL015.5 去重裁决：同文本拒入库（手动捕获与热键捕获两入口同规）
        let st = storage();
        let first = st.add_bubble("重复片段").expect("写入必须成功");
        assert!(!first.is_duplicate());
        let second = st.add_bubble("重复片段").expect("查询必须成功");
        assert!(second.is_duplicate(), "重复文本必须返回 Duplicate");
        assert_eq!(
            st.list_bubbles().expect("读取必须成功").len(),
            1,
            "重复不入库"
        );
    }

    #[test]
    fn bubble_add_distinct_text_still_added() {
        // 去重只拦同文本：不同文本正常新增
        let st = storage();
        st.add_bubble("片段一").expect("写入必须成功").added_item();
        st.add_bubble("片段二").expect("写入必须成功").added_item();
        assert_eq!(st.list_bubbles().expect("读取必须成功").len(), 2);
    }

    #[test]
    fn bubble_add_duplicate_allows_readd_after_removal() {
        // 删除后同文本可再入（去重按现存集合裁决，非历史黑名单）
        let st = storage();
        let item = st
            .add_bubble("临时片段")
            .expect("写入必须成功")
            .added_item();
        st.remove_bubble(item.id).expect("删除必须成功");
        let re = st.add_bubble("临时片段").expect("写入必须成功");
        assert!(!re.is_duplicate(), "删除后可再添加同文本");
    }

    // ===== PL024.1 图片气泡存储（TDD 红灯） =====

    /// 图片内容夹具（storage 层不校验格式——任意字节即可；格式校验在命令层）
    fn png_bytes() -> Vec<u8> {
        vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3]
    }

    /// 临时图片目录（测试用，落系统临时目录，禁触真实 data/images；FIX017.14 RAII 收尾）
    fn temp_images_dir() -> crate::test_support::TempImagesDir {
        crate::test_support::TempImagesDir::new("capsule-todo-images")
    }

    #[test]
    fn sweep_orphan_bubble_images_keeps_referenced() {
        // FIX016.22：只清无气泡引用的 bubble_* 文件夹。
        let st = storage();
        let dir = temp_images_dir();
        let added = st
            .add_image_bubble_prepared(&dir, b"fake-bubble-image", None, "261024000000", None, None)
            .expect("气泡入库必须成功")
            .added_item();
        let (rel, _) = st
            .get_bubble_image_file(added.id)
            .expect("读图路径必须成功")
            .expect("图片必须有路径");
        let referenced_folder = dir.join(rel.rsplit_once('/').expect("含子目录").0);
        let orphan = dir.join("bubble_261024_999");
        std::fs::create_dir_all(&orphan).expect("孤儿目录必须可建");

        assert_eq!(
            st.sweep_orphan_bubble_images(&dir)
                .expect("气泡清扫必须成功"),
            1
        );
        assert!(referenced_folder.is_dir(), "有引用的气泡图片夹必须保留");
        assert!(!orphan.is_dir(), "无引用的气泡图片夹必须清理");
    }

    #[test]
    fn migration_backfills_bubble_kind_text() {
        // legacy bubbles（PL013 fixture，无 kind/image 列）→ 迁移后存量行 kind = Text
        let st = legacy_storage_with_bubbles();
        st.init().expect("迁移必须成功");
        let items = st.list_bubbles().expect("读取必须成功");
        assert!(!items.is_empty());
        for it in &items {
            assert_eq!(
                it.kind,
                crate::bubble::BubbleKind::Text,
                "存量行 = 文本气泡"
            );
        }
    }

    #[test]
    fn add_image_bubble_dedupes_by_content() {
        // 图片按内容去重（PL025）：同字节第二次 Duplicate；不同字节入库；子文件夹 + 回填
        let st = storage();
        let dir = temp_images_dir();
        let png = png_bytes();
        let a = st
            .add_image_bubble(&dir, "🖼️ 截图 261009143205", &png, None, "261009143205")
            .expect("首次必须成功")
            .added_item();
        let dup = st
            .add_image_bubble(&dir, "🖼️ 截图 261009143206", &png, None, "261009143206")
            .expect("去重判定必须成功");
        assert!(dup.is_duplicate(), "同字节应判重复");
        let mut other = png.clone();
        other.push(0);
        let b = st
            .add_image_bubble(
                &dir,
                "🖼️ 图片 示例.png",
                &other,
                Some("示例.png"),
                "261009143207",
            )
            .expect("不同字节必须成功")
            .added_item();
        let items = st.list_bubbles().expect("读取必须成功");
        assert_eq!(items.len(), 2);
        assert!(items
            .iter()
            .all(|it| it.kind == crate::bubble::BubbleKind::Image));
        // 截图：文件夹 bubble_{stamp}_1 + 内层 snap_{stamp}_1.png
        let (rel_a, src_a) = st
            .get_bubble_image_file(a.id)
            .expect("读取必须成功")
            .expect("应有文件");
        assert_eq!(rel_a, "bubble_261009143205_1/snap_261009143205_1.png");
        assert_eq!(src_a, "screenshot");
        assert_eq!(std::fs::read(dir.join(&rel_a)).expect("回读必须成功"), png);
        // 文件图：内层原名
        let (rel_b, src_b) = st
            .get_bubble_image_file(b.id)
            .expect("读取必须成功")
            .expect("应有文件");
        assert_eq!(rel_b, "bubble_261009143207_1/示例.png");
        assert_eq!(src_b, "file");
        assert_eq!(
            std::fs::read(dir.join(&rel_b)).expect("回读必须成功"),
            other
        );
    }

    #[test]
    fn image_bubble_failure_cleans_created_folder() {
        // FIX014.15 / PL028：块写入失败时 DB 回滚，刚创建的 bubble_* 夹也要补偿删除。
        let st = storage();
        let dir = temp_images_dir();
        st.conn
            .execute_batch(
                "CREATE TRIGGER fail_bubble_image_insert
                 BEFORE INSERT ON blocks
                 WHEN NEW.owner_kind = 'bubble' AND NEW.kind = 'image'
                 BEGIN
                     SELECT RAISE(ABORT, 'injected bubble block failure');
                 END;",
            )
            .expect("造触发器必须成功");
        let err = st
            .add_image_bubble(&dir, "🖼️ 图片", &png_bytes(), Some("a.png"), "261022000000")
            .expect_err("注入失败必须返回错误");
        assert!(matches!(err, StorageError::Sqlite(_)));
        assert!(st.list_bubbles().expect("读取必须成功").is_empty());
        let folders = std::fs::read_dir(&dir)
            .expect("目录可读")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("bubble_"))
            .count();
        assert_eq!(folders, 0, "回滚后不得残留 bubble_* 夹");
    }

    #[test]
    fn image_bubble_begin_failure_cleans_created_folder() {
        // FIX017.7：next_seq_folder 已 create_dir，BEGIN 失败也必须收回空夹。
        let st = storage();
        let dir = temp_images_dir();
        st.conn.execute_batch("BEGIN").expect("外层事务必须可开");
        let err = st
            .add_image_bubble(&dir, "🖼️ 图片", &png_bytes(), None, "261024000010")
            .expect_err("嵌套 BEGIN 必须失败");
        assert!(matches!(err, StorageError::Sqlite(_)));
        st.conn
            .execute_batch("ROLLBACK")
            .expect("外层事务必须可回滚");
        let folders = std::fs::read_dir(&dir)
            .expect("目录可读")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("bubble_"))
            .count();
        assert_eq!(folders, 0, "BEGIN 失败不得留下 bubble_* 空夹");
    }

    #[test]
    fn image_bubble_preview_named_file_keeps_original() {
        // FIX014.16：气泡图片原名 preview.png 时同样把原图改名。
        let st = storage();
        let dir = temp_images_dir();
        let item = st
            .add_image_bubble(
                &dir,
                "🖼️ 图片 preview.png",
                &png_bytes(),
                Some("preview.png"),
                "261022000000",
            )
            .expect("写入必须成功")
            .added_item();
        let (rel, _) = st
            .get_bubble_image_file(item.id)
            .expect("读取必须成功")
            .expect("应有文件");
        assert!(rel.ends_with("original.png"), "原图不得被预览覆盖");
    }

    #[test]
    fn legacy_schema_migrates_to_blocks_with_backup_and_drops_old() {
        // PL028 迁移全链（真实文件库）：todos.note / note_blocks / bubbles 文本+图 BLOB /
        // whiteboard 一次性迁到 blocks；迁移前备份；旧表/旧列全 DROP；重开幂等。
        let root = std::env::temp_dir().join(format!(
            "capsule-todo-blob-mig-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let db = root.join("data").join("todo.db");
        let images = root.join("data").join("images");
        std::fs::create_dir_all(db.parent().expect("含父目录")).expect("建目录");
        std::fs::create_dir_all(&images).expect("建图片目录");
        {
            let conn = Connection::open(&db).expect("开旧库");
            conn.execute_batch(
                "CREATE TABLE todos (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    text TEXT NOT NULL,
                    done INTEGER NOT NULL DEFAULT 0,
                    note TEXT NOT NULL DEFAULT ''
                );
                CREATE TABLE bubbles (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    text TEXT NOT NULL,
                    kind TEXT NOT NULL DEFAULT 'text',
                    image BLOB
                );
                CREATE TABLE note_blocks (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    todo_id INTEGER NOT NULL,
                    sort_order INTEGER NOT NULL,
                    kind TEXT NOT NULL DEFAULT 'text',
                    text TEXT NOT NULL DEFAULT '',
                    image_hash TEXT,
                    image_file TEXT
                );
                CREATE TABLE whiteboard (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    content TEXT NOT NULL DEFAULT ''
                );
                INSERT INTO todos(text, note) VALUES ('纯笔记', '第一行
第二行');
                INSERT INTO todos(text) VALUES ('有块');
                INSERT INTO note_blocks(todo_id, sort_order, kind, text) VALUES (2, 0, 'text', '块正文');
                INSERT INTO bubbles(text) VALUES ('旧文本气泡');
                INSERT INTO bubbles(text, kind, image) VALUES ('🖼 截图 1', 'image', x'89504E470D0A1A0A010203');",
            )
            .expect("旧 schema 建库");
            conn.execute(
                "INSERT INTO whiteboard(id, content) VALUES (1, ?1)",
                ["板一\n板二"],
            )
            .expect("插白板");
        }

        let st = Storage::open_with_now_and_images(&db, Arc::new(system_now), Some(&images))
            .expect("迁移式打开必须成功");
        // 旧表 / 旧列全部退役
        assert!(!st.table_exists("note_blocks").expect("探表"));
        assert!(!st.table_exists("whiteboard").expect("探表"));
        assert!(!st.column_set("bubbles").expect("探列").contains("text"));
        assert!(!st.column_set("bubbles").expect("探列").contains("image"));
        assert!(!st.column_set("todos").expect("探列").contains("note"));

        // note：todos.note 拆块 + note_blocks 原样迁入
        let todos = st.list().expect("读清单");
        let note_only = todos.iter().find(|t| t.text == "纯笔记").expect("条目在");
        let note_blocks = st.blocks(BlockOwner::Note, note_only.id).expect("读块");
        assert_eq!(note_blocks.len(), 2, "todos.note 按行拆两块");
        assert_eq!(note_blocks[0].text, "第一行");
        let with_blocks = todos.iter().find(|t| t.text == "有块").expect("条目在");
        let migrated = st.blocks(BlockOwner::Note, with_blocks.id).expect("读块");
        assert_eq!(migrated.len(), 1);
        assert_eq!(migrated[0].text, "块正文");

        // bubble：文本按行一块；图 BLOB 落盘 + origin=screenshot
        let bubbles = st.list_bubbles().expect("读气泡");
        assert_eq!(bubbles.len(), 2);
        let text_bubble = bubbles
            .iter()
            .find(|b| b.kind == BubbleKind::Text)
            .expect("文本气泡");
        assert_eq!(st.bubble_blocks(text_bubble.id).expect("读块").len(), 1);
        let image_bubble = bubbles
            .iter()
            .find(|b| b.kind == BubbleKind::Image)
            .expect("图气泡");
        assert!(image_bubble.has_image);
        assert!(image_bubble.text.starts_with("🖼️ 截图"));
        let images_blocks = st.bubble_image_blocks(image_bubble.id).expect("读图块");
        assert_eq!(images_blocks.len(), 1);
        assert_eq!(images_blocks[0].2.as_deref(), Some("screenshot"));
        assert!(images.join(&images_blocks[0].1).is_file(), "BLOB 必须落盘");

        // board：whiteboard 内容按行迁入
        let board = st.blocks(BlockOwner::Board, BOARD_OWNER_ID).expect("读板");
        assert_eq!(
            board.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(),
            vec!["板一", "板二"]
        );

        // 迁移前备份存在
        let backups = std::fs::read_dir(db.parent().expect("含父目录"))
            .expect("读目录")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("todo.db.bak-"))
            .count();
        assert_eq!(backups, 1, "迁移前必须备份一份 todo.db");
        drop(st);

        // 重开幂等（旧表已 drop，不再备份、不再迁）
        let st2 = Storage::open_with_now_and_images(&db, Arc::new(system_now), Some(&images))
            .expect("重开必须成功");
        assert_eq!(
            st2.blocks(BlockOwner::Board, BOARD_OWNER_ID)
                .expect("读板")
                .len(),
            2
        );
        drop(st2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn get_bubble_image_file_text_none_and_missing_errors() {
        // 文本气泡 = None（非错误）；不存在 = NotFound 严格报错
        let st = storage();
        let item = st.add_bubble("文本").expect("写入必须成功").added_item();
        assert_eq!(
            st.get_bubble_image_file(item.id).expect("读取必须成功"),
            None
        );
        assert!(matches!(
            st.get_bubble_image_file(99),
            Err(StorageError::NotFound(99))
        ));
    }

    #[test]
    fn add_bubble_text_path_stays_text_kind() {
        // 文本路径回归锁定：kind = Text（无 image_file 由 get_bubble_image_file None 证）
        let st = storage();
        let item = st.add_bubble("文本").expect("写入必须成功").added_item();
        assert_eq!(item.kind, crate::bubble::BubbleKind::Text);
        assert_eq!(
            st.get_bubble_image_file(item.id).expect("读取必须成功"),
            None
        );
    }

    #[test]
    fn board_blocks_default_empty_and_roundtrip() {
        // PL028：白板 = blocks(owner='board', owner_id=1)；空态 = 无块，保存后往返。
        let st = storage();
        let dir = temp_images_dir();
        assert!(st
            .blocks(BlockOwner::Board, BOARD_OWNER_ID)
            .expect("读板必须成功")
            .is_empty());
        let saved = st
            .set_blocks(
                BlockOwner::Board,
                &dir,
                BOARD_OWNER_ID,
                &[nb_text(0, "草稿一")],
            )
            .expect("存板必须成功");
        assert_eq!(saved.len(), 1);
        let read = st
            .blocks(BlockOwner::Board, BOARD_OWNER_ID)
            .expect("读板必须成功");
        assert_eq!(read[0].text, "草稿一");
        // 覆盖保存（幂等：不累积多行）
        st.set_blocks(
            BlockOwner::Board,
            &dir,
            BOARD_OWNER_ID,
            &[nb_text(saved[0].id, "草稿二")],
        )
        .expect("覆盖必须成功");
        let read = st
            .blocks(BlockOwner::Board, BOARD_OWNER_ID)
            .expect("读板必须成功");
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].text, "草稿二");
    }

    #[test]
    fn board_owner_id_must_be_one() {
        let st = storage();
        let dir = temp_images_dir();
        assert!(matches!(
            st.set_blocks(BlockOwner::Board, &dir, 2, &[nb_text(0, "x")]),
            Err(StorageError::NotFound(2))
        ));
    }

    // ===== PL010.1 迁移与时间源（TDD） =====

    /// 造旧 schema 库（V0.1.1 形态：todos 只有 id/text/done），插入存量行
    fn legacy_storage() -> Storage {
        let conn = Connection::open_in_memory().expect("内存库必须可开");
        conn.execute_batch(
            "CREATE TABLE todos (
                id   INTEGER PRIMARY KEY AUTOINCREMENT,
                text TEXT NOT NULL,
                done INTEGER NOT NULL DEFAULT 0
            );
            INSERT INTO todos(text, done) VALUES ('旧条目一', 0);
            INSERT INTO todos(text, done) VALUES ('旧条目二', 1);",
        )
        .expect("旧 schema 必须可建");
        Storage {
            conn,
            now: Arc::new(system_now),
        }
    }

    #[test]
    fn migration_adds_columns_and_backfills() {
        let st = legacy_storage();
        st.init().expect("迁移必须成功");
        // 迁移后新字段可读写：存量行 created_at/done_at = NULL（不模拟时间）；
        // PL027：无 note 列的旧库无笔记可迁（note 列不再新建），块集为空
        let items = st.list().expect("读取必须成功");
        assert_eq!(items.len(), 2);
        for it in &items {
            assert_eq!(it.created_at, None, "存量行 created_at 必须为 NULL");
            assert_eq!(it.done_at, None, "存量行 done_at 必须为 NULL");
            assert!(!it.has_note, "无块 → has_note 不亮");
            assert!(st.note_blocks(it.id).expect("读块必须成功").is_empty());
        }
    }

    /// 造 PL010 期库（todos 含 note 列、无 note_blocks）——测 PL027 笔记→块迁移
    fn pl010_storage_with_notes() -> Storage {
        let conn = Connection::open_in_memory().expect("内存库必须可开");
        conn.execute_batch(
            "CREATE TABLE todos (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                text TEXT NOT NULL,
                done INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER,
                done_at INTEGER,
                note TEXT NOT NULL DEFAULT ''
            );
            INSERT INTO todos(text, done, created_at, note) VALUES
                ('单行', 0, 1, '只有一行'),
                ('多行', 0, 2, '第一行
第二行'),
                ('空笔记', 0, 3, ''),
                ('空行归一', 0, 4, '

正文');",
        )
        .expect("造 PL010 期库必须成功");
        Storage {
            conn,
            now: Arc::new(system_now),
        }
    }

    #[test]
    fn migration_splits_note_into_blocks_and_drops_column() {
        // PL027：存量 note（单行/多行/空）→ 文本块（一段一行一块）；迁移后 note 列退役
        let st = pl010_storage_with_notes();
        st.init().expect("迁移必须成功");
        let items = st.list().expect("读取必须成功");
        let id_of = |text: &str| -> i64 {
            items
                .iter()
                .find(|i| i.text == text)
                .map(|i| i.id)
                .expect("存量行必须在")
        };
        let single = st.note_blocks(id_of("单行")).expect("读块必须成功");
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].text, "只有一行");
        let multi = st.note_blocks(id_of("多行")).expect("读块必须成功");
        assert_eq!(multi.len(), 2, "多行按换行拆成两块");
        assert_eq!(multi[0].text, "第一行");
        assert_eq!(multi[1].text, "第二行");
        let empty = st.note_blocks(id_of("空笔记")).expect("读块必须成功");
        assert_eq!(
            empty.len(),
            1,
            "空 note → 一个空文本块（不变量：至少一个文本块）"
        );
        assert_eq!(empty[0].text, "");
        assert!(st.get(id_of("单行")).expect("读必须成功").has_note);
        assert!(!st.get(id_of("空笔记")).expect("读必须成功").has_note);
        // 幂等：二次 init 不重复建块
        st.init().expect("二次迁移必须幂等");
        assert_eq!(
            st.note_blocks(id_of("多行")).expect("读块必须成功").len(),
            2
        );
        // note 列已退役（再读该列必然报错）
        assert!(st
            .conn
            .query_row("SELECT note FROM todos LIMIT 1", [], |row| row
                .get::<_, String>(0))
            .is_err());
    }

    #[test]
    fn migration_is_idempotent() {
        let st = legacy_storage();
        st.init().expect("首次迁移必须成功");
        st.init().expect("二次迁移必须幂等（列已存在不重复 ALTER）");
        assert_eq!(st.list().expect("读取必须成功").len(), 2);
    }

    #[test]
    fn migration_rolls_back_all_rows_when_insert_fails() {
        // FIX014.4 / PL028：第二行注入失败 → 整段迁移回滚；旧 note 列仍在，重试可完整迁移
        let st = pl010_storage_with_notes();
        st.conn
            .execute_batch(
                "CREATE TABLE blocks (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    owner_kind TEXT NOT NULL,
                    owner_id INTEGER NOT NULL,
                    sort_order INTEGER NOT NULL,
                    kind TEXT NOT NULL DEFAULT 'text',
                    text TEXT NOT NULL DEFAULT '',
                    image_hash TEXT,
                    image_file TEXT,
                    image_origin TEXT,
                    source_url TEXT,
                    deleted_at INTEGER
                 );
                 CREATE TRIGGER fail_second_note_block
                 BEFORE INSERT ON blocks
                 WHEN NEW.owner_kind = 'note' AND NEW.owner_id = 2
                 BEGIN
                     SELECT RAISE(ABORT, 'injected failure');
                 END;",
            )
            .expect("造故障触发器必须成功");
        st.init().expect_err("第二行注入失败必须返回错误");
        let count: i64 = st
            .conn
            .query_row(
                "SELECT COUNT(*) FROM blocks WHERE owner_kind = 'note'",
                [],
                |row| row.get(0),
            )
            .expect("计数必须成功");
        assert_eq!(count, 0, "失败后不得留下半迁移块");
        assert!(
            st.column_set("todos")
                .expect("探列必须成功")
                .contains("note"),
            "迁移失败不得误删旧 note 列"
        );
        st.conn
            .execute_batch("DROP TRIGGER fail_second_note_block;")
            .expect("移除故障触发器必须成功");
        st.init().expect("故障解除后必须可完整重试");
        let count: i64 = st
            .conn
            .query_row(
                "SELECT COUNT(*) FROM blocks WHERE owner_kind = 'note'",
                [],
                |row| row.get(0),
            )
            .expect("计数必须成功");
        assert_eq!(count, 5, "四行笔记按行拆块：1 + 2 + 1 + 1");
        assert!(!st.column_set("todos").expect("探列").contains("note"));
    }

    #[test]
    fn new_row_gets_created_at_and_no_blocks() {
        // 注入固定时间源：add 落 created_at = now（PL027：新行无块、has_note 不亮）
        let fixed = 1_700_000_000_000i64;
        let st = Storage::open_in_memory_with_now(Arc::new(move || fixed)).expect("库必须可开");
        let item = st.add("新条目").expect("写入必须成功");
        assert_eq!(item.created_at, Some(fixed));
        assert_eq!(item.done_at, None);
        assert!(!item.has_note);
        assert!(st.note_blocks(item.id).expect("读块必须成功").is_empty());
        let read = st.get(item.id).expect("读取必须成功");
        assert_eq!(read.created_at, Some(fixed));
    }

    #[test]
    fn toggle_sets_done_at_forward_and_nulls_backward() {
        let step = Arc::new(AtomicI64::new(1_700_000_000_000));
        let step2 = Arc::clone(&step);
        let st = Storage::open_in_memory_with_now(Arc::new(move || step2.load(Ordering::SeqCst)))
            .expect("库必须可开");
        let item = st.add("任务").expect("写入必须成功");
        step.store(1_700_000_100_000, Ordering::SeqCst);
        let done = st.toggle(item.id).expect("勾选必须成功");
        assert_eq!(
            done.done_at,
            Some(1_700_000_100_000),
            "勾选置 done_at = now"
        );
        step.store(1_700_000_200_000, Ordering::SeqCst);
        let back = st.toggle(item.id).expect("退回必须成功");
        assert_eq!(back.done_at, None, "退回清 done_at");
    }

    // ===== PL011.1 归档视图（TDD） =====

    /// 注入可步进时钟的存储（归档排序断言：逐条勾选落不同 done_at）
    fn stepped_storage() -> (Storage, Arc<std::sync::atomic::AtomicI64>) {
        let clock = Arc::new(AtomicI64::new(1_700_000_000_000));
        let clock2 = Arc::clone(&clock);
        let st = Storage::open_in_memory_with_now(Arc::new(move || clock2.load(Ordering::SeqCst)))
            .expect("库必须可开");
        (st, clock)
    }

    #[test]
    fn list_done_orders_by_done_at_desc() {
        let (st, clock) = stepped_storage();
        // 依次勾选 a、b、c（done_at 递增）→ 归档视图应 c、b、a（最新完成在最上）
        let a = st.add("甲").expect("写入必须成功");
        let b = st.add("乙").expect("写入必须成功");
        let c = st.add("丙").expect("写入必须成功");
        for (id, ms) in [(a.id, 100i64), (b.id, 200), (c.id, 300)] {
            clock.store(1_700_000_000_000 + ms, Ordering::SeqCst);
            st.toggle(id).expect("勾选必须成功");
        }
        let ids: Vec<i64> = st
            .list_done()
            .expect("读取必须成功")
            .into_iter()
            .map(|it| it.id)
            .collect();
        assert_eq!(ids, vec![c.id, b.id, a.id], "done_at 倒序 = 最新完成在最上");
    }

    #[test]
    fn list_done_same_done_at_ties_break_by_id_desc() {
        let (st, clock) = stepped_storage();
        // 三条同一时刻勾选（done_at 相同）→ 按 id 倒序稳定
        let a = st.add("甲").expect("写入必须成功");
        let b = st.add("乙").expect("写入必须成功");
        let c = st.add("丙").expect("写入必须成功");
        st.toggle(a.id).expect("勾选必须成功");
        st.toggle(b.id).expect("勾选必须成功");
        st.toggle(c.id).expect("勾选必须成功");
        let _ = clock;
        let ids: Vec<i64> = st
            .list_done()
            .expect("读取必须成功")
            .into_iter()
            .map(|it| it.id)
            .collect();
        assert_eq!(ids, vec![c.id, b.id, a.id], "同 done_at 按 id 倒序");
    }

    #[test]
    fn list_done_excludes_undone_and_empty_ok() {
        let (st, _clock) = stepped_storage();
        // 空归档 = 空 vec（正常态）；未完成条目不进归档视图
        assert!(st.list_done().expect("读取必须成功").is_empty());
        let a = st.add("未完成").expect("写入必须成功");
        let _ = a;
        assert!(st.list_done().expect("读取必须成功").is_empty());
    }

    // ===== PATCH001 归档 7 天自动回收（TDD） =====

    #[test]
    fn purge_deletes_only_expired_done_items() {
        let (st, clock) = stepped_storage();
        let t0 = clock.load(Ordering::SeqCst);
        let old = st.add("老条目").expect("写入必须成功");
        let fresh = st.add("新条目").expect("写入必须成功");
        // old 勾选于 T0；fresh 勾选于 T0 + 3 天
        st.toggle(old.id).expect("勾选必须成功");
        clock.store(t0 + 3 * 24 * 3600 * 1000, Ordering::SeqCst);
        st.toggle(fresh.id).expect("勾选必须成功");
        // 推进到恰好 T0 + 7 天：cutoff = T0，old 的 done_at == cutoff 不回收（< 才删）
        clock.store(t0 + crate::todo::ARCHIVE_RETENTION_MS, Ordering::SeqCst);
        let cutoff = clock.load(Ordering::SeqCst) - crate::todo::ARCHIVE_RETENTION_MS;
        assert_eq!(
            st.purge_expired_done(cutoff).expect("回收必须成功"),
            0,
            "恰好满 7 天不回收"
        );
        // 再 +1ms：old 超期 1ms 回收；fresh（done_at = T0+3d）差近 3 天保留
        clock.store(clock.load(Ordering::SeqCst) + 1, Ordering::SeqCst);
        let cutoff = clock.load(Ordering::SeqCst) - crate::todo::ARCHIVE_RETENTION_MS;
        assert_eq!(
            st.purge_expired_done(cutoff).expect("回收必须成功"),
            1,
            "超期 1ms 回收 1 条"
        );
        let rest = st.list_done().expect("读取必须成功");
        assert_eq!(rest.len(), 1, "未满期条目保留在归档");
        assert_eq!(rest[0].id, fresh.id);
        assert!(
            !st.list()
                .expect("读取必须成功")
                .iter()
                .any(|it| it.id == old.id),
            "回收条目从库中消失"
        );
    }

    #[test]
    fn purge_skips_null_done_at_and_unchecked() {
        let (st, clock) = stepped_storage();
        let a = st.add("迁移遗留").expect("写入必须成功");
        let b = st.add("未完成").expect("写入必须成功");
        // 直改 SQL 模拟迁移遗留形态：done = 1 且 done_at = NULL（PL010"不模拟历史
        // 时间"回填语义）——正常路径 toggle 勾选必带 done_at，此形态只能来自存量
        st.conn
            .execute(
                "UPDATE todos SET done = 1, done_at = NULL WHERE id = ?1",
                rusqlite::params![a.id],
            )
            .expect("模拟存量必须成功");
        // 推进远超 7 天：NULL 行与未完成条目均不在回收谓词内
        clock.store(
            clock.load(Ordering::SeqCst) + 100 * 24 * 3600 * 1000,
            Ordering::SeqCst,
        );
        let cutoff = clock.load(Ordering::SeqCst) - crate::todo::ARCHIVE_RETENTION_MS;
        assert_eq!(
            st.purge_expired_done(cutoff).expect("回收必须成功"),
            0,
            "NULL done_at 与未完成条目均不回收"
        );
        assert_eq!(
            st.list_done().expect("读取必须成功").len(),
            1,
            "迁移遗留归档行保留"
        );
        assert!(
            st.list()
                .expect("读取必须成功")
                .iter()
                .any(|it| it.id == b.id),
            "未完成条目不受回收影响"
        );
    }

    #[test]
    fn recheck_restarts_retention_clock() {
        let (st, clock) = stepped_storage();
        let t0 = clock.load(Ordering::SeqCst);
        let item = st.add("任务").expect("写入必须成功");
        st.toggle(item.id).expect("勾选必须成功"); // done_at = T0
                                                   // 6 天后退回：done_at 清 NULL，计时清零
        clock.store(t0 + 6 * 24 * 3600 * 1000, Ordering::SeqCst);
        st.toggle(item.id).expect("退回必须成功");
        // 推进到 T0 + 7 天 + 500ms：若按首次勾选计时早已超期，重计时则未满
        clock.store(
            t0 + crate::todo::ARCHIVE_RETENTION_MS + 500,
            Ordering::SeqCst,
        );
        let cutoff = clock.load(Ordering::SeqCst) - crate::todo::ARCHIVE_RETENTION_MS;
        assert_eq!(
            st.purge_expired_done(cutoff).expect("回收必须成功"),
            0,
            "退回后计时清零不回收"
        );
        // 重勾于此刻 → 新 done_at，要到 T0 + 14 天 + 500ms 才到期
        st.toggle(item.id).expect("重勾必须成功");
        assert_eq!(
            st.purge_expired_done(cutoff).expect("回收必须成功"),
            0,
            "重勾按新 done_at 计时"
        );
        clock.store(
            t0 + 2 * crate::todo::ARCHIVE_RETENTION_MS + 600,
            Ordering::SeqCst,
        );
        let cutoff = clock.load(Ordering::SeqCst) - crate::todo::ARCHIVE_RETENTION_MS;
        assert_eq!(
            st.purge_expired_done(cutoff).expect("回收必须成功"),
            1,
            "新计时满 7 天后回收"
        );
    }

    #[test]
    fn rename_updates_text_only() {
        let st = storage();
        let item = st.add("旧名").expect("写入必须成功");
        let renamed = st.rename(item.id, "新名").expect("改名必须成功");
        assert_eq!(renamed.text, "新名");
        assert!(!renamed.has_note, "改名不触碰详情");
        assert!(matches!(
            st.rename(99, "x"),
            Err(StorageError::NotFound(99))
        ));
    }

    #[test]
    fn has_note_reflects_blocks() {
        // PL027 口径：**任一块非空**——文本块 trim 非空 或 存在图块（纯图条目也亮）
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        assert!(!st.get(item.id).expect("读取必须成功").has_note);
        let saved = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "有内容")])
            .expect("写块必须成功");
        assert!(
            st.get(item.id).expect("读取必须成功").has_note,
            "非空文本块 → 亮"
        );
        st.set_note_blocks(&dir, item.id, &[nb_text(saved[0].id, "   ")])
            .expect("写纯空白必须成功");
        assert!(
            !st.get(item.id).expect("读取必须成功").has_note,
            "纯空白文本块 → 不亮"
        );
        st.set_note_blocks(&dir, item.id, &[nb_text(saved[0].id, "")])
            .expect("清空必须成功");
        assert!(!st.get(item.id).expect("读取必须成功").has_note);
        // 纯图条目也亮（用户定案）
        st.add_note_image_block(
            &dir,
            item.id,
            saved[0].id,
            "",
            "",
            &png_bytes(),
            None,
            "261018000000",
        )
        .expect("插图必须成功");
        assert!(
            st.get(item.id).expect("读取必须成功").has_note,
            "纯图条目 → 亮"
        );
    }

    // ===== PL013.1 排序持久化（TDD） =====

    /// 造旧 schema 库（V0.1.1 原始形态：todos/bubbles 均无 sort_order），插入存量行
    fn legacy_storage_with_bubbles() -> Storage {
        let conn = Connection::open_in_memory().expect("内存库必须可开");
        conn.execute_batch(
            "CREATE TABLE todos (
                id   INTEGER PRIMARY KEY AUTOINCREMENT,
                text TEXT NOT NULL,
                done INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE bubbles (
                id   INTEGER PRIMARY KEY AUTOINCREMENT,
                text TEXT NOT NULL
            );
            INSERT INTO todos(text, done) VALUES ('旧一', 0);
            INSERT INTO todos(text, done) VALUES ('旧二', 0);
            INSERT INTO todos(text, done) VALUES ('旧三', 0);
            INSERT INTO bubbles(text) VALUES ('旧泡一');
            INSERT INTO bubbles(text) VALUES ('旧泡二');",
        )
        .expect("旧 schema 必须可建");
        Storage {
            conn,
            now: Arc::new(system_now),
        }
    }

    #[test]
    fn migration_backfills_sort_order() {
        let st = legacy_storage_with_bubbles();
        st.init().expect("迁移必须成功");
        // 存量回填 = 现序号：未完成按 id 升序得 0/1/2（list 视图语义）
        let ids: Vec<i64> = st
            .list()
            .expect("读取必须成功")
            .into_iter()
            .map(|it| it.id)
            .collect();
        assert_eq!(ids.len(), 3, "三条存量未完成行都在");
        // 迁移后 list 顺序稳定（回填后 sort_order 与原 id 序一致）
        let first = st.list().expect("读取必须成功");
        assert!(
            first.windows(2).all(|w| w[0].id < w[1].id),
            "回填序 = 原 id 序"
        );
    }

    #[test]
    fn reorder_todos_persists_new_order() {
        let st = storage();
        let a = st.add("甲").expect("写入必须成功");
        let b = st.add("乙").expect("写入必须成功");
        let c = st.add("丙").expect("写入必须成功");
        // 拖拽语义：把 a 挪到 c 后面 → b、c、a
        st.reorder_todos(&[b.id, c.id, a.id]).expect("重排必须成功");
        let ids: Vec<i64> = st
            .list()
            .expect("读取必须成功")
            .into_iter()
            .map(|it| it.id)
            .collect();
        assert_eq!(ids, vec![b.id, c.id, a.id], "list 按新 sort_order 输出");
    }

    #[test]
    fn reorder_todos_ignores_done_rows_in_list() {
        let st = storage();
        let a = st.add("甲").expect("写入必须成功");
        let b = st.add("乙").expect("写入必须成功");
        let c = st.add("丙").expect("写入必须成功");
        st.toggle(c.id).expect("勾选必须成功");
        // 活动项重排不受 done 项影响：sort_order 落库，list 未完成段按新序
        st.reorder_todos(&[b.id, a.id]).expect("重排必须成功");
        let ids: Vec<i64> = st
            .list()
            .expect("读取必须成功")
            .into_iter()
            .map(|it| it.id)
            .collect();
        assert_eq!(ids, vec![b.id, a.id, c.id], "done 项沿原位（id 序兜底）");
    }

    #[test]
    fn reorder_todos_partial_id_set_is_error() {
        let st = storage();
        let a = st.add("甲").expect("写入必须成功");
        let _b = st.add("乙").expect("写入必须成功");
        // 长度不符（2 个活动项只给 1 个 id）：拒绝执行防丢行
        assert!(matches!(
            st.reorder_todos(&[a.id]),
            Err(StorageError::ReorderMismatch(_))
        ));
    }

    #[test]
    fn reorder_todos_ghost_id_is_error() {
        let st = storage();
        let a = st.add("甲").expect("写入必须成功");
        let b = st.add("乙").expect("写入必须成功");
        // 幽灵 id：集合内含不存在的 id（长度恰好凑对也拒）
        assert!(matches!(
            st.reorder_todos(&[a.id, b.id, 99]),
            Err(StorageError::ReorderMismatch(_))
        ));
    }

    #[test]
    fn reorder_todos_duplicate_id_is_error() {
        let st = storage();
        let a = st.add("甲").expect("写入必须成功");
        let b = st.add("乙").expect("写入必须成功");
        // 重复 id：集合非法（长度对但差集虽空——去重后长度不符同拒）
        assert!(matches!(
            st.reorder_todos(&[a.id, a.id, b.id]),
            Err(StorageError::ReorderMismatch(_))
        ));
    }

    #[test]
    fn reorder_todos_keeps_done_rows_sort_order() {
        let st = storage();
        let a = st.add("甲").expect("写入必须成功");
        let b = st.add("乙").expect("写入必须成功");
        st.toggle(b.id).expect("勾选必须成功");
        // done 行的 sort_order 不被 reorder 触碰：归档序仍由 done_at 裁决
        st.reorder_todos(&[a.id]).expect("单元素重排必须成功");
        let done = st.list_done().expect("读取必须成功");
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].id, b.id);
    }

    #[test]
    fn reorder_bubbles_persists_new_order() {
        let st = storage();
        let a = st.add_bubble("泡一").expect("写入必须成功").added_item();
        let b = st.add_bubble("泡二").expect("写入必须成功").added_item();
        let c = st.add_bubble("泡三").expect("写入必须成功").added_item();
        // 气泡全量集重排：list_bubbles 输出 = 传入序（前端展示序即存储序）
        st.reorder_bubbles(&[c.id, a.id, b.id])
            .expect("重排必须成功");
        let ids: Vec<i64> = st
            .list_bubbles()
            .expect("读取必须成功")
            .into_iter()
            .map(|it| it.id)
            .collect();
        assert_eq!(ids, vec![c.id, a.id, b.id], "气泡按新 sort_order 输出");
    }

    #[test]
    fn reorder_bubbles_partial_or_ghost_is_error() {
        let st = storage();
        let a = st.add_bubble("泡一").expect("写入必须成功").added_item();
        let _b = st.add_bubble("泡二").expect("写入必须成功").added_item();
        assert!(matches!(
            st.reorder_bubbles(&[a.id]),
            Err(StorageError::ReorderMismatch(_))
        ));
        assert!(matches!(
            st.reorder_bubbles(&[a.id, 99]),
            Err(StorageError::ReorderMismatch(_))
        ));
    }

    #[test]
    fn new_rows_get_topmost_sort_order() {
        let st = storage();
        let a = st.add("甲").expect("写入必须成功");
        let b = st.add("乙").expect("写入必须成功");
        st.reorder_todos(&[b.id, a.id]).expect("重排必须成功");
        let c = st.add("丙").expect("写入必须成功");
        // 新行 sort_order 排头：置顶插入不打乱已有排序（list 首位，2026-09-30 用户定案）
        let ids: Vec<i64> = st
            .list()
            .expect("读取必须成功")
            .into_iter()
            .map(|it| it.id)
            .collect();
        assert_eq!(ids, vec![c.id, b.id, a.id], "新行落排头");
    }

    // ===== PL027 详情块（note_blocks：一段一行一块 + 图块混排 + 域内引用计数）TDD =====

    /// 造块辅助（id = 0 = 新块）
    fn nb_text(id: i64, text: &str) -> NoteBlock {
        NoteBlock {
            id,
            kind: NoteBlockKind::Text,
            text: text.to_string(),
            image_file: None,
        }
    }

    #[test]
    fn note_blocks_table_ready_and_empty_by_default() {
        let st = storage();
        let item = st.add("任务").expect("写入必须成功");
        assert!(st.note_blocks(item.id).expect("读块必须成功").is_empty());
        assert!(!item.has_note, "新条目无详情内容");
    }

    #[test]
    fn set_note_blocks_upserts_and_keeps_ids() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let saved = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "第一行"), nb_text(0, "第二行")])
            .expect("写块必须成功");
        assert_eq!(saved.len(), 2);
        assert!(saved[0].id > 0, "回填 id");
        // 差分 upsert：改首块 + 追加一块 → 既有块 id 稳定（前端不重挂失焦点）
        let first_id = saved[0].id;
        let updated = st
            .set_note_blocks(
                &dir,
                item.id,
                &[
                    nb_text(first_id, "改过的"),
                    nb_text(saved[1].id, "第二行"),
                    nb_text(0, "第三行"),
                ],
            )
            .expect("再写必须成功");
        assert_eq!(updated.len(), 3);
        assert_eq!(updated[0].id, first_id, "既有块 id 稳定");
        assert_eq!(updated[0].text, "改过的");
        assert_eq!(updated[2].text, "第三行");
    }

    #[test]
    fn set_note_blocks_missing_todo_is_not_found() {
        // FIX014.12：迟到保存不得给不存在的 todo 写孤儿块。
        let st = storage();
        let dir = temp_images_dir();
        let err = st
            .set_note_blocks(&dir, 999, &[nb_text(0, "孤儿")])
            .expect_err("不存在的 todo 必须拒绝");
        assert!(matches!(err, StorageError::NotFound(999)));
        assert!(st.note_blocks(999).expect("读块必须成功").is_empty());
    }

    #[test]
    fn set_note_blocks_rejects_duplicate_positive_ids() {
        // FIX014.12：重复正 id 会 last-wins、导致块集缩短；入口显式拒绝。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let saved = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "甲"), nb_text(0, "乙")])
            .expect("写块必须成功");
        let duplicate = vec![saved[0].clone(), saved[0].clone()];
        let err = st
            .set_note_blocks(&dir, item.id, &duplicate)
            .expect_err("重复 id 必须拒绝");
        assert!(matches!(err, StorageError::ReorderMismatch(_)));
        assert_eq!(
            st.note_blocks(item.id).expect("读块必须成功").len(),
            2,
            "拒绝后原块集不得改变"
        );
    }

    #[test]
    fn set_note_blocks_rejects_image_from_text_row() {
        // FIX015.18：文本行不得被一条 Image 入参原地改成无文件图块。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let saved = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "正文")])
            .expect("写块必须成功");
        let err = st
            .set_note_blocks(&dir, item.id, &[nb_image(saved[0].id)])
            .expect_err("文本 id 伪装图块必须拒绝");
        assert!(matches!(err, StorageError::ReorderMismatch(_)));
        let current = st.note_blocks(item.id).expect("读块必须成功");
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].kind, NoteBlockKind::Text);
        assert_eq!(current[0].text, "正文");
    }

    #[test]
    fn set_note_blocks_rejects_image_row_without_file() {
        // FIX015.18：库内已有 kind=image/image_file=NULL 的幽灵行也必须拒绝保存。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let saved = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "正文")])
            .expect("写块必须成功");
        st.conn
            .execute(
                "UPDATE blocks SET kind = 'image', text = '', image_file = NULL
                 WHERE id = ?1",
                [saved[0].id],
            )
            .expect("构造幽灵图块必须成功");
        let err = st
            .set_note_blocks(&dir, item.id, &[nb_image(saved[0].id)])
            .expect_err("无文件图块必须拒绝");
        assert!(matches!(err, StorageError::ReorderMismatch(_)));
    }

    #[test]
    fn set_note_blocks_rejects_positive_id_from_other_todo() {
        // FIX014.46：跨条目的陈旧文本 id 不得被“已删除行”兜底复制成当前条目的新块。
        let st = storage();
        let dir = temp_images_dir();
        let first = st.add("甲").expect("写入必须成功");
        let second = st.add("乙").expect("写入必须成功");
        let first_blocks = st
            .set_note_blocks(&dir, first.id, &[nb_text(0, "甲块")])
            .expect("第一条写块必须成功");
        let err = st
            .set_note_blocks(&dir, second.id, &[nb_text(first_blocks[0].id, "乙块")])
            .expect_err("跨条目 id 必须拒绝");
        assert!(matches!(err, StorageError::ReorderMismatch(_)));
        assert!(
            st.note_blocks(second.id).expect("读块必须成功").is_empty(),
            "拒绝后第二条不得写入任何块"
        );
        assert_eq!(
            st.note_blocks(first.id).expect("读块必须成功").len(),
            1,
            "第一条原块不得受影响"
        );
    }

    /// PATCH002.72 C7：**旧 id 的行已被删除 ⇒ 按新块插入**（撤销"粘贴替换选区"要把被删的行写回；
    /// 原实现报 `NotFound` ⇒ 整次保存失败 ⇒ 撤销内容永远落不了库 ✗）
    #[test]
    fn set_note_blocks_reinserts_missing_text_id() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let saved = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "原文")])
            .expect("写块必须成功");
        let old_id = saved[0].id;
        // 用另一个块覆盖 ⇒ 差分删除会把 old_id 那一行删掉
        st.set_note_blocks(&dir, item.id, &[nb_text(0, "临时")])
            .expect("覆盖保存必须成功");
        // 把**旧 id** 写回 ⇒ 行已不存在 ⇒ 必须 upsert（原实现 NotFound ✗）
        let restored = st
            .set_note_blocks(&dir, item.id, &[nb_text(old_id, "原文")])
            .expect("旧 id 缺失时必须插入而不是拒绝");
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].text, "原文");
        assert!(restored[0].id > 0, "新行必须有 id");
    }

    #[test]
    fn paste_image_reuses_same_file_for_same_bytes() {
        // 引用计数核心断言：同一张图两次插入 = 一份文件、两个块引用（不存两份）
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "文字")])
            .expect("写块必须成功");
        let after = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "文",
                "字",
                &png_bytes(),
                None,
                "261018000000",
            )
            .expect("插图必须成功");
        assert_eq!(after.len(), 3, "块变 3 个");
        assert_eq!(after[1].kind, NoteBlockKind::Image);
        let rel = after[1].image_file.clone().expect("图块必有文件");
        // 第二次插入同字节（插到另一块）
        let again = st
            .add_note_image_block(
                &dir,
                item.id,
                after[0].id,
                "",
                "",
                &png_bytes(),
                None,
                "261018000001",
            )
            .expect("再插必须成功");
        let images: Vec<&NoteBlock> = again
            .iter()
            .filter(|b| b.kind == NoteBlockKind::Image)
            .collect();
        assert_eq!(images.len(), 2, "两个图块");
        assert_eq!(images[0].image_file.as_deref(), Some(rel.as_str()));
        assert_eq!(
            images[1].image_file.as_deref(),
            Some(rel.as_str()),
            "同内容复用同一文件（不存两份）"
        );
        let folders = std::fs::read_dir(&dir)
            .expect("目录可读")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("note_"))
            .count();
        assert_eq!(folders, 1, "盘上只落一份文件");
    }

    #[test]
    fn paste_parts_reuses_same_image_within_one_batch() {
        // FIX014.14：同一批两张同图，第二张必须命中批内 hash 缓存，不能落第二份。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "文字")])
            .expect("写块必须成功");
        let parts = vec![
            NotePastePart::Image {
                bytes: png_bytes(),
                orig_name: None,
            },
            NotePastePart::Image {
                bytes: png_bytes(),
                orig_name: None,
            },
        ];
        let (blocks, _ids) = st
            .insert_note_parts(&dir, item.id, base[0].id, "", "", &parts, "261022000000")
            .expect("同批插入必须成功");
        let image_paths: Vec<&str> = blocks
            .iter()
            .filter(|b| b.kind == NoteBlockKind::Image)
            .filter_map(|b| b.image_file.as_deref())
            .collect();
        assert_eq!(image_paths.len(), 2);
        assert_eq!(image_paths[0], image_paths[1], "同批同图必须复用路径");
        assert_eq!(note_folder_count(&dir), 1, "盘上只能有一个 note_ 文件夹");
    }

    #[test]
    fn preview_named_original_does_not_overwrite_image() {
        // FIX014.16：原名 preview.png 时原图改 original.png，预览仍独立。
        let st = storage();
        let dir = temp_images_dir();
        let bytes = png_bytes();
        let preview = b"preview-bytes";
        let (_, rel) = st
            .write_note_image_prepared(
                &dir,
                &bytes,
                Some("preview.png"),
                "261022000000",
                Some(preview),
            )
            .expect("写图必须成功");
        assert!(rel.ends_with("original.png"), "原图必须改名");
        let folder = dir.join(rel.rsplit_once('/').expect("含子目录").0);
        assert_eq!(
            std::fs::read(dir.join(&rel)).expect("读原图必须成功"),
            bytes
        );
        assert_eq!(
            std::fs::read(folder.join("preview.png")).expect("读预览必须成功"),
            preview
        );
    }

    #[test]
    fn release_note_image_rejects_unsafe_paths() {
        // FIX014.17：空串 / 目录穿越不得 join 到 images 根或外部。
        let st = storage();
        let dir = temp_images_dir();
        let sentinel = dir.join("sentinel");
        std::fs::create_dir_all(&sentinel).expect("哨兵目录必须可建");
        assert!(matches!(
            st.release_note_image(&dir, ""),
            Err(StorageError::InvalidImagePath(_))
        ));
        assert!(matches!(
            st.release_note_image(&dir, "../sentinel"),
            Err(StorageError::InvalidImagePath(_))
        ));
        assert!(sentinel.is_dir(), "非法路径不得删除哨兵");
        assert!(is_safe_image_folder("bubble_261022_1", "bubble_"));
        assert!(!is_safe_image_folder("", "bubble_"));
        assert!(!is_safe_image_folder("../bubble_1", "bubble_"));
        assert!(!is_safe_image_folder("note_1", "bubble_"));
    }

    #[test]
    fn paste_image_splits_block_into_three() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "前半后半")])
            .expect("写块必须成功");
        let after = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "前半",
                "后半",
                &png_bytes(),
                None,
                "261018000000",
            )
            .expect("插图必须成功");
        let texts: Vec<&str> = after.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["前半", "", "后半"],
            "光标处切分 before/图/after"
        );
    }

    /// 盘上 `note_*` 文件夹数（断言"校验在落盘之前"用）
    fn note_folder_count(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir)
            .map(|it| {
                it.flatten()
                    .filter(|e| {
                        e.path().is_dir() && e.file_name().to_string_lossy().starts_with("note_")
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    #[test]
    fn deleted_image_is_soft_kept_until_purge() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "文字")])
            .expect("写块必须成功");
        let with_img = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "文字",
                "",
                &png_bytes(),
                None,
                "261018000000",
            )
            .expect("插图必须成功");
        let image_id = with_img
            .iter()
            .find(|b| b.kind == NoteBlockKind::Image)
            .expect("必须有图块")
            .id;
        assert_eq!(note_folder_count(&dir), 1);

        // 删除图块：行软删除、文件保留，撤销可用旧 id 复活
        st.set_note_blocks(&dir, item.id, &[nb_text(base[0].id, "文字")])
            .expect("删图保存必须成功");
        assert!(st
            .note_blocks(item.id)
            .expect("读块必须成功")
            .iter()
            .all(|b| b.kind == NoteBlockKind::Text));
        assert_eq!(note_folder_count(&dir), 1, "关板前原图必须保留");

        let restored = st
            .set_note_blocks(
                &dir,
                item.id,
                &[nb_text(base[0].id, "文字"), nb_image(image_id)],
            )
            .expect("撤销恢复图块必须成功");
        assert_eq!(restored.len(), 2);
        assert!(restored.iter().any(|b| b.kind == NoteBlockKind::Image));

        // 再次删除并关板收口：硬删 + 文件释放
        st.set_note_blocks(&dir, item.id, &[nb_text(base[0].id, "文字")])
            .expect("再次删图必须成功");
        assert_eq!(
            st.purge_deleted_note_blocks(&dir, Some(item.id))
                .expect("关板收口必须成功"),
            1
        );
        assert_eq!(note_folder_count(&dir), 0, "关板后原图释放");
    }

    #[test]
    fn set_note_blocks_rejects_image_to_text_downgrade() {
        // FIX015.2：图块 id 不得原地降级为文本——否则 image_file 被清空且文件释放，
        // 撤销/粘贴失败恢复都无法找回。异常载荷必须在存储层拒绝。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "原文")])
            .expect("写块必须成功");
        let after = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "原文",
                "",
                &png_bytes(),
                None,
                "261023000000",
            )
            .expect("插图必须成功");
        let image = after
            .iter()
            .find(|b| b.kind == NoteBlockKind::Image)
            .expect("必须有图块");
        let rel = image.image_file.clone().expect("图块必须有文件");
        assert!(dir.join(&rel).is_file());

        let err = st
            .set_note_blocks(
                &dir,
                item.id,
                &[nb_text(base[0].id, "原文"), nb_text(image.id, "错误降级")],
            )
            .expect_err("图块转文本必须拒绝");
        assert!(matches!(err, StorageError::ReorderMismatch(_)));
        assert!(dir.join(&rel).is_file(), "拒绝后原图必须保留");
        let current = st.note_blocks(item.id).expect("读块必须成功");
        assert!(current.iter().any(|b| b.kind == NoteBlockKind::Image));
    }

    /// 图片块入参夹具（`set_note_blocks` 对 Image 只改 sort_order，故只需 id/kind）
    fn nb_image(id: i64) -> NoteBlock {
        NoteBlock {
            id,
            kind: NoteBlockKind::Image,
            text: String::new(),
            image_file: None,
        }
    }

    #[test]
    fn purge_deleted_note_blocks_none_sweeps_all_todos() {
        // FIX014.2 启动分支：todo_id=None 必须清掉所有条目的软删除图块，而不是只清一个。
        let st = storage();
        let dir = temp_images_dir();
        let first = st.add("甲").expect("写入必须成功");
        let second = st.add("乙").expect("写入必须成功");
        let first_text = st
            .set_note_blocks(&dir, first.id, &[nb_text(0, "甲文")])
            .expect("第一条写块必须成功");
        let second_text = st
            .set_note_blocks(&dir, second.id, &[nb_text(0, "乙文")])
            .expect("第二条写块必须成功");
        st.add_note_image_block(
            &dir,
            first.id,
            first_text[0].id,
            "甲文",
            "",
            &png_bytes(),
            None,
            "261018010101",
        )
        .expect("第一条插图必须成功");
        st.add_note_image_block(
            &dir,
            second.id,
            second_text[0].id,
            "乙文",
            "",
            &png_bytes(),
            None,
            "261018010102",
        )
        .expect("第二条插图必须成功");
        st.set_note_blocks(&dir, first.id, &[nb_text(first_text[0].id, "甲文")])
            .expect("第一条删图必须成功");
        st.set_note_blocks(&dir, second.id, &[nb_text(second_text[0].id, "乙文")])
            .expect("第二条删图必须成功");

        let purged = st
            .purge_deleted_note_blocks(&dir, None)
            .expect("启动全量收口必须成功");
        assert_eq!(purged, 2, "两个条目的软删除图块都应清理");
        assert_eq!(st.note_blocks(first.id).expect("读块").len(), 1);
        assert_eq!(st.note_blocks(second.id).expect("读块").len(), 1);
    }

    #[test]
    fn purge_deleted_note_blocks_uses_one_reference_query() {
        // FIX017.5 / N-3：启动清理必须复用一次引用查询，不能逐夹全表 DISTINCT。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("清理").expect("写入必须成功");
        for (i, folder) in ["note_a", "note_b", "note_c"].iter().enumerate() {
            st.conn
                .execute(
                    "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text,
                         image_file, deleted_at)
                     VALUES ('note', ?1, ?2, 'image', '', ?3, 1)",
                    rusqlite::params![item.id, i as i64, format!("{folder}/1.png")],
                )
                .expect("插入软删除图块必须成功");
        }

        reset_note_ref_query_calls();
        let deleted = st
            .purge_deleted_note_blocks(&dir, None)
            .expect("启动清理必须成功");
        assert_eq!(deleted, 3);
        assert_eq!(note_ref_query_calls(), 1, "三个待释放夹只允许一次引用查询");
    }

    #[test]
    fn delete_release_keeps_folder_referenced_after_collect() {
        // FIX016.1：收集后、释放前新增引用，释放必须重新查引用并保留文件夹。
        let shared = std::sync::Arc::new(std::sync::Mutex::new(storage()));
        let dir = temp_images_dir();
        let (a, b, rel, folder) = {
            let st = shared.lock().expect("锁必须可用");
            let a = st.add("甲").expect("写入必须成功");
            let b = st.add("乙").expect("写入必须成功");
            let base = st
                .set_note_blocks(&dir, a.id, &[nb_text(0, "甲文")])
                .expect("写块必须成功");
            let with_img = st
                .add_note_image_block(
                    &dir,
                    a.id,
                    base[0].id,
                    "",
                    "",
                    &png_bytes(),
                    None,
                    "261025000001",
                )
                .expect("插图必须成功");
            let rel = with_img
                .iter()
                .find(|block| block.kind == NoteBlockKind::Image)
                .and_then(|block| block.image_file.clone())
                .expect("图块必须有文件");
            let folder = dir.join(rel.rsplit_once('/').expect("含子目录").0);
            (a.id, b.id, rel, folder)
        };

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let worker = {
            let shared = std::sync::Arc::clone(&shared);
            let dir = dir.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                let st = shared.lock().expect("锁必须可用");
                let folders = st
                    .remove_and_collect_note_folders(a)
                    .expect("删除并收集必须成功");
                drop(st);
                barrier.wait(); // 已收集，尚未释放
                barrier.wait(); // 等主线程新增引用
                let st = shared.lock().expect("锁必须可用");
                st.release_note_folders_if_unreferenced(&dir, &folders)
                    .expect("释放必须成功");
            })
        };

        barrier.wait();
        {
            let st = shared.lock().expect("锁必须可用");
            st.conn
                .execute(
                    "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text, image_file)
                     VALUES ('note', ?1, 0, 'image', '', ?2)",
                    rusqlite::params![b, rel],
                )
                .expect("新增引用必须成功");
        }
        barrier.wait();
        worker.join().expect("释放线程不得 panic");

        assert!(folder.is_dir(), "释放前新增引用必须保留文件夹");
    }

    #[test]
    fn pending_image_placeholder_upgrades_and_keeps_text_block() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "")])
            .expect("写块必须成功");
        let url = "https://example.com/a.png".to_string();
        let parts = vec![NotePastePart::PendingImage { url: url.clone() }];
        let (blocks, part_ids) = st
            .insert_note_parts(&dir, item.id, base[0].id, "", "", &parts, "261022000000")
            .expect("占位插入必须成功");
        assert_eq!(part_ids.len(), 1, "part_ids 与 parts 同序");
        let placeholder = blocks
            .iter()
            .find(|b| b.text == PENDING_IMAGE_TEXT)
            .expect("必须有下载中占位");
        assert_eq!(placeholder.kind, NoteBlockKind::Text);
        assert!(
            blocks
                .iter()
                .filter(|b| b.kind == NoteBlockKind::Text)
                .count()
                >= 2,
            "占位升级后仍要留一个文本块（占位自身不计）"
        );
        let updated = st
            .complete_pending_note_image(
                &dir,
                item.id,
                part_ids[0],
                &url,
                &png_bytes(),
                Some("pasted.png"),
                None,
                "261022000000",
                None,
                None,
            )
            .expect("后台落库必须成功")
            .expect("占位仍在，必须升级");
        assert_eq!(updated.kind, NoteBlockKind::Image);
        assert!(updated.image_file.is_some(), "图块必须有文件");
        let source: Option<String> = st
            .conn
            .query_row(
                "SELECT source_url FROM blocks WHERE id = ?1",
                [part_ids[0]],
                |row| row.get(0),
            )
            .expect("查 source_url");
        assert_eq!(source.as_deref(), Some(url.as_str()));
    }

    #[test]
    fn complete_pending_image_adds_missing_text_block() {
        // FIX019.6：占位是唯一文本块时升级为图块，必须补回空文本块。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "")])
            .expect("写块必须成功");
        let url = "https://example.com/only.png".to_string();
        let parts = vec![NotePastePart::PendingImage { url: url.clone() }];
        let (_, part_ids) = st
            .insert_note_parts(&dir, item.id, base[0].id, "锚", "", &parts, "261025000001")
            .expect("占位插入必须成功");
        // 删除其它文本块（上段 + 尾空块），模拟用户把占位留成唯一文本块。
        st.conn
            .execute(
                "DELETE FROM blocks WHERE owner_kind = 'note' AND owner_id = ?1 AND id <> ?2",
                rusqlite::params![item.id, part_ids[0]],
            )
            .expect("删除其它文本块必须成功");
        let before = st.note_blocks(item.id).expect("读块必须成功");
        assert_eq!(before.len(), 1, "只剩 pending 文本块");
        assert_eq!(before[0].kind, NoteBlockKind::Text);

        st.complete_pending_note_image(
            &dir,
            item.id,
            part_ids[0],
            &url,
            &png_bytes(),
            Some("only.png"),
            None,
            "261025000001",
            None,
            None,
        )
        .expect("后台落库必须成功")
        .expect("占位必须升级");

        let after = st.note_blocks(item.id).expect("回读必须成功");
        let image_count = after
            .iter()
            .filter(|block| block.kind == NoteBlockKind::Image)
            .count();
        let text: Vec<&NoteBlock> = after
            .iter()
            .filter(|block| block.kind == NoteBlockKind::Text && block.text.is_empty())
            .collect();
        assert_eq!(image_count, 1, "pending 必须升级为图块");
        assert_eq!(text.len(), 1, "升级后必须保留一个空文本块");
        assert!(
            after
                .last()
                .is_some_and(|block| block.kind == NoteBlockKind::Text),
            "空文本块应排在末尾，便于继续输入"
        );
    }

    #[test]
    fn stale_placeholder_save_preserves_completed_image() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "")])
            .expect("写块必须成功");
        let url = "https://example.com/a.png".to_string();
        let parts = vec![NotePastePart::PendingImage { url: url.clone() }];
        let (_, part_ids) = st
            .insert_note_parts(&dir, item.id, base[0].id, "", "", &parts, "261022000001")
            .expect("占位插入必须成功");
        st.complete_pending_note_image(
            &dir,
            item.id,
            part_ids[0],
            &url,
            &png_bytes(),
            Some("pasted.png"),
            None,
            "261022000001",
            None,
            None,
        )
        .expect("后台落库")
        .expect("必须升级");

        // 迟到保存仍带“下载中…”占位 → 保图块
        let mut stale = st.note_blocks(item.id).expect("读块");
        for block in &mut stale {
            if block.id == part_ids[0] {
                block.kind = NoteBlockKind::Text;
                block.text = PENDING_IMAGE_TEXT.to_string();
            }
        }
        let saved = st
            .set_note_blocks(&dir, item.id, &stale)
            .expect("迟到占位保存必须成功");
        let image = saved.iter().find(|b| b.id == part_ids[0]).expect("块仍在");
        assert_eq!(image.kind, NoteBlockKind::Image, "占位保存不得降级图块");
        assert!(image.image_file.is_some());

        // 迟到保存带原 URL → 同样保图块
        for block in &mut stale {
            if block.id == part_ids[0] {
                block.kind = NoteBlockKind::Text;
                block.text = url.clone();
            }
        }
        let saved = st
            .set_note_blocks(&dir, item.id, &stale)
            .expect("迟到 URL 保存必须成功");
        assert_eq!(
            saved
                .iter()
                .find(|b| b.id == part_ids[0])
                .expect("块仍在")
                .kind,
            NoteBlockKind::Image
        );

        // 用户真正改成其他文本 → 允许降级并释放图文件
        for block in &mut stale {
            if block.id == part_ids[0] {
                block.kind = NoteBlockKind::Text;
                block.text = "用户改过".to_string();
            }
        }
        let saved = st
            .set_note_blocks(&dir, item.id, &stale)
            .expect("真实编辑必须成功");
        let text = saved.iter().find(|b| b.id == part_ids[0]).expect("块仍在");
        assert_eq!(text.kind, NoteBlockKind::Text);
        assert_eq!(text.text, "用户改过");
        assert!(text.image_file.is_none(), "降级后文件引用清空");
    }

    #[test]
    fn failed_pending_image_degrades_to_url_and_guards_late_placeholder() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "")])
            .expect("写块必须成功");
        let url = "https://example.com/b.png".to_string();
        let parts = vec![NotePastePart::PendingImage { url: url.clone() }];
        let (_, part_ids) = st
            .insert_note_parts(&dir, item.id, base[0].id, "", "", &parts, "261022000002")
            .expect("占位插入必须成功");
        assert!(
            st.fail_pending_note_image(item.id, part_ids[0], &url)
                .expect("失败降级必须成功"),
            "占位仍在时必须命中"
        );
        let blocks = st.note_blocks(item.id).expect("读块");
        let failed = blocks.iter().find(|b| b.id == part_ids[0]).expect("块仍在");
        assert_eq!(failed.kind, NoteBlockKind::Text);
        assert_eq!(failed.text, url);

        // 迟到占位保存 → 保住 URL，不回到“下载中…”
        let mut stale = blocks;
        for block in &mut stale {
            if block.id == part_ids[0] {
                block.text = PENDING_IMAGE_TEXT.to_string();
            }
        }
        let saved = st
            .set_note_blocks(&dir, item.id, &stale)
            .expect("迟到占位保存必须成功");
        assert_eq!(
            saved
                .iter()
                .find(|b| b.id == part_ids[0])
                .expect("块仍在")
                .text,
            url
        );
    }

    #[test]
    fn complete_pending_image_skips_after_user_edit() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "")])
            .expect("写块必须成功");
        let url = "https://example.com/c.png".to_string();
        let parts = vec![NotePastePart::PendingImage { url: url.clone() }];
        let (_, part_ids) = st
            .insert_note_parts(&dir, item.id, base[0].id, "", "", &parts, "261022000003")
            .expect("占位插入必须成功");
        let mut edited = st.note_blocks(item.id).expect("读块");
        for block in &mut edited {
            if block.id == part_ids[0] {
                block.text = "用户改过".to_string();
            }
        }
        st.set_note_blocks(&dir, item.id, &edited)
            .expect("编辑保存必须成功");
        let result = st
            .complete_pending_note_image(
                &dir,
                item.id,
                part_ids[0],
                &url,
                &png_bytes(),
                Some("pasted.png"),
                None,
                "261022000003",
                None,
                None,
            )
            .expect("后台任务不得报错");
        assert!(result.is_none(), "用户已改过 → 不覆盖");
    }

    #[test]
    fn startup_degrade_turns_pending_placeholder_into_url() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "")])
            .expect("写块必须成功");
        let url = "https://example.com/d.png".to_string();
        let parts = vec![NotePastePart::PendingImage { url: url.clone() }];
        let (_, part_ids) = st
            .insert_note_parts(&dir, item.id, base[0].id, "", "", &parts, "261022000004")
            .expect("占位插入必须成功");
        let count = st.degrade_pending_note_images().expect("启动清扫必须成功");
        assert_eq!(count, 1);
        let blocks = st.note_blocks(item.id).expect("读块");
        let degraded = blocks.iter().find(|b| b.id == part_ids[0]).expect("块仍在");
        assert_eq!(degraded.text, url);
        let source: Option<String> = st
            .conn
            .query_row(
                "SELECT source_url FROM blocks WHERE id = ?1",
                [part_ids[0]],
                |row| row.get(0),
            )
            .expect("查 source_url");
        assert!(source.is_none(), "降级后清空 source_url");
    }

    #[test]
    fn legacy_image_placeholders_normalize_before_degrade() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "a"), nb_text(0, "b")])
            .expect("写块必须成功");
        let url = "https://example.com/legacy.png";
        st.conn
            .execute(
                "UPDATE blocks SET text = ?2, source_url = ?3 WHERE id = ?1",
                rusqlite::params![base[0].id, LEGACY_PENDING_IMAGE_TEXT, url],
            )
            .expect("更新旧占位必须成功");
        st.conn
            .execute(
                "UPDATE blocks SET text = ?2, source_url = NULL WHERE id = ?1",
                rusqlite::params![base[1].id, LEGACY_DEGRADED_IMAGE_TEXT],
            )
            .expect("更新旧失败占位必须成功");
        let (pending, degraded) = st
            .normalize_legacy_image_placeholders()
            .expect("归一必须成功");
        assert_eq!((pending, degraded), (1, 1));
        let blocks = st.note_blocks(item.id).expect("读块");
        assert_eq!(
            blocks.iter().find(|b| b.id == base[0].id).unwrap().text,
            PENDING_IMAGE_TEXT
        );
        assert_eq!(
            blocks.iter().find(|b| b.id == base[1].id).unwrap().text,
            DEGRADED_IMAGE_TEXT
        );
        st.degrade_pending_images().expect("启动降级必须成功");
        let blocks = st.note_blocks(item.id).expect("读块");
        assert_eq!(
            blocks.iter().find(|b| b.id == base[0].id).unwrap().text,
            url
        );
        assert_eq!(
            blocks.iter().find(|b| b.id == base[1].id).unwrap().text,
            DEGRADED_IMAGE_TEXT
        );
    }

    #[test]
    fn preview_cache_reuses_decode_until_file_changes() {
        let dir = temp_images_dir();
        let path = dir.join("preview.png");
        let valid = valid_preview_png();
        std::fs::write(&path, &valid).expect("预览写入必须成功");
        PREVIEW_DECODE_CALLS.with(|calls| calls.set(0));

        assert!(preview_is_usable(&path));
        assert!(preview_is_usable(&path), "同 stamp 第二次必须命中缓存");
        assert_eq!(PREVIEW_DECODE_CALLS.with(|calls| calls.get()), 1);

        std::fs::write(&path, b"not-a-png").expect("坏预览写入必须成功");
        assert!(!preview_is_usable(&path));
        assert_eq!(PREVIEW_DECODE_CALLS.with(|calls| calls.get()), 2);

        std::fs::write(&path, valid).expect("修复预览写入必须成功");
        assert!(preview_is_usable(&path));
        assert_eq!(PREVIEW_DECODE_CALLS.with(|calls| calls.get()), 3);
    }

    /// 预览缓存测试用的真实可解码 PNG（`png_bytes()` 只是存储层任意字节夹具）。
    fn valid_preview_png() -> Vec<u8> {
        let image = image::RgbaImage::new(1, 1);
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .expect("测试 PNG 编码必须成功");
        out
    }

    #[test]
    fn blocks_image_hash_index_exists() {
        let st = storage();
        let count: i64 = st
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_blocks_image_hash'",
                [],
                |row| row.get(0),
            )
            .expect("查索引必须成功");
        assert_eq!(count, 1, "blocks.image_hash 必须有索引");
    }

    #[test]
    fn pending_source_survives_image_paste_in_placeholder() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "")])
            .expect("写块必须成功");
        let url = "https://example.com/keep-before.png".to_string();
        let parts = vec![NotePastePart::PendingImage { url: url.clone() }];
        let (_, ids) = st
            .insert_note_parts(&dir, item.id, base[0].id, "", "", &parts, "261025000010")
            .expect("占位插入必须成功");
        let placeholder_id = ids[0];

        st.add_note_image_block(
            &dir,
            item.id,
            placeholder_id,
            PENDING_IMAGE_TEXT,
            "",
            &png_bytes(),
            None,
            "261025000011",
        )
        .expect("占位中插图必须成功");

        let source: Option<String> = st
            .conn
            .query_row(
                "SELECT source_url FROM blocks WHERE id = ?1",
                [placeholder_id],
                |row| row.get(0),
            )
            .expect("查 source_url");
        assert_eq!(source.as_deref(), Some(url.as_str()));
        assert!(st
            .pending_note_image_matches(item.id, placeholder_id, &url)
            .expect("匹配查询必须成功"));
    }

    #[test]
    fn pending_source_survives_image_paste_at_start() {
        // FIX020.1：在占位起点粘贴图片，原 pending 行必须原样保留。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "")])
            .expect("写块必须成功");
        let url = "https://example.com/start.png".to_string();
        let parts = vec![NotePastePart::PendingImage { url: url.clone() }];
        let (_, ids) = st
            .insert_note_parts(&dir, item.id, base[0].id, "", "", &parts, "261025000020")
            .expect("占位插入必须成功");
        let placeholder_id = ids[0];

        st.add_note_image_block(
            &dir,
            item.id,
            placeholder_id,
            "",
            PENDING_IMAGE_TEXT,
            &png_bytes(),
            None,
            "261025000021",
        )
        .expect("起点插图必须成功");

        let source: Option<String> = st
            .conn
            .query_row(
                "SELECT source_url FROM blocks WHERE id = ?1",
                [placeholder_id],
                |row| row.get(0),
            )
            .expect("查 source_url");
        assert_eq!(source.as_deref(), Some(url.as_str()));
        assert!(st
            .pending_note_image_matches(item.id, placeholder_id, &url)
            .expect("匹配查询必须成功"));
        let blocks = st.note_blocks(item.id).expect("读块必须成功");
        assert!(blocks.iter().any(|b| b.id == placeholder_id
            && b.kind == NoteBlockKind::Text
            && b.text == PENDING_IMAGE_TEXT));
    }

    #[test]
    fn pending_source_survives_image_paste_at_middle() {
        // FIX020.1：在占位中间粘贴图片，原 pending 行必须原样保留。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "")])
            .expect("写块必须成功");
        let url = "https://example.com/middle-image.png".to_string();
        let parts = vec![NotePastePart::PendingImage { url: url.clone() }];
        let (_, ids) = st
            .insert_note_parts(&dir, item.id, base[0].id, "", "", &parts, "261025000024")
            .expect("占位插入必须成功");
        let placeholder_id = ids[0];

        st.add_note_image_block(
            &dir,
            item.id,
            placeholder_id,
            "🖼",
            " 下载中…",
            &png_bytes(),
            None,
            "261025000025",
        )
        .expect("中间插图必须成功");

        let source: Option<String> = st
            .conn
            .query_row(
                "SELECT source_url FROM blocks WHERE id = ?1",
                [placeholder_id],
                |row| row.get(0),
            )
            .expect("查 source_url");
        assert_eq!(source.as_deref(), Some(url.as_str()));
        assert!(st
            .pending_note_image_matches(item.id, placeholder_id, &url)
            .expect("匹配查询必须成功"));
    }

    #[test]
    fn pending_source_survives_text_paste_at_middle() {
        // FIX020.1：在占位中间粘贴文本（多段路径），原 pending 行不得被改写。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "")])
            .expect("写块必须成功");
        let url = "https://example.com/middle.png".to_string();
        let parts = vec![NotePastePart::PendingImage { url: url.clone() }];
        let (_, ids) = st
            .insert_note_parts(&dir, item.id, base[0].id, "", "", &parts, "261025000022")
            .expect("占位插入必须成功");
        let placeholder_id = ids[0];

        st.insert_note_parts(
            &dir,
            item.id,
            placeholder_id,
            "🖼",
            " 下载中…",
            &[NotePastePart::Text("中间插入".to_string())],
            "261025000023",
        )
        .expect("中间文本粘贴必须成功");

        let source: Option<String> = st
            .conn
            .query_row(
                "SELECT source_url FROM blocks WHERE id = ?1",
                [placeholder_id],
                |row| row.get(0),
            )
            .expect("查 source_url");
        assert_eq!(source.as_deref(), Some(url.as_str()));
        assert!(st
            .pending_note_image_matches(item.id, placeholder_id, &url)
            .expect("匹配查询必须成功"));
    }

    #[test]
    fn pending_text_soft_delete_can_be_restored_with_source() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "")])
            .expect("写块必须成功");
        let url = "https://example.com/undo.png".to_string();
        let parts = vec![NotePastePart::PendingImage { url: url.clone() }];
        let (_, ids) = st
            .insert_note_parts(&dir, item.id, base[0].id, "", "", &parts, "261025000012")
            .expect("占位插入必须成功");
        let placeholder_id = ids[0];
        let blocks = st.note_blocks(item.id).expect("读块");
        let placeholder = blocks
            .iter()
            .find(|block| block.id == placeholder_id)
            .expect("占位块必须存在")
            .clone();

        let without = blocks
            .into_iter()
            .filter(|block| block.id != placeholder_id)
            .collect::<Vec<_>>();
        st.set_note_blocks(&dir, item.id, &without)
            .expect("删除占位必须成功");
        assert!(
            !st.note_blocks(item.id)
                .expect("读块")
                .iter()
                .any(|block| block.id == placeholder_id),
            "删除后占位不可见"
        );

        let mut restored = without;
        restored.push(placeholder);
        st.set_note_blocks(&dir, item.id, &restored)
            .expect("撤销占位必须成功");
        let source: Option<String> = st
            .conn
            .query_row(
                "SELECT source_url FROM blocks WHERE id = ?1",
                [placeholder_id],
                |row| row.get(0),
            )
            .expect("查 source_url");
        assert_eq!(source.as_deref(), Some(url.as_str()));
        assert!(st
            .pending_note_image_matches(item.id, placeholder_id, &url)
            .expect("撤销后仍可匹配"));
    }

    #[test]
    fn startup_degrade_handles_pending_without_source() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "")])
            .expect("写块必须成功");
        let parts = vec![NotePastePart::PendingImage {
            url: "https://example.com/orphan.png".to_string(),
        }];
        let (_, ids) = st
            .insert_note_parts(&dir, item.id, base[0].id, "", "", &parts, "261025000013")
            .expect("占位插入必须成功");
        st.conn
            .execute(
                "UPDATE blocks SET source_url = NULL WHERE id = ?1",
                [ids[0]],
            )
            .expect("制造无 source 占位");

        let count = st.degrade_pending_note_images().expect("启动清扫必须成功");
        assert_eq!(count, 1);
        let block = st
            .note_blocks(item.id)
            .expect("读块")
            .into_iter()
            .find(|block| block.id == ids[0])
            .expect("占位块仍在");
        assert_eq!(block.text, DEGRADED_IMAGE_TEXT);
    }

    #[test]
    fn reopening_db_degrades_pending_placeholder() {
        let root = std::env::temp_dir().join(format!(
            "capsule-todo-reopen-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let db = root.join("todo.db");
        let images = root.join("images");
        let url = "https://example.com/e.png".to_string();
        let part_id;
        {
            let st = Storage::open(&db).expect("首次打开必须成功");
            std::fs::create_dir_all(&images).expect("图片目录");
            let item = st.add("任务").expect("写入必须成功");
            let base = st
                .set_note_blocks(&images, item.id, &[nb_text(0, "")])
                .expect("写块必须成功");
            let parts = vec![NotePastePart::PendingImage { url: url.clone() }];
            let (_, ids) = st
                .insert_note_parts(&images, item.id, base[0].id, "", "", &parts, "261022000005")
                .expect("占位插入必须成功");
            part_id = ids[0];
        }
        let st = Storage::open(&db).expect("重开必须成功");
        let item_id = st.list().expect("清单可读")[0].id;
        let blocks = st.note_blocks(item_id).expect("块可读");
        let degraded = blocks.iter().find(|b| b.id == part_id).expect("占位块仍在");
        assert_eq!(degraded.text, url, "启动清扫要把下载中占位换成 URL");
        assert_eq!(degraded.kind, NoteBlockKind::Text);
        // FIX017.14：Windows 下连接还开着时目录删不掉；先关库再清临时根。
        drop(st);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn storage_keeps_image_last_untouched() {
        // PATCH002.56 口径改定（2026-10-19）：末块不变量**由前端在保存点唯一负责** ——
        // storage 两条路径都**不自行补块**（否则"补 → 下次保存被差分删"会来回抖动）
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "A")])
            .expect("写块必须成功");
        let with_img = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "A",
                "",
                &png_bytes(),
                None,
                "261019000000",
            )
            .expect("插图必须成功");
        let img_id = with_img
            .iter()
            .find(|b| b.kind == NoteBlockKind::Image)
            .expect("必有图块")
            .id;
        // 保存"末块是图"的块集 → 原样保留（不补）
        let saved = st
            .set_note_blocks(&dir, item.id, &[nb_text(base[0].id, "A"), nb_image(img_id)])
            .expect("保存必须成功");
        assert_eq!(saved.len(), 2, "storage 不自行补块");
        assert_eq!(
            saved.last().expect("非空").kind,
            NoteBlockKind::Image,
            "末块仍是图块"
        );
        // 重排同款：把图排到最后 → 同样不补
        st.reorder_note_blocks(item.id, &[base[0].id, img_id])
            .expect("重排必须成功");
        let after = st.note_blocks(item.id).expect("读块必须成功");
        assert_eq!(after.len(), 2, "重排后同样不补");
        assert_eq!(
            after.last().expect("非空").kind,
            NoteBlockKind::Image,
            "末块仍是图块"
        );
    }

    #[test]
    fn paste_parts_into_missing_block_fails_before_writing_files() {
        // PATCH002.46：目标块不存在（空笔记的幻影块 id=0 / 跨条目陈旧 id）→ 可读 NotFound，
        // 且**一个字节都不落盘**——此前"先落盘、后查块"会留下孤儿夹（PATCH002.41 的主因）
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let err = st
            .insert_note_parts(
                &dir,
                item.id,
                0,
                "",
                "",
                &[NotePastePart::Image {
                    bytes: png_bytes(),
                    orig_name: None,
                }],
                "261018000000",
            )
            .expect_err("目标块不存在必须报错");
        assert!(
            matches!(err, StorageError::NotFound(0)),
            "应报可读 NotFound（此前只有 QueryReturnedNoRows）"
        );
        assert_eq!(note_folder_count(&dir), 0, "校验在落盘之前 → 不该建文件夹");
    }

    #[test]
    fn insert_image_transaction_begin_failure_cleans_folder() {
        // FIX014.51：落盘后 BEGIN 失败也必须补偿清扫，不能把 note_* 夹留到下次启动。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "文字")])
            .expect("写块必须成功");
        st.conn.execute_batch("BEGIN").expect("测试前置事务");
        let err = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "文字",
                "",
                &png_bytes(),
                None,
                "261018020202",
            )
            .expect_err("嵌套 BEGIN 必须失败");
        assert!(matches!(err, StorageError::Sqlite(_)));
        st.conn.execute_batch("ROLLBACK").expect("清理前置事务");
        assert_eq!(note_folder_count(&dir), 0, "失败路径不得留下图片夹");
    }

    #[test]
    fn insert_image_into_missing_block_fails_before_writing_files() {
        // PATCH002.46：单图插入同款——先校验后落盘
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let err = st
            .add_note_image_block(&dir, item.id, 0, "", "", &png_bytes(), None, "261018000000")
            .expect_err("目标块不存在必须报错");
        assert!(matches!(err, StorageError::NotFound(0)));
        assert_eq!(note_folder_count(&dir), 0, "不该建文件夹");
    }

    #[test]
    fn note_image_released_only_at_zero_reference() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "文字")])
            .expect("写块必须成功");
        let first = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "文",
                "字",
                &png_bytes(),
                None,
                "261018000000",
            )
            .expect("插图必须成功");
        let first_img_id = first[1].id;
        let rel = first[1].image_file.clone().expect("有文件");
        let folder = dir.join(rel.rsplit_once('/').expect("含子目录").0);
        assert!(folder.is_dir(), "落盘文件夹在");
        // 第二个引用（同文件）
        let two = st
            .add_note_image_block(
                &dir,
                item.id,
                first[2].id,
                "",
                "",
                &png_bytes(),
                None,
                "261018000000",
            )
            .expect("再插必须成功");
        assert_eq!(
            two.iter()
                .filter(|b| b.kind == NoteBlockKind::Image)
                .count(),
            2
        );
        // 删一个图块（软删除）：文件仍在（还有引用）
        let remaining = st
            .note_blocks(item.id)
            .expect("读块必须成功")
            .into_iter()
            .filter(|b| b.id != first_img_id)
            .collect::<Vec<_>>();
        st.set_note_blocks(&dir, item.id, &remaining)
            .expect("软删除图块必须成功");
        assert!(folder.is_dir(), "仍有引用 → 文件保留");
        // 删最后一个并关板收口：文件夹消失
        let text_only = st
            .note_blocks(item.id)
            .expect("读块必须成功")
            .into_iter()
            .filter(|b| b.kind == NoteBlockKind::Text)
            .collect::<Vec<_>>();
        st.set_note_blocks(&dir, item.id, &text_only)
            .expect("删最后图块必须成功");
        st.purge_deleted_note_blocks(&dir, Some(item.id))
            .expect("软删除收口必须成功");
        assert!(!folder.is_dir(), "引用归零 → 文件夹删除");
    }

    #[test]
    fn remove_and_collect_note_folders_does_not_delete_before_release() {
        // FIX016.1：删除只收集文件夹；释放由调用方在复核当前引用后精确执行。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "文字")])
            .expect("写块必须成功");
        let with_img = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "",
                "",
                &png_bytes(),
                None,
                "261018000000",
            )
            .expect("插图必须成功");
        let rel = with_img
            .iter()
            .find(|b| b.kind == NoteBlockKind::Image)
            .expect("应有图块")
            .image_file
            .clone()
            .expect("有文件");
        let folder_name = rel.rsplit_once('/').expect("含子目录").0.to_string();
        let folder = dir.join(&folder_name);
        assert!(folder.is_dir(), "落盘文件夹在");

        let folders = st
            .remove_and_collect_note_folders(item.id)
            .expect("删除并收集必须成功");
        assert_eq!(folders, vec![folder_name.clone()]);
        assert!(folder.is_dir(), "收集阶段不得提前删文件");

        // 收集之后新建的 note_* 目录不在本次列表，释放旧目录不得触碰它。
        let later = dir.join("note_261018_999");
        std::fs::create_dir_all(&later).expect("后建目录必须可建");
        st.release_note_folder_if_unreferenced(&dir, &folder_name)
            .expect("释放必须成功");
        assert!(!folder.is_dir(), "引用归零后精确文件夹消失");
        assert!(later.is_dir(), "后建目录不得被本次释放删除");
    }

    #[test]
    fn remove_todo_sweeps_orphan_note_images() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "文字")])
            .expect("写块必须成功");
        let with_img = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "",
                "",
                &png_bytes(),
                None,
                "261018000000",
            )
            .expect("插图必须成功");
        let rel = with_img
            .iter()
            .find(|b| b.kind == NoteBlockKind::Image)
            .expect("应有图块")
            .image_file
            .clone()
            .expect("有文件");
        let folder = dir.join(rel.rsplit_once('/').expect("含子目录").0);
        st.remove(item.id).expect("删条目必须成功");
        assert_eq!(st.sweep_orphan_note_images(&dir).expect("清扫必须成功"), 1);
        assert!(!folder.is_dir(), "删条目后图片文件夹消失");
    }

    #[test]
    fn purge_expired_collects_note_folders_without_sweep() {
        // FIX016.5：归档回收只收集文件夹；释放由调用方锁外复核执行。
        let (st, clock) = stepped_storage();
        let dir = temp_images_dir();
        let t0 = clock.load(Ordering::SeqCst);
        let item = st.add("老条目").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "文字")])
            .expect("写块必须成功");
        let with_img = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "",
                "",
                &png_bytes(),
                None,
                "261018000000",
            )
            .expect("插图必须成功");
        let rel = with_img
            .iter()
            .find(|b| b.kind == NoteBlockKind::Image)
            .expect("应有图块")
            .image_file
            .clone()
            .expect("有文件");
        let folder_name = rel.rsplit_once('/').expect("含子目录").0.to_string();
        let folder = dir.join(&folder_name);
        st.toggle(item.id).expect("勾选必须成功");
        clock.store(t0 + crate::todo::ARCHIVE_RETENTION_MS + 1, Ordering::SeqCst);
        let cutoff = clock.load(Ordering::SeqCst) - crate::todo::ARCHIVE_RETENTION_MS;

        let (purged, folders) = st
            .purge_expired_done_and_collect_image_folders(cutoff)
            .expect("回收必须成功");
        assert_eq!(purged, 1);
        assert_eq!(folders, vec![folder_name.clone()]);
        assert!(folder.is_dir(), "收集阶段不得提前删文件");

        st.release_note_folder_if_unreferenced(&dir, &folder_name)
            .expect("释放必须成功");
        assert!(!folder.is_dir(), "引用归零后文件夹消失");
    }

    #[test]
    fn release_note_folders_batch_keeps_referenced_and_removes_orphans() {
        // FIX017.5：批量入口一次引用查询；有引用保留，无引用才删。
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let keep = dir.join("note_261024_keep");
        let orphan = dir.join("note_261024_orphan");
        std::fs::create_dir_all(&keep).expect("建保留夹");
        std::fs::create_dir_all(&orphan).expect("建孤儿夹");
        std::fs::write(keep.join("1.png"), b"x").expect("写保留图");
        std::fs::write(orphan.join("1.png"), b"x").expect("写孤儿图");
        st.conn
            .execute(
                "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text, image_file)
                 VALUES ('note', ?1, 0, 'image', '', 'note_261024_keep/1.png')",
                rusqlite::params![item.id],
            )
            .expect("插引用块");

        st.release_note_folders_if_unreferenced(
            &dir,
            &[
                "note_261024_keep".to_string(),
                "note_261024_orphan".to_string(),
            ],
        )
        .expect("批量释放必须成功");
        assert!(keep.is_dir(), "有引用必须保留");
        assert!(!orphan.is_dir(), "无引用必须删除");
    }

    #[test]
    fn purge_expired_sweeps_note_images() {
        let (st, clock) = stepped_storage();
        let dir = temp_images_dir();
        let t0 = clock.load(Ordering::SeqCst);
        let item = st.add("老条目").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "文字")])
            .expect("写块必须成功");
        let with_img = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "",
                "",
                &png_bytes(),
                None,
                "261018000000",
            )
            .expect("插图必须成功");
        let rel = with_img
            .iter()
            .find(|b| b.kind == NoteBlockKind::Image)
            .expect("应有图块")
            .image_file
            .clone()
            .expect("有文件");
        let folder = dir.join(rel.rsplit_once('/').expect("含子目录").0);
        st.toggle(item.id).expect("勾选必须成功");
        clock.store(t0 + crate::todo::ARCHIVE_RETENTION_MS + 1, Ordering::SeqCst);
        let cutoff = clock.load(Ordering::SeqCst) - crate::todo::ARCHIVE_RETENTION_MS;
        assert_eq!(st.purge_expired_done(cutoff).expect("回收必须成功"), 1);
        assert_eq!(st.sweep_orphan_note_images(&dir).expect("清扫必须成功"), 1);
        assert!(!folder.is_dir(), "归档回收后图片文件夹消失");
    }

    #[test]
    fn reorder_note_blocks_roundtrip_and_mismatch() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let saved = st
            .set_note_blocks(
                &dir,
                item.id,
                &[nb_text(0, "甲"), nb_text(0, "乙"), nb_text(0, "丙")],
            )
            .expect("写块必须成功");
        let ids: Vec<i64> = saved.iter().map(|b| b.id).collect();
        st.reorder_note_blocks(item.id, &[ids[2], ids[0], ids[1]])
            .expect("重排必须成功");
        let texts: Vec<String> = st
            .note_blocks(item.id)
            .expect("读块必须成功")
            .into_iter()
            .map(|b| b.text)
            .collect();
        assert_eq!(texts, vec!["丙", "甲", "乙"]);
        assert!(
            st.reorder_note_blocks(item.id, &[ids[0]]).is_err(),
            "部分集拒绝"
        );
        assert!(
            st.reorder_note_blocks(item.id, &[ids[0], ids[1], 999])
                .is_err(),
            "幽灵 id 拒绝"
        );
    }

    #[test]
    fn note_preview_generated_for_large_image() {
        // 预览阈值与气泡一致（宽 > 2000px 或 > 2MB）：2100×10 PNG → 生成 preview.png
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "文字")])
            .expect("写块必须成功");
        let big = {
            let img = image::RgbaImage::new(2100, 10);
            let mut out = Vec::new();
            image::DynamicImage::ImageRgba8(img)
                .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
                .expect("夹具编码必须成功");
            out
        };
        let after = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "",
                "",
                &big,
                None,
                "261018000000",
            )
            .expect("插图必须成功");
        let rel = after
            .iter()
            .find(|b| b.kind == NoteBlockKind::Image)
            .expect("应有图块")
            .image_file
            .clone()
            .expect("有文件");
        let folder = dir.join(rel.rsplit_once('/').expect("含子目录").0);
        assert!(folder.join("preview.png").is_file(), "大图生成预览");
    }

    #[test]
    fn sweep_ignores_bubble_folders() {
        // 域隔离红线：清扫只认 note_ 前缀，气泡 bubble_* 文件夹一行不碰
        let st = storage();
        let dir = temp_images_dir();
        let bubble_dir = dir.join("bubble_261018000000_1");
        std::fs::create_dir_all(&bubble_dir).expect("造气泡夹必须成功");
        assert_eq!(st.sweep_orphan_note_images(&dir).expect("清扫必须成功"), 0);
        assert!(bubble_dir.is_dir(), "气泡文件夹不受详情清扫影响");
    }

    // ===== PATCH002 贴图建块规则与迁移归一化（TDD） =====

    #[test]
    fn paste_into_blank_block_replaces_it_and_tails_when_last() {
        // 空块贴图 → 图顶替；图成最后一块 → 末尾补一个空文本块
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "")])
            .expect("写块必须成功");
        let after = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "",
                "",
                &png_bytes(),
                None,
                "261018000000",
            )
            .expect("插图必须成功");
        assert_eq!(after.len(), 2, "空块被图顶替 + 末尾补一个空块");
        assert_eq!(after[0].kind, NoteBlockKind::Image);
        assert_eq!(after[1].kind, NoteBlockKind::Text);
        assert_eq!(after[1].text, "");
    }

    #[test]
    fn paste_at_first_char_leaves_no_leading_block() {
        // 现象②：首字前贴图 → [图][原文]，不留前导空块
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "原文")])
            .expect("写块必须成功");
        let after = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "",
                "原文",
                &png_bytes(),
                None,
                "261018000000",
            )
            .expect("插图必须成功");
        assert_eq!(after.len(), 2, "不留前导空块");
        assert_eq!(after[0].kind, NoteBlockKind::Image);
        assert_eq!(after[1].kind, NoteBlockKind::Text);
        assert_eq!(after[1].text, "原文");
    }

    #[test]
    fn paste_at_end_of_middle_block_leaves_no_trailing_block() {
        // 现象③：上块末字贴图、下面还有块 → [上文][图][下文]，不留尾随空块
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "上文"), nb_text(0, "下文")])
            .expect("写块必须成功");
        let after = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "上文",
                "",
                &png_bytes(),
                None,
                "261018000000",
            )
            .expect("插图必须成功");
        let kinds: Vec<NoteBlockKind> = after.iter().map(|b| b.kind).collect();
        assert_eq!(
            kinds,
            vec![
                NoteBlockKind::Text,
                NoteBlockKind::Image,
                NoteBlockKind::Text
            ],
            "不留尾随空块"
        );
        assert_eq!(after[0].text, "上文");
        assert_eq!(after[2].text, "下文");
    }

    #[test]
    fn paste_at_very_end_tails_blank_block() {
        // 图成整条最后一块 → 末尾补一个空文本块（否则图后无法输入）
        let st = storage();
        let dir = temp_images_dir();
        let item = st.add("任务").expect("写入必须成功");
        let base = st
            .set_note_blocks(&dir, item.id, &[nb_text(0, "原文")])
            .expect("写块必须成功");
        let after = st
            .add_note_image_block(
                &dir,
                item.id,
                base[0].id,
                "原文",
                "",
                &png_bytes(),
                None,
                "261018000000",
            )
            .expect("插图必须成功");
        assert_eq!(after.len(), 3, "[原文][图][空块]");
        assert_eq!(after[1].kind, NoteBlockKind::Image);
        assert_eq!(after[2].kind, NoteBlockKind::Text);
        assert_eq!(after[2].text, "");
    }

    #[test]
    fn migration_normalizes_blank_lines() {
        // 迁移归一化：存量「前导空行 + 连续空行」→ 只留正文块
        let st = pl010_storage_with_notes();
        st.init().expect("迁移必须成功");
        let items = st.list().expect("读取必须成功");
        let id = items
            .iter()
            .find(|i| i.text == "空行归一")
            .map(|i| i.id)
            .expect("存量行必须在");
        let blocks = st.note_blocks(id).expect("读块必须成功");
        assert_eq!(blocks.len(), 1, "前导/连续空行被归一化");
        assert_eq!(blocks[0].text, "正文");
    }

    // ===== PL028 三域块模型（跨域隔离 / 删除 / 清扫 / pending owner） =====

    #[test]
    fn blocks_are_isolated_across_owners() {
        let st = storage();
        let dir = temp_images_dir();
        let note = st.add("任务").expect("写入必须成功");
        let bubble = st.add_bubble("气泡").expect("写入必须成功").added_item();
        st.set_blocks(BlockOwner::Note, &dir, note.id, &[nb_text(0, "note")])
            .expect("note 写块");
        st.set_blocks(BlockOwner::Bubble, &dir, bubble.id, &[nb_text(0, "bubble")])
            .expect("bubble 写块");
        st.set_blocks(
            BlockOwner::Board,
            &dir,
            BOARD_OWNER_ID,
            &[nb_text(0, "board")],
        )
        .expect("board 写块");
        assert_eq!(st.blocks(BlockOwner::Note, note.id).expect("note").len(), 1);
        assert_eq!(
            st.blocks(BlockOwner::Bubble, bubble.id)
                .expect("bubble")
                .len(),
            1
        );
        assert_eq!(
            st.blocks(BlockOwner::Board, BOARD_OWNER_ID)
                .expect("board")
                .len(),
            1
        );
        // 改 note 不影响 bubble / board
        st.set_blocks(BlockOwner::Note, &dir, note.id, &[nb_text(0, "note2")])
            .expect("note 改写");
        assert_eq!(
            st.blocks(BlockOwner::Bubble, bubble.id).expect("bubble")[0].text,
            "bubble"
        );
        assert_eq!(
            st.blocks(BlockOwner::Board, BOARD_OWNER_ID).expect("board")[0].text,
            "board"
        );
        // 跨域 id 重排拒绝
        let bubble_block = st.blocks(BlockOwner::Bubble, bubble.id).expect("读")[0].id;
        assert!(matches!(
            st.reorder_blocks(BlockOwner::Note, note.id, &[bubble_block]),
            Err(StorageError::ReorderMismatch(_))
        ));
        // 跨域 id 保存拒绝（不得把别域文本静默复制过来）
        assert!(matches!(
            st.set_blocks(
                BlockOwner::Note,
                &dir,
                note.id,
                &[nb_text(bubble_block, "偷")]
            ),
            Err(StorageError::ReorderMismatch(_))
        ));
    }

    #[test]
    fn bubble_remove_and_clear_delete_blocks_and_images() {
        let st = storage();
        let dir = temp_images_dir();
        let first = st
            .add_image_bubble(&dir, "", &png_bytes(), Some("a.png"), "261028000001")
            .expect("图片气泡")
            .added_item();
        let folder = {
            let images = st.bubble_image_blocks(first.id).expect("读图块");
            dir.join(images[0].1.rsplit_once('/').expect("含子目录").0)
        };
        assert!(folder.is_dir());
        let folders = st.remove_bubble(first.id).expect("删除必须成功");
        assert!(!folders.is_empty());
        st.release_image_folders_if_unreferenced(BlockOwner::Bubble, &dir, &folders)
            .expect("释放必须成功");
        assert!(!folder.is_dir(), "删气泡后图片夹释放");
        assert!(st.bubble_blocks(first.id).expect("读块").is_empty());

        // 清空：两条图气泡 + 两个文件夹一起删
        let a = st
            .add_image_bubble(&dir, "", &png_bytes(), Some("a.png"), "261028000002")
            .expect("图片气泡")
            .added_item();
        let b = st
            .add_image_bubble(
                &dir,
                "",
                &{
                    let mut bytes = png_bytes();
                    bytes.push(1);
                    bytes
                },
                Some("b.png"),
                "261028000003",
            )
            .expect("图片气泡")
            .added_item();
        let folders_a = st.bubble_image_blocks(a.id).expect("读")[0].1.clone();
        let folders_b = st.bubble_image_blocks(b.id).expect("读")[0].1.clone();
        let (removed, folders) = st.clear_bubbles().expect("清空必须成功");
        assert_eq!(removed, 2);
        st.release_image_folders_if_unreferenced(BlockOwner::Bubble, &dir, &folders)
            .expect("释放必须成功");
        assert!(!dir
            .join(folders_a.rsplit_once('/').expect("含子目录").0)
            .is_dir());
        assert!(!dir
            .join(folders_b.rsplit_once('/').expect("含子目录").0)
            .is_dir());
        assert!(st
            .blocks(BlockOwner::Bubble, a.id)
            .expect("读块")
            .is_empty());
    }

    #[test]
    fn sweep_orphan_blocks_removes_missing_owners() {
        let st = storage();
        let dir = temp_images_dir();
        let note = st.add("在").expect("写入必须成功");
        let bubble = st.add_bubble("在").expect("写入必须成功").added_item();
        st.set_blocks(BlockOwner::Note, &dir, note.id, &[nb_text(0, "n")])
            .expect("note");
        st.set_blocks(BlockOwner::Bubble, &dir, bubble.id, &[nb_text(0, "b")])
            .expect("bubble");
        st.set_blocks(BlockOwner::Board, &dir, BOARD_OWNER_ID, &[nb_text(0, "d")])
            .expect("board");
        for (owner, owner_id) in [
            (BlockOwner::Note, 999i64),
            (BlockOwner::Bubble, 999),
            (BlockOwner::Board, 2),
        ] {
            st.conn
                .execute(
                    "INSERT INTO blocks(owner_kind, owner_id, sort_order, kind, text)
                     VALUES (?1, ?2, 0, 'text', '孤儿')",
                    rusqlite::params![owner.as_str(), owner_id],
                )
                .expect("插孤儿");
        }
        assert_eq!(st.sweep_orphan_blocks().expect("清扫必须成功"), 3);
        assert_eq!(st.blocks(BlockOwner::Note, 999).expect("读").len(), 0);
        assert_eq!(st.blocks(BlockOwner::Bubble, 999).expect("读").len(), 0);
        assert_eq!(st.blocks(BlockOwner::Board, 2).expect("读").len(), 0);
        assert_eq!(st.blocks(BlockOwner::Note, note.id).expect("在").len(), 1);
        assert_eq!(
            st.blocks(BlockOwner::Bubble, bubble.id).expect("在").len(),
            1
        );
        assert_eq!(
            st.blocks(BlockOwner::Board, BOARD_OWNER_ID)
                .expect("在")
                .len(),
            1
        );
    }

    #[test]
    fn bubble_owner_orphan_blocks_and_images_swept_on_startup() {
        let st = storage();
        let dir = temp_images_dir();
        let item = st
            .add_image_bubble(&dir, "", &png_bytes(), Some("orphan.png"), "261028000010")
            .expect("图片气泡")
            .added_item();
        let rel = st.bubble_image_blocks(item.id).expect("读图块")[0]
            .1
            .clone();
        let folder = dir.join(rel.rsplit_once('/').expect("含子目录").0);
        assert!(folder.is_dir());
        // 模拟壳被外部删除（崩溃/旧路径）：块与图片成为 owner 孤儿
        st.conn
            .execute("DELETE FROM bubbles WHERE id = ?1", [item.id])
            .expect("删壳");
        assert!(st.sweep_orphan_blocks().expect("清扫块") >= 1);
        st.sweep_orphan_images(BlockOwner::Bubble, &dir)
            .expect("清扫图");
        assert!(!folder.is_dir(), "owner 孤儿图片夹必须清理");
    }

    #[test]
    fn bubble_pending_image_is_owner_scoped_and_signature_deduped() {
        let st = storage();
        let dir = temp_images_dir();
        let url = "https://example.com/pending.png".to_string();
        let specs = [
            NewBlockSpec {
                kind: BlockKind::Text,
                text: PENDING_IMAGE_TEXT.to_string(),
                image_hash: None,
                image_file: None,
                image_origin: None,
                source_url: Some(url.clone()),
            },
            NewBlockSpec::text("尾"),
        ];
        let item = st
            .add_bubble_with_blocks(&specs)
            .expect("写入必须成功")
            .added_item();
        assert!(
            matches!(
                st.add_bubble_with_blocks(&specs).expect("去重判定"),
                BubbleAddOutcome::Duplicate
            ),
            "整条签名重复必须拒收"
        );
        let blocks = st.bubble_blocks(item.id).expect("读块");
        let pending_id = blocks[0].id;
        assert!(st
            .pending_image_matches(BlockOwner::Bubble, item.id, pending_id, &url)
            .expect("匹配"));
        // 别的域同 block id 不匹配（owner 双条件）
        assert!(!st
            .pending_image_matches(BlockOwner::Note, item.id, pending_id, &url)
            .expect("匹配"));
        st.complete_pending_image(
            BlockOwner::Bubble,
            &dir,
            item.id,
            pending_id,
            &url,
            &png_bytes(),
            Some("pasted.png"),
            None,
            "261028000011",
            None,
            None,
        )
        .expect("升级必须成功")
        .expect("占位仍在必须命中");
        let blocks = st.bubble_blocks(item.id).expect("读块");
        assert_eq!(blocks[0].kind, BlockKind::Image);
        assert!(blocks.iter().any(|b| b.kind == BlockKind::Text));
    }

    #[test]
    fn sweep_does_not_touch_other_owner_prefix() {
        // 域隔离红线：bubble 清扫只认 bubble_ 前缀，note_/board_ 一行不碰。
        let st = storage();
        let dir = temp_images_dir();
        let note_dir = dir.join("note_261028_1");
        let board_dir = dir.join("board_261028_1");
        std::fs::create_dir_all(&note_dir).expect("造 note 夹");
        std::fs::create_dir_all(&board_dir).expect("造 board 夹");
        assert_eq!(
            st.sweep_orphan_images(BlockOwner::Bubble, &dir)
                .expect("清扫必须成功"),
            0
        );
        assert!(note_dir.is_dir(), "note 夹不受 bubble 清扫影响");
        assert!(board_dir.is_dir(), "board 夹不受 bubble 清扫影响");
    }
}
