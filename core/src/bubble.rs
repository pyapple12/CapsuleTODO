//! 气泡纯逻辑：DTO 与图片占位文案（禁 import tauri，业务纯逻辑约束）。
//! 单一事实源 = db：气泡存取由 storage.rs 承载，本模块只剩契约与派生素材；
//! 满额提醒显隐由前端本地阈值裁决（FIX004.23：Rust 侧 should_remind/remind 死值已删）。
//! PL028 起气泡内容为 `blocks(owner_kind='bubble')` 块序列，列表预览 = 首块派生。

use serde::Serialize;
use thiserror::Error;

use crate::locale::Locale;

/// 气泡业务错误：捕获内容非法
#[derive(Debug, Error)]
pub enum BubbleError {
    /// 捕获内容为空（空剪贴板已在上游拦截，此为兜底校验）
    #[error("气泡内容为空")]
    EmptyText,
    /// 图片格式暂不支持（格式嗅探不认——PL025 起由 clipboard_image::prepare_captured_image 判定）
    #[error("图片格式暂不支持")]
    UnsupportedFormat,
}

/// 气泡类型（serde plain string 沿 AgeLevel 先例："Text" | "Image"，前端 types.ts 镜像；
/// 值域由自有写入收敛，行映射宽容回落 Text——PL024）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum BubbleKind {
    /// 文本气泡（一期全部存量行）
    Text,
    /// 图片气泡（剪贴板图片捕获，PL024）
    Image,
}

/// 单条气泡（跨进程 DTO：serde 为前端 types.ts 的契约单一来源）
#[derive(Debug, Clone, Serialize)]
pub struct BubbleItem {
    /// 条目唯一标识（库内自增主键，创建序；展示 = sort_order 拖拽序，新捕获排头插入）
    pub id: i64,
    /// 列表预览：首块文本；首块为图 → 占位文案（截图 `🖼️ 截图 <stamp>` / 文件 `🖼️ 图片 <原名>`）
    pub text: String,
    /// 气泡类型（首块类型；列表载荷只带标记不带图，图片由块视图按需取落地路径）
    pub kind: BubbleKind,
    /// 是否含任意图块（列表红点角标依据，PL028）
    pub has_image: bool,
}

/// 气泡页快照 DTO：列表（满额提醒显隐由前端本地阈值裁决，FIX004.23 删 Rust 侧死值）
#[derive(Debug, Clone, Serialize)]
pub struct BubbleSnapshot {
    /// 气泡列表（sort_order 升序 = 拖拽序，PL013 起）
    pub items: Vec<BubbleItem>,
}

/// 图片气泡占位文案（PL028 派生 / PL029 双语：不落库，按 image_origin + 落盘路径现算）。
/// `origin = "file"` → `🖼️ 图片 <原名>` / `🖼️ Image <name>`；`"screenshot"` →
/// `🖼️ 截图 <stamp>` / `🖼️ Screenshot <stamp>`；其余（paste / NULL）→
/// `🖼️ 图片` / `🖼️ Image`。
pub fn image_placeholder(locale: Locale, origin: Option<&str>, image_file: Option<&str>) -> String {
    let image = match locale {
        Locale::ZhCn => "图片",
        Locale::EnUs => "Image",
    };
    let screenshot = match locale {
        Locale::ZhCn => "截图",
        Locale::EnUs => "Screenshot",
    };
    match origin {
        Some("file") => match image_file
            .and_then(|rel| rel.rsplit_once('/').map(|(_, name)| name))
            .filter(|name| !name.is_empty())
        {
            Some(name) => format!("🖼️ {image} {name}"),
            None => format!("🖼️ {image}"),
        },
        Some("screenshot") => match screenshot_stamp(image_file) {
            Some(stamp) => format!("🖼️ {screenshot} {stamp}"),
            None => format!("🖼️ {screenshot}"),
        },
        _ => format!("🖼️ {image}"),
    }
}

/// 从 `bubble_{stamp}_{n}/…` 解析截图时间戳（仅 12 位数字；解析失败返回 None）
fn screenshot_stamp(image_file: Option<&str>) -> Option<&str> {
    let folder = image_file?.split('/').next()?;
    let rest = folder.strip_prefix("bubble_")?;
    let (stamp, seq) = rest.rsplit_once('_')?;
    if stamp.len() == 12 && stamp.chars().all(|c| c.is_ascii_digit()) && !seq.is_empty() {
        Some(stamp)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // —— PL024.1 类型契约（图片校验 PL025 起移入 clipboard_image::prepare_captured_image）——

    #[test]
    fn bubble_kind_serializes_as_plain_string() {
        // serde 契约 = 前端 types.ts 镜像（AgeLevel 同族：variant 名原样）
        assert_eq!(
            serde_json::to_string(&BubbleKind::Text).unwrap(),
            "\"Text\""
        );
        assert_eq!(
            serde_json::to_string(&BubbleKind::Image).unwrap(),
            "\"Image\""
        );
    }

    #[test]
    fn bubble_item_serializes_kind_and_has_image_fields() {
        let item = BubbleItem {
            id: 1,
            text: "占位".into(),
            kind: BubbleKind::Image,
            has_image: true,
        };
        let json = serde_json::to_string(&item).expect("序列化必须成功");
        assert!(json.contains("\"kind\":\"Image\""), "kind 键名漂移防线");
        assert!(
            json.contains("\"has_image\":true"),
            "has_image 键名漂移防线"
        );
    }

    // —— PL028 首块图占位文案（纯函数：不落库，按 origin + 路径派生） ——

    #[test]
    fn image_placeholder_matches_origin() {
        assert_eq!(
            image_placeholder(
                Locale::ZhCn,
                Some("screenshot"),
                Some("bubble_261009143205_1/snap_261009143205_1.png")
            ),
            "🖼️ 截图 261009143205"
        );
        assert_eq!(
            image_placeholder(
                Locale::ZhCn,
                Some("file"),
                Some("bubble_261009143207_1/示例.png")
            ),
            "🖼️ 图片 示例.png"
        );
        assert_eq!(
            image_placeholder(
                Locale::ZhCn,
                Some("paste"),
                Some("bubble_261009143208_1/pasted.png")
            ),
            "🖼️ 图片"
        );
        assert_eq!(image_placeholder(Locale::ZhCn, None, None), "🖼️ 图片");
    }

    #[test]
    fn image_placeholder_is_bilingual() {
        assert_eq!(
            image_placeholder(
                Locale::EnUs,
                Some("screenshot"),
                Some("bubble_261009143205_1/snap_261009143205_1.png")
            ),
            "🖼️ Screenshot 261009143205"
        );
        assert_eq!(
            image_placeholder(
                Locale::EnUs,
                Some("file"),
                Some("bubble_261009143207_1/example.png")
            ),
            "🖼️ Image example.png"
        );
        assert_eq!(image_placeholder(Locale::EnUs, None, None), "🖼️ Image");
    }

    #[test]
    fn image_placeholder_degrades_on_bad_folder() {
        // 文件夹名解析不出 12 位时间戳 → 不留伪造时间
        assert_eq!(
            image_placeholder(Locale::ZhCn, Some("screenshot"), Some("bubble_bad_1/a.png")),
            "🖼️ 截图"
        );
        assert_eq!(
            image_placeholder(Locale::ZhCn, Some("file"), Some("a.png")),
            "🖼️ 图片"
        );
        assert_eq!(
            image_placeholder(Locale::ZhCn, Some("screenshot"), None),
            "🖼️ 截图"
        );
    }
}
