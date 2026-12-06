//! 块模型纯逻辑（PL028）：跨域块 DTO、owner 枚举与块集不变量校验（禁 import tauri，
//! 业务纯逻辑约束）。清单详情 / 气泡 / 白板三域共用同一套块语义：一段一行一块 +
//! 图块混排；存储层以 `(owner_kind, owner_id)` 双条件隔离三域。
//! `BlockOwner` 的 serde 形态（小写 snake_case）即前端 `BlockOwnerKind` 契约单一来源
//! （"note" / "bubble" / "board"）；`BlockKind` 保持 "Text" / "Image" 沿 PL027 先例。

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// 块文本总长上限（按字符数；10K 足够防失控，可调）
pub const MAX_BLOCK_TEXT_LEN: usize = 10_000;

/// 块数上限（PL028 统一：note / bubble / board 同值，可调）
pub const MAX_BLOCKS: usize = 100;

/// 白板固定 owner id（单实例常驻页：owner_kind='board', owner_id=1）
pub const BOARD_OWNER_ID: i64 = 1;

/// 块归属域（PL028 强类型收口：存储层所有块 SQL 必须带 owner_kind + owner_id 双条件）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockOwner {
    /// 清单详情（owner_id = todos.id）
    Note,
    /// 气泡详情（owner_id = bubbles.id）
    Bubble,
    /// 白板（owner_id 恒 1）
    Board,
}

impl BlockOwner {
    /// 库内 owner_kind 字面量（同时是前端命令参数小写形态）
    pub const fn as_str(self) -> &'static str {
        match self {
            BlockOwner::Note => "note",
            BlockOwner::Bubble => "bubble",
            BlockOwner::Board => "board",
        }
    }

    /// 图片目录前缀（落盘域隔离：note_ / bubble_ / board_）
    pub const fn image_prefix(self) -> &'static str {
        match self {
            BlockOwner::Note => "note_",
            BlockOwner::Bubble => "bubble_",
            BlockOwner::Board => "board_",
        }
    }

    /// 粘贴图的 image_origin（note 图恒 NULL；气泡/白板粘贴图 = "paste"）
    pub const fn paste_origin(self) -> Option<&'static str> {
        match self {
            BlockOwner::Note => None,
            BlockOwner::Bubble | BlockOwner::Board => Some("paste"),
        }
    }
}

/// 块类型（跨进程 DTO 契约 = 前端 `types.ts` 镜像）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockKind {
    /// 文本块（一段一行：内容不含换行）
    Text,
    /// 图片块（`image_file` 指向落盘相对路径）
    Image,
}

/// 块（note / bubble / board 共用的有序序列单元；图块可插在文字之间）
#[derive(Debug, Clone, Serialize)]
pub struct Block {
    /// 块唯一标识（库内自增主键；新块保存前为 0）
    pub id: i64,
    /// 块类型
    pub kind: BlockKind,
    /// 文本内容（图块恒空串）
    pub text: String,
    /// 图片落盘相对路径（含子目录；图块专用，文本块恒 None）
    pub image_file: Option<String>,
}

/// 块集业务错误：所有 owner 共用的块不变量拒绝
#[derive(Debug, Error)]
pub enum BlockError {
    /// 块集为空（不变量：至少保留一个文本块）
    #[error("详情块为空（至少保留一个文本块）")]
    EmptyBlocks,
    /// 文本块内含换行（一段一行：换行 = 新块）
    #[error("文本块不允许含换行")]
    NewlineInTextBlock,
    /// 块类型与字段形态不一致（如 Image 带 text、Text 带 image_file）
    #[error("详情块形态非法：{0}")]
    InvalidBlockShape(&'static str),
    /// 块数超出 MAX_BLOCKS 上限
    #[error("详情块数超限（上限 {MAX_BLOCKS} 块）")]
    TooManyBlocks,
    /// 文本总长超出 MAX_BLOCK_TEXT_LEN 上限
    #[error("文本总长超限（上限 {MAX_BLOCK_TEXT_LEN} 字符）")]
    TextTooLong,
}

/// 块集不变量校验（PL028 单点四条）：① 块数 ≤ MAX_BLOCKS ② 至少一个文本块
/// ③ 文本块不含换行（`\n` / `\r`——一段一行，换行即新块）④ 文本块字符总和
/// ≤ MAX_BLOCK_TEXT_LEN。另保留 PL027 形态约束（文本块不得携带 image_file、
/// 图块 text 必须为空），防绕过图块域引用计数。
/// 空块（前导 / 连续）与末块为图均不是后端校验项：两者都是编辑期中间态，
/// 由前端 `normalizeBlocks` 在保存点归一（DB 允许中间态，重开会归一化）。
pub fn validate_blocks(blocks: &[Block]) -> Result<(), BlockError> {
    if blocks.len() > MAX_BLOCKS {
        return Err(BlockError::TooManyBlocks);
    }
    if !blocks.iter().any(|b| b.kind == BlockKind::Text) {
        return Err(BlockError::EmptyBlocks);
    }
    let mut total = 0usize;
    for block in blocks {
        match block.kind {
            BlockKind::Text => {
                if block.image_file.is_some() {
                    return Err(BlockError::InvalidBlockShape("文本块不得携带 image_file"));
                }
                if block.text.contains('\n') || block.text.contains('\r') {
                    return Err(BlockError::NewlineInTextBlock);
                }
                total += block.text.chars().count();
            }
            BlockKind::Image => {
                if !block.text.is_empty() {
                    return Err(BlockError::InvalidBlockShape("图块 text 必须为空"));
                }
            }
        }
    }
    if total > MAX_BLOCK_TEXT_LEN {
        return Err(BlockError::TextTooLong);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造块辅助（只做形态，id 无意义）
    fn block(kind: BlockKind, text: &str) -> Block {
        Block {
            id: 0,
            kind,
            text: text.to_string(),
            image_file: None,
        }
    }

    /// 图块夹具（可带文件路径，模拟粘贴已落盘）
    fn image() -> Block {
        Block {
            id: 0,
            kind: BlockKind::Image,
            text: String::new(),
            image_file: Some("note_x/1.png".to_string()),
        }
    }

    #[test]
    fn blocks_require_at_least_one_text_block() {
        assert!(matches!(validate_blocks(&[]), Err(BlockError::EmptyBlocks)));
        assert!(matches!(
            validate_blocks(&[block(BlockKind::Image, "")]),
            Err(BlockError::EmptyBlocks)
        ));
        assert!(validate_blocks(&[block(BlockKind::Text, "")]).is_ok());
    }

    #[test]
    fn text_block_rejects_newline() {
        assert!(matches!(
            validate_blocks(&[block(BlockKind::Text, "a\nb")]),
            Err(BlockError::NewlineInTextBlock)
        ));
        assert!(matches!(
            validate_blocks(&[block(BlockKind::Text, "a\rb")]),
            Err(BlockError::NewlineInTextBlock)
        ));
    }

    #[test]
    fn blocks_reject_inconsistent_kind_shape() {
        // PL027 形态约束保留：文本块不得夹带图引用；图块不得带文字。
        let mut text_with_image = block(BlockKind::Text, "正文");
        text_with_image.image_file = Some("note_x/a.png".to_string());
        assert!(matches!(
            validate_blocks(&[text_with_image]),
            Err(BlockError::InvalidBlockShape(_))
        ));

        let image_with_text = block(BlockKind::Image, "不该有文字");
        assert!(matches!(
            validate_blocks(&[block(BlockKind::Text, "正文"), image_with_text]),
            Err(BlockError::InvalidBlockShape(_))
        ));
    }

    #[test]
    fn blocks_enforce_total_length() {
        let ok = "字".repeat(MAX_BLOCK_TEXT_LEN);
        assert!(validate_blocks(&[block(BlockKind::Text, &ok)]).is_ok());
        let too = "字".repeat(MAX_BLOCK_TEXT_LEN + 1);
        assert!(matches!(
            validate_blocks(&[block(BlockKind::Text, &too)]),
            Err(BlockError::TextTooLong)
        ));
    }

    #[test]
    fn blocks_enforce_block_count() {
        // 恰好 100 块过；101 块拒（末块补文本块，满足"末块不为图"）。
        let mut blocks = vec![block(BlockKind::Text, "内容")];
        for _ in 1..MAX_BLOCKS - 1 {
            blocks.push(image());
        }
        blocks.push(block(BlockKind::Text, ""));
        assert_eq!(blocks.len(), MAX_BLOCKS);
        assert!(validate_blocks(&blocks).is_ok(), "恰好上限必须过");
        blocks.push(block(BlockKind::Text, ""));
        assert!(matches!(
            validate_blocks(&blocks),
            Err(BlockError::TooManyBlocks)
        ));
    }

    #[test]
    fn blocks_accept_trailing_image_as_intermediate() {
        // PL028：末块为图是编辑期中间态（拖拽把图放到末尾），由前端保存点归一化；
        // 后端接受，避免防抖保存被拒导致自动保存停摆。
        assert!(validate_blocks(&[block(BlockKind::Text, "文字"), image()]).is_ok());
        assert!(validate_blocks(&[
            block(BlockKind::Text, "文字"),
            image(),
            block(BlockKind::Text, "")
        ])
        .is_ok());
    }

    #[test]
    fn blocks_accept_blank_arrangements() {
        // 空块仍是编辑期中间态：前导/连续空块可入库，归一化在前端保存点。
        let blank = || block(BlockKind::Text, "");
        let content = || block(BlockKind::Text, "内容");
        assert!(validate_blocks(&[blank(), content()]).is_ok());
        assert!(validate_blocks(&[content(), blank(), blank()]).is_ok());
        assert!(validate_blocks(&[content(), blank(), content()]).is_ok());
        assert!(validate_blocks(&[content(), blank()]).is_ok());
        assert!(validate_blocks(&[blank()]).is_ok());
        assert!(validate_blocks(&[image(), blank()]).is_ok());
    }

    /// BlockKind 序列化形态断言（serde 契约 = 前端 types.ts 镜像）
    #[test]
    fn block_kind_serializes_as_plain_string() {
        assert_eq!(
            serde_json::to_string(&BlockKind::Text).expect("序列化必须成功"),
            "\"Text\""
        );
        assert_eq!(
            serde_json::to_string(&BlockKind::Image).expect("序列化必须成功"),
            "\"Image\""
        );
    }

    /// BlockOwner 序列化形态断言（命令参数契约：小写 snake_case）
    #[test]
    fn block_owner_serializes_as_snake_case() {
        assert_eq!(
            serde_json::to_string(&BlockOwner::Note).expect("序列化必须成功"),
            "\"note\""
        );
        assert_eq!(
            serde_json::to_string(&BlockOwner::Bubble).expect("序列化必须成功"),
            "\"bubble\""
        );
        assert_eq!(
            serde_json::to_string(&BlockOwner::Board).expect("序列化必须成功"),
            "\"board\""
        );
        let board: BlockOwner = serde_json::from_str("\"board\"").expect("反序列化必须成功");
        assert_eq!(board, BlockOwner::Board);
    }

    #[test]
    fn block_owner_prefix_and_paste_origin() {
        assert_eq!(BlockOwner::Note.image_prefix(), "note_");
        assert_eq!(BlockOwner::Bubble.image_prefix(), "bubble_");
        assert_eq!(BlockOwner::Board.image_prefix(), "board_");
        assert_eq!(BlockOwner::Note.paste_origin(), None);
        assert_eq!(BlockOwner::Bubble.paste_origin(), Some("paste"));
        assert_eq!(BlockOwner::Board.paste_origin(), Some("paste"));
    }
}
