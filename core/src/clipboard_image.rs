//! 剪贴板图片读写（PL024；PL025 落盘化：文件图保留原格式 + 复制回镜像来源）：纯逻辑
//! 编解码段（跨平台 cargo test 全测）+ Win32 FFI 薄壳段（cfg windows）。读 = PNG 注册
//! 格式主路径（截图工具原厂字节零转换）→ CF_DIB 回退（24/32bpp BI_RGB/BI_BITFIELDS →
//! PNG 编码，罕见变体严格报不支持）→ CF_HDROP 文件引用回退（选中/复制的单个图像文件
//! **原字节保留**，PL025——不再转 PNG）。写 = 截图复制回 PNG 注册格式 + CF_DIB +
//! CF_DIBV5 三格式（= Win+Shift+S 原厂写入集；CF_BITMAP 由剪贴板自动合成不手写）；
//! 文件图复制回 = CF_HDROP 文件引用（DROPFILES 头 + 宽字符路径表，PL025）。

use crate::bubble::BubbleError;

/// CF_HDROP 源文件字节上限（防呆闸口：读盘前按元数据长度拦截，PL024.8b，可调）
pub const MAX_SOURCE_FILE_BYTES: u64 = 20 * 1024 * 1024;

/// FIX017.5：PNG/CF_DIB 分支的原始/编码字节上限（对齐文件来源上限，防无界写盘）。
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 20 * 1024 * 1024;

/// CF_HTML 剪贴板载荷上限（2MB 正文 + 64KB 头部余量；超限忽略，回落位图/文本）
pub const MAX_CLIPBOARD_HTML_BYTES: usize = 2 * 1024 * 1024 + 64 * 1024;

/// FIX017.5：剪贴板 PNG/DIB 载荷长度闸门（测试可直测，不分配大缓冲）。
#[cfg(any(target_os = "windows", test))]
fn clipboard_len_within_limit(len: usize) -> bool {
    len <= MAX_CLIPBOARD_IMAGE_BYTES
}

/// 认可的图像文件扩展名（CF_HDROP 文件分支；表驱动 + 小写比对，PL024.8b）
const IMAGE_FILE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp"];

/// 捕获到的剪贴板图片（PL025）：bytes = 原字节（截图 = PNG；文件图 = 原格式原字节），
/// file_name = 文件来源文件名（截图分支 None——决定占位文案与复制回分支）
pub struct CapturedImage {
    /// 图片原字节（落盘直写，不再转码）
    pub bytes: Vec<u8>,
    /// 文件来源文件名（截图 = None）
    pub file_name: Option<String>,
}

/// 受支持格式的扩展名（PATCH002.76：后台下载图按真实字节定名，避免 JPEG 存成 `.png`）
pub fn image_extension(bytes: &[u8]) -> Option<&'static str> {
    match image::guess_format(bytes) {
        Ok(image::ImageFormat::Png) => Some("png"),
        Ok(image::ImageFormat::Jpeg) => Some("jpg"),
        Ok(image::ImageFormat::Gif) => Some("gif"),
        Ok(image::ImageFormat::WebP) => Some("webp"),
        Ok(image::ImageFormat::Bmp) => Some("bmp"),
        _ => None,
    }
}

/// FIX014.45 / FIX015.14：PNG 载荷可用性校验。仅看 `image_extension` 的 8 字节魔数会把
/// “只有签名 / 截断 IHDR / 缺 IDAT”的坏字节放行；这里进一步检查结构并读头部尺寸。
/// 仅 Windows 生产路径与单元测试使用，非 Windows lib 不编译该函数。
#[cfg(any(target_os = "windows", test))]
fn png_payload_is_valid(bytes: &[u8]) -> bool {
    if image_extension(bytes) != Some("png") {
        return false;
    }
    if !png_structure_usable(bytes) {
        return false;
    }
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.into_dimensions().ok())
        .is_some()
}

/// FIX015.14：PNG chunk 结构检查——必须至少有一个**非空 IDAT**，且以完整 IEND 结束。
/// 这是“完整解码”前的廉价结构闸门，拦住签名 + IHDR + IEND 的伪 PNG。
fn png_structure_usable(bytes: &[u8]) -> bool {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if !bytes.starts_with(&SIGNATURE) {
        return false;
    }
    let mut pos = SIGNATURE.len();
    let mut saw_idat = false;
    while pos + 8 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let kind = &bytes[pos + 4..pos + 8];
        if kind == b"IDAT" && len > 0 {
            saw_idat = true;
        }
        if kind == b"IEND" {
            return len == 0 && pos + 12 <= bytes.len() && saw_idat;
        }
        let Some(next) = pos.checked_add(12).and_then(|base| base.checked_add(len)) else {
            return false;
        };
        if next <= pos || next > bytes.len() {
            return false;
        }
        pos = next;
    }
    false
}

/// FIX015.14：图片字节是否真的可用——受支持格式 + 完整解码成功；PNG 额外要求非空
/// IDAT 与完整 IEND。所有入库 / 远端完成路径共用此判据，坏图不再只靠魔数放行。
pub fn image_is_usable(bytes: &[u8]) -> bool {
    let Some(ext) = image_extension(bytes) else {
        return false;
    };
    if ext == "png" && !png_structure_usable(bytes) {
        return false;
    }
    image::load_from_memory(bytes).is_ok()
}

/// 图片字节校验（PL025；FIX015.14 完整解码）：不认格式或解码失败 → UnsupportedFormat。
/// **无大小上限**（落盘无 DB 上限；文件读盘闸口见 source_file_within_limit）
pub fn validate_image_bytes(bytes: &[u8]) -> Result<(), BubbleError> {
    if image_is_usable(bytes) {
        Ok(())
    } else {
        Err(BubbleError::UnsupportedFormat)
    }
}

/// 大图降采样预览（PL025）：宽 > 2000px 或字节 > 2MB → 长边 ≤ 1600 的 PNG 预览字节；
/// 小图返回 None（不生成）；尺寸探测/解码/编码失败 None（调用方降级用原图，不阻断）
pub fn generate_preview(bytes: &[u8]) -> Option<Vec<u8>> {
    const WIDTH_THRESHOLD: u32 = 2000;
    const BYTES_THRESHOLD: usize = 2 * 1024 * 1024;
    // 只读头取尺寸（不整图解码）——廉价判阈值
    let dims = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if dims.0 <= WIDTH_THRESHOLD && bytes.len() <= BYTES_THRESHOLD {
        return None;
    }
    let img = image::load_from_memory(bytes).ok()?;
    preview_from_image(&img, bytes.len())
}

/// 已解码图 → 降采样预览（FIX016.2：气泡捕获复用同一次解码结果，不再二次 load）。
fn preview_from_image(img: &image::DynamicImage, byte_len: usize) -> Option<Vec<u8>> {
    const WIDTH_THRESHOLD: u32 = 2000;
    const BYTES_THRESHOLD: usize = 2 * 1024 * 1024;
    const MAX_EDGE: u32 = 1600;
    if img.width() <= WIDTH_THRESHOLD && byte_len <= BYTES_THRESHOLD {
        return None;
    }
    let resized = img.resize(MAX_EDGE, MAX_EDGE, image::imageops::FilterType::Triangle);
    let mut out = Vec::new();
    resized
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .ok()?;
    Some(out)
}

// FIX017.12：只在 `prepare_image` 内计数解码次数（测试用，线程本地避免并发串扰）。
#[cfg(test)]
std::thread_local! {
    static PREPARE_DECODE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// FIX017.12：统一解码入口；测试注入计数，生产直通 image crate。
fn decode_for_prepare(bytes: &[u8]) -> Result<image::DynamicImage, image::ImageError> {
    #[cfg(test)]
    PREPARE_DECODE_CALLS.with(|calls| calls.set(calls.get() + 1));
    image::load_from_memory(bytes)
}

/// FIX017.12：测试专用——清零本线程解码计数。
#[cfg(test)]
fn reset_prepare_decode_calls() {
    PREPARE_DECODE_CALLS.with(|calls| calls.set(0));
}

/// FIX017.12：测试专用——读取本线程解码计数。
#[cfg(test)]
fn prepare_decode_calls() -> usize {
    PREPARE_DECODE_CALLS.with(std::cell::Cell::get)
}

/// FIX017.12：一次解码同时完成可用性校验与预览生成（note/HTML/远端图统一复用）。
/// 校验口径与 `validate_image_bytes` 一致（格式 + PNG 结构 + 完整解码）。
pub(crate) fn prepare_image(bytes: &[u8]) -> Result<Option<Vec<u8>>, BubbleError> {
    let Some(ext) = image_extension(bytes) else {
        return Err(BubbleError::UnsupportedFormat);
    };
    if ext == "png" && !png_structure_usable(bytes) {
        return Err(BubbleError::UnsupportedFormat);
    }
    let img = decode_for_prepare(bytes).map_err(|_| BubbleError::UnsupportedFormat)?;
    Ok(preview_from_image(&img, bytes.len()))
}

/// 气泡捕获专用：一次完整解码同时完成可用性校验与预览生成（FIX016.2）。
/// FIX017.12 起与 note/HTML/远端图共用 `prepare_image`。
pub(crate) fn prepare_captured_image(bytes: &[u8]) -> Result<Option<Vec<u8>>, BubbleError> {
    prepare_image(bytes)
}

/// 构造 CF_HDROP 数据块（DROPFILES 头 + 宽字符路径表 + 双 NUL 终止，PL025 文件图复制回）：
/// 头 20 字节 = pFiles(u32=20) + pt(8) + fNC(i32=0) + fWide(i32=1)；各路径 UTF-16 各自
/// NUL 终止，整表再补一个 NUL
pub fn build_dropfiles(paths: &[&std::path::Path]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&20u32.to_le_bytes()); // pFiles = sizeof(DROPFILES)
    out.extend_from_slice(&[0u8; 8]); // pt
    out.extend_from_slice(&0i32.to_le_bytes()); // fNC
    out.extend_from_slice(&1i32.to_le_bytes()); // fWide
    for p in paths {
        for u in p.to_string_lossy().encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes()); // 每项 NUL
    }
    out.extend_from_slice(&0u16.to_le_bytes()); // 整表终止 NUL
    out
}

/// 剪贴板图片读写失败错误族（写方向严格报错，经 CommandError::Clipboard 跨进程可见）
#[derive(Debug, thiserror::Error)]
pub enum ClipboardImageError {
    /// 剪贴板打开失败（占用竞争）
    #[error("剪贴板打开失败")]
    Open,
    /// 剪贴板清空失败
    #[error("剪贴板清空失败")]
    Empty,
    /// PNG 注册格式注册失败
    #[error("PNG 剪贴板格式注册失败")]
    RegisterFormat,
    /// 图片编码失败（CF_DIB/CF_DIBV5 构建）
    #[error("图片编码失败：{0}")]
    Encode(#[from] BubbleError),
    /// 某格式 SetClipboardData 失败（携带格式名定位）
    #[error("剪贴板写入失败（{0}）")]
    Set(&'static str),
    /// 当前平台不支持图片剪贴板（macOS/Linux 延后基线，PL024 定案）
    #[error("当前平台暂不支持图片剪贴板")]
    UnsupportedPlatform,
}

// —— 纯逻辑段（跨平台）——

/// BITMAPINFOHEADER 压缩类型：无压缩
const BI_RGB: u32 = 0;
/// BITMAPINFOHEADER 压缩类型：显式掩码位域
const BI_BITFIELDS: u32 = 3;
/// 标准 DIB 信息头尺寸（字节）
const BMP_INFO_HEADER: usize = 40;
/// V5 位图信息头尺寸（字节，PL024 写方向）
const BMP_V5_HEADER: usize = 124;
/// LCS_sRGB 颜色空间标记（'BGRs' 小端；DIBV5 头 bV5CSType 惯用值）
const LCS_SRGB: u32 = 0x7352_4742;
/// LCS_GM_IMAGES 颜色匹配意图（DIBV5 头 bV5Intent 惯用值）
const LCS_GM_IMAGES: u32 = 4;

fn rd_u16(d: &[u8], at: usize) -> Option<u16> {
    if d.len() < at + 2 {
        return None;
    }
    Some(u16::from_le_bytes([d[at], d[at + 1]]))
}

fn rd_u32(d: &[u8], at: usize) -> Option<u32> {
    if d.len() < at + 4 {
        return None;
    }
    Some(u32::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]]))
}

fn wr_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn wr_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// DIB 解析结果（受支持形态的规范化参数）
struct DibLayout {
    width: u32,
    height: u32,
    /// true = 自顶向下（负高）；false = 自下而上（经典正高，行序需翻转）
    top_down: bool,
    bpp: u16,
    /// 压缩类型（BI_RGB / BI_BITFIELDS；决定 32bpp 的 alpha 语义）
    compression: u32,
    /// 像素数据起始偏移（头 + BITFIELDS 掩码段之后）
    px_off: usize,
}

/// 解析 CF_DIB 头并校验受支持形态：仅 40B 标准头、24/32bpp、BI_RGB/BI_BITFIELDS
/// 且掩码为规范 BGRA 组合；其余（16bpp/调色板/RLE/非规范掩码）一律 None → 上层报
/// UnsupportedFormat（严格抛错主线，PL024 定案）
fn parse_dib(dib: &[u8]) -> Option<DibLayout> {
    if rd_u32(dib, 0)? != BMP_INFO_HEADER as u32 {
        return None;
    }
    let width = rd_u32(dib, 4)? as i32;
    if width <= 0 {
        return None;
    }
    let height_raw = rd_u32(dib, 8)? as i32;
    if height_raw == 0 {
        return None;
    }
    let top_down = height_raw < 0;
    let bpp = rd_u16(dib, 14)?;
    let compression = rd_u32(dib, 16)?;
    if !matches!(bpp, 24 | 32) {
        return None;
    }
    let canonical = (0x00FF_0000, 0x0000_FF00, 0x0000_00FF);
    let px_off = if compression == BI_BITFIELDS {
        let (r, g, b) = (rd_u32(dib, 40)?, rd_u32(dib, 44)?, rd_u32(dib, 48)?);
        // 40B 标准头只有三个掩码位（alpha 无槽位——那是 DIBV5 的存在理由），
        // 像素起于 52；32bpp alpha 的取法由 encode_png_from_dib 按 compression 决定。
        if bpp == 24 || (r, g, b) != canonical {
            return None;
        }
        52
    } else if compression == BI_RGB {
        40
    } else {
        return None;
    };
    Some(DibLayout {
        width: width as u32,
        height: height_raw.unsigned_abs(),
        top_down,
        bpp,
        compression,
        px_off,
    })
}

/// CF_DIB 字节 → PNG 编码（读方向回退路径，PL024）。像素按行序归位 BGR(A)→RGBA，
/// 截断/溢出一律 UnsupportedFormat
pub fn encode_png_from_dib(dib: &[u8]) -> Result<Vec<u8>, BubbleError> {
    let bad = || BubbleError::UnsupportedFormat;
    let layout = parse_dib(dib).ok_or_else(bad)?;
    let stride = (layout.width * layout.bpp as u32).div_ceil(32) as usize * 4;
    let total = layout
        .px_off
        .checked_add(stride.checked_mul(layout.height as usize).ok_or_else(bad)?)
        .ok_or_else(bad)?;
    if dib.len() < total {
        return Err(bad());
    }
    let bytes_pp = (layout.bpp / 8) as usize;
    // FIX015.16：40B DIB 头没有 alpha 掩码。BI_RGB 的 32bpp 高字节按 Windows 语义是
    // 未使用值（很多旧应用填 0），必须强制不透明；BI_BITFIELDS 保留既有直通语义。
    let preserve_source_alpha = bytes_pp == 4 && layout.compression == BI_BITFIELDS;
    let (w, h) = (layout.width as usize, layout.height as usize);
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        // 正高 = 自下而上：源行 h-1-y 对齐图像行 y
        let src_row = if layout.top_down { y } else { h - 1 - y };
        for x in 0..w {
            let s = layout.px_off + src_row * stride + x * bytes_pp;
            let d = (y * w + x) * 4;
            rgba[d] = dib[s + 2]; // R
            rgba[d + 1] = dib[s + 1]; // G
            rgba[d + 2] = dib[s]; // B
            rgba[d + 3] = if preserve_source_alpha {
                dib[s + 3]
            } else {
                255
            };
        }
    }
    encode_rgba_to_png(w as u32, h as u32, rgba)
}

/// 原始 RGBA 像素 → PNG 编码（读/文件路径与写路径共用取数口，PL024.8b 抽取）
fn encode_rgba_to_png(w: u32, h: u32, rgba: Vec<u8>) -> Result<Vec<u8>, BubbleError> {
    let bad = || BubbleError::UnsupportedFormat;
    let img =
        image::ImageBuffer::<image::Rgba<u8>, Vec<u8>>::from_raw(w, h, rgba).ok_or_else(bad)?;
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|_| bad())?;
    Ok(png)
}

/// 图像字节 → 原始 RGBA（通用解码入口：image crate 按魔数自适应，PL024.8b 由
/// decode_png_to_rgba 泛化）；解码失败严格报 UnsupportedFormat
pub fn decode_to_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), BubbleError> {
    let img = image::load_from_memory(bytes).map_err(|_| BubbleError::UnsupportedFormat)?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Ok((w, h, rgba.into_raw()))
}

/// 行像素 RGBA → BGRA（直通 alpha）自下而上序：DIB/DIBV5 两构建器共用像素段
fn bottom_up_bgra(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let stride = (w as usize) * 4;
    let mut px = vec![0u8; stride * h as usize];
    for y in 0..h as usize {
        let src = &rgba[y * stride..(y + 1) * stride];
        // 自下而上：图像底行写入最前
        let dst = &mut px[(h as usize - 1 - y) * stride..(h as usize - y) * stride];
        for x in 0..w as usize {
            dst[x * 4] = src[x * 4 + 2]; // B
            dst[x * 4 + 1] = src[x * 4 + 1]; // G
            dst[x * 4 + 2] = src[x * 4]; // R
            dst[x * 4 + 3] = src[x * 4 + 3]; // A 直通
        }
    }
    px
}

/// 已解码像素（行序 RGBA）→ CF_DIB（32bpp BI_BITFIELDS 正高自下而上 + 规范 BGRA 掩码 +
/// 直通 alpha）。PATCH002.71：DIB / DIBV5 共用**同一次**解码与翻转，旧 `_from_png`
/// 保留为薄包装（测试与既有调用点零改动）
pub fn build_dib_from_pixels(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let px = bottom_up_bgra(w, h, rgba);
    let mut out = Vec::with_capacity(52 + px.len());
    wr_u32(&mut out, BMP_INFO_HEADER as u32);
    wr_u32(&mut out, w);
    wr_u32(&mut out, h); // 正高 = 自下而上
    wr_u16(&mut out, 1); // planes
    wr_u16(&mut out, 32); // bpp
    wr_u32(&mut out, BI_BITFIELDS);
    wr_u32(&mut out, px.len() as u32); // sizeimage
    wr_u32(&mut out, 0); // x ppm
    wr_u32(&mut out, 0); // y ppm
    wr_u32(&mut out, 0); // clrused
    wr_u32(&mut out, 0); // clrimportant
    wr_u32(&mut out, 0x00FF_0000); // R
    wr_u32(&mut out, 0x0000_FF00); // G
    wr_u32(&mut out, 0x0000_00FF); // B
    out.extend_from_slice(&px);
    out
}

/// PNG → CF_DIB（解码一次后走像素构建器）
pub fn build_dib_from_png(png: &[u8]) -> Result<Vec<u8>, BubbleError> {
    let (w, h, rgba) = decode_to_rgba(png)?;
    Ok(build_dib_from_pixels(w, h, &rgba))
}

/// 已解码像素（行序 RGBA）→ CF_DIBV5（124B V5 头带显式 alpha 掩码，像素与 CF_DIB 同源；
/// 读 alpha 的现代应用据此正确呈现透明——PL024"一期做全"定案）
pub fn build_dibv5_from_pixels(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let px = bottom_up_bgra(w, h, rgba);
    let mut out = Vec::with_capacity(BMP_V5_HEADER + px.len());
    wr_u32(&mut out, BMP_V5_HEADER as u32);
    wr_u32(&mut out, w);
    wr_u32(&mut out, h);
    wr_u16(&mut out, 1); // planes
    wr_u16(&mut out, 32); // bpp
    wr_u32(&mut out, BI_BITFIELDS);
    wr_u32(&mut out, px.len() as u32);
    wr_u32(&mut out, 0); // x ppm
    wr_u32(&mut out, 0); // y ppm
    wr_u32(&mut out, 0); // clrused
    wr_u32(&mut out, 0); // clrimportant
    wr_u32(&mut out, 0x00FF_0000); // bV5RedMask
    wr_u32(&mut out, 0x0000_FF00); // bV5GreenMask
    wr_u32(&mut out, 0x0000_00FF); // bV5BlueMask
    wr_u32(&mut out, 0xFF00_0000); // bV5AlphaMask
    wr_u32(&mut out, LCS_SRGB); // bV5CSType
    out.extend_from_slice(&[0u8; 48]); // bV5Endpoints（CIEXYZTRIPLE 36B）+ 三 gamma（12B），全零合法
    wr_u32(&mut out, LCS_GM_IMAGES); // bV5Intent
    wr_u32(&mut out, 0); // bV5ProfileData
    wr_u32(&mut out, 0); // bV5ProfileSize
    wr_u32(&mut out, 0); // bV5Reserved
    out.extend_from_slice(&px);
    out
}

/// PNG → CF_DIBV5（解码一次后走像素构建器）
pub fn build_dibv5_from_png(png: &[u8]) -> Result<Vec<u8>, BubbleError> {
    let (w, h, rgba) = decode_to_rgba(png)?;
    Ok(build_dibv5_from_pixels(w, h, &rgba))
}

/// 文件名是否为认可的图像文件（扩展名表驱动、大小写不敏感；Path 取末段扩展名，
/// 免疫目录名带点，PL024.8b）
pub fn is_image_extension(name: &str) -> bool {
    match std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
    {
        Some(ext) => {
            let lower = ext.to_ascii_lowercase();
            IMAGE_FILE_EXTENSIONS.contains(&lower.as_str())
        }
        None => false,
    }
}

/// 源文件字节数是否在上限内（CF_HDROP 分支读盘前闸口，PL024.8b）
pub fn source_file_within_limit(len: u64) -> bool {
    len <= MAX_SOURCE_FILE_BYTES
}

// —— Win32 FFI 薄壳段（仅 Windows）——

#[cfg(target_os = "windows")]
mod win {
    use super::{
        build_dib_from_pixels, build_dibv5_from_pixels, decode_to_rgba, ClipboardImageError,
    };

    // FFI 文件级单源声明（FIX013.8 先例：集中于本模块头部，调用点零散落）
    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd_new_owner: isize) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn IsClipboardFormatAvailable(format: u32) -> i32;
        fn GetClipboardData(format: u32) -> isize;
        fn SetClipboardData(format: u32, mem: isize) -> isize;
        fn RegisterClipboardFormatW(lpsz_format: *const u16) -> u32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> isize;
        fn GlobalLock(mem: isize) -> *mut u8;
        fn GlobalUnlock(mem: isize) -> i32;
        fn GlobalSize(mem: isize) -> usize;
        fn GlobalFree(mem: isize) -> isize;
    }
    #[link(name = "shell32")]
    extern "system" {
        /// 查询拖放文件列表：iFile=0xFFFFFFFF 取文件个数；具体项取路径（cch=0 返回所需字符数）
        fn DragQueryFileW(hdrop: isize, ifile: u32, lpszfile: *mut u16, cch: u32) -> u32;
    }

    const GMEM_MOVEABLE: u32 = 0x0002;
    /// 标准剪贴板格式：设备无关位图
    const CF_DIB: u32 = 8;
    /// 标准剪贴板格式：V5 位图（带 alpha 通道语义）
    const CF_DIBV5: u32 = 17;
    /// 标准剪贴板格式：文件引用（拖放）列表（PL024.8b）
    const CF_HDROP: u32 = 15;
    /// 标准剪贴板格式：Unicode 文本（NUL 终止）
    const CF_UNICODETEXT: u32 = 13;

    /// "PNG" 注册格式 ID（同一会话注册幂等同值；0 = 失败）
    fn png_format() -> u32 {
        let name: Vec<u16> = "PNG\0".encode_utf16().collect();
        unsafe { RegisterClipboardFormatW(name.as_ptr()) }
    }

    /// "HTML Format" 注册格式 ID（CF_HTML；0 = 失败）
    fn html_format() -> u32 {
        let name: Vec<u16> = "HTML Format\0".encode_utf16().collect();
        unsafe { RegisterClipboardFormatW(name.as_ptr()) }
    }

    /// Unicode 文本 → CF_UNICODETEXT 字节（UTF-16LE + 结尾 NUL）
    fn utf16_bytes(text: &str) -> Vec<u8> {
        let mut out: Vec<u8> = text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        out.extend_from_slice(&[0, 0]);
        out
    }

    /// 拷贝剪贴板某格式数据为自有字节（须已 OpenClipboard）；None = 格式缺席/取数失败
    fn copy_format(format: u32) -> Option<Vec<u8>> {
        unsafe {
            if IsClipboardFormatAvailable(format) == 0 {
                return None;
            }
            let handle = GetClipboardData(format);
            if handle == 0 {
                return None;
            }
            let size = GlobalSize(handle);
            let ptr = GlobalLock(handle);
            if ptr.is_null() {
                return None;
            }
            let data = std::slice::from_raw_parts(ptr, size).to_vec();
            GlobalUnlock(handle);
            Some(data)
        }
    }

    /// 分配全局内存并写入剪贴板（成功后系统接管句柄；失败路径自行 GlobalFree 防泄漏）
    fn set_bytes(format: u32, bytes: &[u8]) -> Result<(), ()> {
        unsafe {
            let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if handle == 0 {
                return Err(());
            }
            let ptr = GlobalLock(handle);
            if ptr.is_null() {
                GlobalFree(handle);
                return Err(());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            GlobalUnlock(handle);
            if SetClipboardData(format, handle) == 0 {
                GlobalFree(handle);
                return Err(());
            }
            Ok(())
        }
    }

    /// 读剪贴板文件引用路径（须已 OpenClipboard）：仅当恰好一个文件时返回其路径
    /// （多选忽略防误批量，PL024.8b）
    fn read_drop_path() -> Option<String> {
        unsafe {
            if IsClipboardFormatAvailable(CF_HDROP) == 0 {
                return None;
            }
            let handle = GetClipboardData(CF_HDROP);
            if handle == 0 {
                return None;
            }
            // 0xFFFFFFFF = 查询文件个数；只认恰好一个
            if DragQueryFileW(handle, 0xFFFF_FFFF, std::ptr::null_mut(), 0) != 1 {
                return None;
            }
            let len = DragQueryFileW(handle, 0, std::ptr::null_mut(), 0);
            if len == 0 {
                return None;
            }
            let mut buf = vec![0u16; len as usize + 1];
            let got = DragQueryFileW(handle, 0, buf.as_mut_ptr(), buf.len() as u32);
            if got == 0 {
                return None;
            }
            Some(String::from_utf16_lossy(&buf[..got as usize]))
        }
    }

    /// 读图像文件（须已 CloseClipboard）：扩展名判定 + 元数据长度闸口 + **原字节读盘**
    /// （PL025 保留原格式，不转 PNG）+ 取文件名；IO 失败落日志返 None（热键静默定案对齐）
    fn read_image_file(path: &str) -> Option<super::CapturedImage> {
        if !super::is_image_extension(path) {
            return None;
        }
        let meta = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(err) => {
                crate::diag::warn_diag(&format!("剪贴板图片读取：文件元数据失败（{err}）"));
                return None;
            }
        };
        if !super::source_file_within_limit(meta.len()) {
            crate::diag::warn_diag(&format!(
                "剪贴板图片读取：文件超上限（{} 字节）",
                meta.len()
            ));
            return None;
        }
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(err) => {
                crate::diag::warn_diag(&format!("剪贴板图片读取：文件读取失败（{err}）"));
                return None;
            }
        };
        let file_name = std::path::Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string);
        Some(super::CapturedImage { bytes, file_name })
    }

    /// 读剪贴板 CF_HTML（"HTML Format"注册格式）：整段 UTF-8 载荷（含头部偏移），
    /// 由调用方经 `html_paste::cf_html_fragment` 切片段后解析。格式缺席/取数失败/
    /// 超上限 → None（热键静默、手动回落位图/文本）。
    pub fn read_clipboard_html() -> Option<String> {
        if unsafe { OpenClipboard(0) } == 0 {
            crate::diag::warn_diag("剪贴板 HTML 读取：打开失败（占用竞争，下次捕获自愈）");
            return None;
        }
        let fmt = html_format();
        let bytes = if fmt != 0 { copy_format(fmt) } else { None };
        unsafe { CloseClipboard() };
        let bytes = bytes?;
        if bytes.len() > super::MAX_CLIPBOARD_HTML_BYTES {
            crate::diag::warn_diag(&format!(
                "剪贴板 HTML 读取：载荷超上限（{} 字节），忽略",
                bytes.len()
            ));
            return None;
        }
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// 读剪贴板图片（三级链：PNG 注册格式原字节 → CF_DIB 编码转 PNG → CF_HDROP 文件引用
    /// **原字节**）。PNG/DIB 分支 file_name=None；文件分支带文件名（PL025）。打开失败/
    /// 格式缺席返回 None——热键路径静默、手动路径可见报错由调用层分派
    pub fn read_clipboard_image() -> Option<super::CapturedImage> {
        if unsafe { OpenClipboard(0) } == 0 {
            crate::diag::warn_diag("剪贴板图片读取：打开失败（占用竞争，下次捕获自愈）");
            return None;
        }
        let png_fmt = png_format();
        let has_png = png_fmt != 0 && unsafe { IsClipboardFormatAvailable(png_fmt) } != 0;
        // 短临界区：只拷原始字节/取文件路径，编码与读盘挪到 CloseClipboard 之后。
        // FIX014.25：PNG 格式声明存在 ≠ PNG 取数成功；失败必须继续回退 DIB/HDROP。
        let png = if has_png {
            // FIX014.45：PNG 格式存在不代表字节可用（空/截断/错标）；坏字节必须
            // 继续回退 CF_DIB / CF_HDROP，不能提前返回一个必然校验失败的载荷。
            copy_format(png_fmt).filter(|bytes| {
                super::clipboard_len_within_limit(bytes.len()) && super::png_payload_is_valid(bytes)
            })
        } else {
            None
        };
        if has_png && png.is_none() {
            crate::diag::warn_diag(
                "剪贴板图片读取：PNG 取数失败、字节非法或超上限，回退 CF_DIB/文件",
            );
        }
        let dib = if png.is_none() {
            copy_format(CF_DIB).filter(|bytes| super::clipboard_len_within_limit(bytes.len()))
        } else {
            None
        };
        // PNG 失败即预取文件引用；DIB 若也失败/非法，仍可落到最后一级（PL024.8b）。
        let drop_path = if png.is_none() {
            read_drop_path()
        } else {
            None
        };
        unsafe { CloseClipboard() };
        if let Some(bytes) = png {
            return Some(super::CapturedImage {
                bytes,
                file_name: None,
            });
        }
        if let Some(dib) = dib {
            match super::encode_png_from_dib(&dib) {
                Ok(png) if super::clipboard_len_within_limit(png.len()) => {
                    return Some(super::CapturedImage {
                        bytes: png,
                        file_name: None,
                    });
                }
                Err(err) => {
                    crate::diag::warn_diag(&format!("剪贴板图片读取：CF_DIB 编码失败（{err}）"));
                    // DIB 失败后仍继续走文件引用，不能因中间格式失败吞掉最后一级。
                }
                Ok(_) => {
                    crate::diag::warn_diag("剪贴板图片读取：CF_DIB 编码结果超上限，回退文件引用");
                }
            }
        }
        drop_path.and_then(|path| read_image_file(&path))
    }

    /// 打开剪贴板（**写路径**重试，PATCH002.71）：其它程序可能短暂占用，
    /// 10×10ms 内拿不到才放弃（失败仍严格报错，不降级）
    fn open_clipboard_for_write() -> bool {
        for _ in 0..10 {
            if unsafe { OpenClipboard(0) } != 0 {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    /// 写剪贴板图片三格式（PNG 注册格式 + CF_DIB + CF_DIBV5 = 截图工具原厂写入集；
    /// 各格式独立全局内存分配，系统接管后不需释放）。任一步失败严格报错，不静默
    pub fn write_clipboard_image(png: &[u8]) -> Result<(), ClipboardImageError> {
        let (w, h, rgba) = decode_to_rgba(png)?;
        write_image_formats(png, Some((w, h, rgba)))
    }

    /// 图片三格式共用写入口（PATCH002.71：像素已解码时不再二次解码，`None` 才解一次）
    fn write_image_formats(
        png: &[u8],
        pixels: Option<(u32, u32, Vec<u8>)>,
    ) -> Result<(), ClipboardImageError> {
        if !open_clipboard_for_write() {
            return Err(ClipboardImageError::Open);
        }
        let result = (|| {
            if unsafe { EmptyClipboard() } == 0 {
                return Err(ClipboardImageError::Empty);
            }
            let png_fmt = png_format();
            if png_fmt == 0 {
                return Err(ClipboardImageError::RegisterFormat);
            }
            set_bytes(png_fmt, png).map_err(|_| ClipboardImageError::Set("PNG"))?;
            let (w, h, rgba) = match pixels {
                Some(px) => px,
                None => decode_to_rgba(png)?,
            };
            let dib = build_dib_from_pixels(w, h, &rgba);
            set_bytes(CF_DIB, &dib).map_err(|_| ClipboardImageError::Set("CF_DIB"))?;
            let v5 = build_dibv5_from_pixels(w, h, &rgba);
            set_bytes(CF_DIBV5, &v5).map_err(|_| ClipboardImageError::Set("CF_DIBV5"))?;
            Ok(())
        })();
        unsafe { CloseClipboard() };
        result
    }

    /// 写剪贴板文件引用（CF_HDROP，PL025 文件图复制回）：EmptyClipboard 后一次
    /// SetClipboardData（DROPFILES 数据块）；任一步失败严格报错
    pub fn write_clipboard_files(paths: &[&std::path::Path]) -> Result<(), ClipboardImageError> {
        if !open_clipboard_for_write() {
            return Err(ClipboardImageError::Open);
        }
        let result = (|| {
            if unsafe { EmptyClipboard() } == 0 {
                return Err(ClipboardImageError::Empty);
            }
            let buf = super::build_dropfiles(paths);
            set_bytes(CF_HDROP, &buf).map_err(|_| ClipboardImageError::Set("CF_HDROP"))?;
            Ok(())
        })();
        unsafe { CloseClipboard() };
        result
    }

    /// 写剪贴板富格式（PATCH002.24）：CF_HTML（"HTML Format" 注册格式，UTF-8 字节）
    /// 另加可选图片三格式（PNG 注册格式 / CF_DIB / CF_DIBV5）与 CF_UNICODETEXT。
    /// 顺序沿浏览器/Office 惯例（HTML → 图片 → 文本）；任一步失败严格报错。
    /// PATCH002.71：`pixels` 传入已解码像素时 DIB/DIBV5 不再二次解码（复制路径只解一次）
    pub fn write_clipboard_rich(
        html: &str,
        png: Option<&[u8]>,
        pixels: Option<(u32, u32, Vec<u8>)>,
        text: &str,
    ) -> Result<(), ClipboardImageError> {
        if !open_clipboard_for_write() {
            return Err(ClipboardImageError::Open);
        }
        let result = (|| {
            if unsafe { EmptyClipboard() } == 0 {
                return Err(ClipboardImageError::Empty);
            }
            let html_fmt = html_format();
            if html_fmt == 0 {
                return Err(ClipboardImageError::RegisterFormat);
            }
            set_bytes(html_fmt, html.as_bytes())
                .map_err(|_| ClipboardImageError::Set("HTML Format"))?;
            if let Some(png) = png {
                let png_fmt = png_format();
                if png_fmt == 0 {
                    return Err(ClipboardImageError::RegisterFormat);
                }
                set_bytes(png_fmt, png).map_err(|_| ClipboardImageError::Set("PNG"))?;
                let (w, h, rgba) = match pixels {
                    Some(px) => px,
                    None => decode_to_rgba(png)?,
                };
                let dib = build_dib_from_pixels(w, h, &rgba);
                set_bytes(CF_DIB, &dib).map_err(|_| ClipboardImageError::Set("CF_DIB"))?;
                let v5 = build_dibv5_from_pixels(w, h, &rgba);
                set_bytes(CF_DIBV5, &v5).map_err(|_| ClipboardImageError::Set("CF_DIBV5"))?;
            }
            let uni = utf16_bytes(text);
            set_bytes(CF_UNICODETEXT, &uni)
                .map_err(|_| ClipboardImageError::Set("CF_UNICODETEXT"))?;
            Ok(())
        })();
        unsafe { CloseClipboard() };
        result
    }
}

/// 组装 CF_HTML 载荷（纯函数，PATCH002.24）：`Version:0.9` + 四段**字节**偏移头 +
/// `<html><body>` 包装 + `<!--StartFragment-->` 片段标记。偏移按 UTF-8 **字节**计
/// （Windows "HTML Format" 约定；按 UTF-16 计会让含中文的片段错位）
pub fn build_cf_html(fragment: &str) -> String {
    const PREFIX: &str = "<html><body><!--StartFragment-->";
    const SUFFIX: &str = "<!--EndFragment--></body></html>";
    // 头部模板：4 个定宽 10 位占位 → 头部长度恒定，可先算再填
    fn head(sh: usize, eh: usize, sf: usize, ef: usize) -> String {
        format!(
            "Version:0.9\r\nStartHTML:{sh:010}\r\nEndHTML:{eh:010}\r\n\
             StartFragment:{sf:010}\r\nEndFragment:{ef:010}\r\n"
        )
    }
    let start_html = head(0, 0, 0, 0).len();
    let start_fragment = start_html + PREFIX.len();
    let end_fragment = start_fragment + fragment.len();
    let end_html = end_fragment + SUFFIX.len();
    let mut out = head(start_html, end_html, start_fragment, end_fragment);
    out.push_str(PREFIX);
    out.push_str(fragment);
    out.push_str(SUFFIX);
    out
}

#[cfg(target_os = "windows")]
pub fn read_clipboard_image() -> Option<CapturedImage> {
    win::read_clipboard_image()
}

/// 读剪贴板 CF_HTML（Windows "HTML Format" 注册格式；PL028 气泡捕获富内容优先）
#[cfg(target_os = "windows")]
pub fn read_clipboard_html() -> Option<String> {
    win::read_clipboard_html()
}

/// 读剪贴板 CF_HTML（非 Windows 空桩：无 CF_HTML 通道，气泡捕获回落位图/文本）
#[cfg(not(target_os = "windows"))]
pub fn read_clipboard_html() -> Option<String> {
    None
}

/// 读剪贴板图片（非 Windows 占位：图捕获不可用，热键/手动均回落文本）
#[cfg(not(target_os = "windows"))]
pub fn read_clipboard_image() -> Option<CapturedImage> {
    None
}

/// 写剪贴板图片（Windows 三格式实装）
#[cfg(target_os = "windows")]
pub fn write_clipboard_image(png: &[u8]) -> Result<(), ClipboardImageError> {
    win::write_clipboard_image(png)
}

/// 写剪贴板图片（非 Windows 明确报暂不支持——延后基线，严格报错非降级）
#[cfg(not(target_os = "windows"))]
pub fn write_clipboard_image(_png: &[u8]) -> Result<(), ClipboardImageError> {
    Err(ClipboardImageError::UnsupportedPlatform)
}

/// 写剪贴板文件引用（Windows CF_HDROP 实装，PL025 文件图复制回）
#[cfg(target_os = "windows")]
pub fn write_clipboard_files(paths: &[&std::path::Path]) -> Result<(), ClipboardImageError> {
    win::write_clipboard_files(paths)
}

/// 写剪贴板文件引用（非 Windows 明确报暂不支持）
#[cfg(not(target_os = "windows"))]
pub fn write_clipboard_files(_paths: &[&std::path::Path]) -> Result<(), ClipboardImageError> {
    Err(ClipboardImageError::UnsupportedPlatform)
}

/// 写剪贴板富格式（Windows：CF_HTML + 图片三格式 + Unicode 文本，PATCH002.24）。
/// 兼容入口：图片像素在此解一次，再交给像素版（PATCH002.71）
#[cfg(target_os = "windows")]
pub fn write_clipboard_rich(
    html: &str,
    png: Option<&[u8]>,
    text: &str,
) -> Result<(), ClipboardImageError> {
    let pixels = match png {
        Some(bytes) => Some(decode_to_rgba(bytes)?),
        None => None,
    };
    win::write_clipboard_rich(html, png, pixels, text)
}

/// 写剪贴板富格式（**像素已解码版**，PATCH002.71：复制路径只解一次码；
/// `pixels = None` 且 `png = Some` 时由 FFI 层解一次）
#[cfg(target_os = "windows")]
pub fn write_clipboard_rich_with_pixels(
    html: &str,
    png: Option<&[u8]>,
    pixels: Option<(u32, u32, Vec<u8>)>,
    text: &str,
) -> Result<(), ClipboardImageError> {
    win::write_clipboard_rich(html, png, pixels, text)
}

/// 写剪贴板富格式（非 Windows 明确报暂不支持——延后基线，严格报错非降级）
#[cfg(not(target_os = "windows"))]
pub fn write_clipboard_rich(
    _html: &str,
    _png: Option<&[u8]>,
    _text: &str,
) -> Result<(), ClipboardImageError> {
    Err(ClipboardImageError::UnsupportedPlatform)
}

/// 写剪贴板富格式（非 Windows 同款占位：像素版不可用）
#[cfg(not(target_os = "windows"))]
pub fn write_clipboard_rich_with_pixels(
    _html: &str,
    _png: Option<&[u8]>,
    _pixels: Option<(u32, u32, Vec<u8>)>,
    _text: &str,
) -> Result<(), ClipboardImageError> {
    Err(ClipboardImageError::UnsupportedPlatform)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 独立证据夹具：用 image crate 直接编码一张 2×2 已知像素 PNG（不经本模块
    /// encode 路径，防同源自证——progress-task 验证样例独立化纪律）
    fn fixture_png() -> Vec<u8> {
        let mut img = image::RgbaImage::new(2, 2);
        img.put_pixel(0, 0, image::Rgba([10, 20, 30, 40]));
        img.put_pixel(1, 0, image::Rgba([50, 60, 70, 80]));
        img.put_pixel(0, 1, image::Rgba([90, 100, 110, 120]));
        img.put_pixel(1, 1, image::Rgba([130, 140, 150, 160]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .expect("夹具编码必须成功");
        out
    }

    /// CF_HTML 组装（PATCH002.24）：四段偏移必须是 **UTF-8 字节**位（含中文与 base64
    /// 的片段照样精确切中），且区间自洽（HTML ⊃ Fragment）
    #[test]
    fn cf_html_offsets_are_utf8_byte_positions() {
        let fragment = "第一段<img src=\"data:image/png;base64,AA==\">尾巴";
        let html = build_cf_html(fragment);
        let at = |key: &str| -> usize {
            html.lines()
                .find_map(|l| l.strip_prefix(key))
                .unwrap_or_else(|| panic!("缺 {key}"))
                .parse()
                .expect("偏移须为数字")
        };
        let sh = at("StartHTML:");
        let eh = at("EndHTML:");
        let sf = at("StartFragment:");
        let ef = at("EndFragment:");
        assert_eq!(&html[sh..sh + 6], "<html>", "StartHTML 指向 <html> 起点");
        assert_eq!(
            &html[sf..sf + fragment.len()],
            fragment,
            "片段按字节精确落位"
        );
        assert_eq!(&html[ef..eh], "<!--EndFragment--></body></html>");
        assert!(sh < sf && sf < ef && ef < eh, "四段偏移须自洽");
        assert_eq!(
            html[sf..ef].len(),
            fragment.len(),
            "片段区间长度 = 片段字节数"
        );
    }

    #[test]
    fn dib_bgr_bottom_up_to_png_roundtrip() {
        // 2×2 32bpp BI_RGB 自下而上：行 0 = 图像底行；编码后解码比对像素归位
        let px = |b: u8, g: u8, r: u8, a: u8| [b, g, r, a];
        let mut dib = Vec::new();
        wr_u32(&mut dib, 40);
        wr_u32(&mut dib, 2); // width
        wr_u32(&mut dib, 2); // height（正 = 自下而上）
        wr_u16(&mut dib, 1); // planes
        wr_u16(&mut dib, 32); // bpp
        wr_u32(&mut dib, BI_RGB);
        wr_u32(&mut dib, 0); // sizeimage
        wr_u32(&mut dib, 0);
        wr_u32(&mut dib, 0);
        wr_u32(&mut dib, 0);
        wr_u32(&mut dib, 0);
        // 自下而上：先写图像底行
        dib.extend_from_slice(&px(2, 3, 4, 255));
        dib.extend_from_slice(&px(6, 7, 8, 255));
        dib.extend_from_slice(&px(1, 2, 3, 255));
        dib.extend_from_slice(&px(5, 6, 7, 255));
        let png = encode_png_from_dib(&dib).expect("编码必须成功");
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let (w, h, rgba) = decode_to_rgba(&png).expect("自解码必须成功");
        assert_eq!((w, h), (2, 2));
        // 图像顶行 = 源第二写入行
        assert_eq!(&rgba[0..4], &[3, 2, 1, 255]);
        assert_eq!(&rgba[4..8], &[7, 6, 5, 255]);
        assert_eq!(&rgba[8..12], &[4, 3, 2, 255]);
        assert_eq!(&rgba[12..16], &[8, 7, 6, 255]);
    }

    #[test]
    fn dib_bi_rgb_32bpp_zero_alpha_is_forced_opaque() {
        // FIX015.16：BI_RGB 32bpp 高字节是未使用值，旧来源常填 0，不能生成全透明 PNG。
        let mut dib = Vec::new();
        wr_u32(&mut dib, 40);
        wr_u32(&mut dib, 2); // width
        wr_u32(&mut dib, 1); // height
        wr_u16(&mut dib, 1); // planes
        wr_u16(&mut dib, 32); // bpp
        wr_u32(&mut dib, BI_RGB);
        wr_u32(&mut dib, 0);
        wr_u32(&mut dib, 0);
        wr_u32(&mut dib, 0);
        wr_u32(&mut dib, 0);
        wr_u32(&mut dib, 0);
        dib.extend_from_slice(&[10, 20, 30, 0]);
        dib.extend_from_slice(&[40, 50, 60, 0]);

        let png = encode_png_from_dib(&dib).expect("BI_RGB 32bpp 必须编码成功");
        let (w, h, rgba) = decode_to_rgba(&png).expect("自解码必须成功");
        assert_eq!((w, h), (2, 1));
        assert_eq!(
            &rgba[0..4],
            &[30, 20, 10, 255],
            "BGR → RGBA，alpha 强制不透明"
        );
        assert_eq!(&rgba[4..8], &[60, 50, 40, 255], "第二像素同样不透明");
    }

    #[test]
    fn fixture_png_to_dib_and_back() {
        // 独立夹具 PNG → DIB 头字段与像素布局断言 → 回编 PNG 解码像素一致
        let png = fixture_png();
        let dib = build_dib_from_png(&png).expect("构建必须成功");
        assert_eq!(&dib[0..4], &40u32.to_le_bytes(), "biSize = 40");
        assert_eq!(&dib[4..8], &2u32.to_le_bytes());
        assert_eq!(&dib[8..12], &2u32.to_le_bytes(), "正高 = 自下而上");
        assert_eq!(&dib[14..16], &32u16.to_le_bytes());
        assert_eq!(&dib[16..20], &BI_BITFIELDS.to_le_bytes());
        assert_eq!(&dib[40..44], &0x00FF_0000u32.to_le_bytes(), "R 掩码");
        assert_eq!(&dib[44..48], &0x0000_FF00u32.to_le_bytes(), "G 掩码");
        assert_eq!(&dib[48..52], &0x0000_00FFu32.to_le_bytes(), "B 掩码");
        // 像素区自下而上：底行（源 y=1）在前——BGRA 直通 alpha
        assert_eq!(&dib[52..56], &[110, 100, 90, 120]);
        assert_eq!(&dib[60..64], &[30, 20, 10, 40]);
        // 往返闭环：DIB → PNG → 解码像素与夹具一致
        let back = encode_png_from_dib(&dib).expect("回编必须成功");
        let (w, h, rgba) = decode_to_rgba(&back).expect("解码必须成功");
        assert_eq!((w, h), (2, 2));
        assert_eq!(&rgba[0..4], &[10, 20, 30, 40]);
        assert_eq!(&rgba[12..16], &[130, 140, 150, 160]);
    }

    #[test]
    fn build_dibv5_header_and_alpha() {
        let png = fixture_png();
        let v5 = build_dibv5_from_png(&png).expect("构建必须成功");
        assert_eq!(&v5[0..4], &124u32.to_le_bytes(), "biSize = 124");
        assert_eq!(&v5[16..20], &BI_BITFIELDS.to_le_bytes());
        assert_eq!(&v5[40..44], &0x00FF_0000u32.to_le_bytes(), "R 掩码");
        assert_eq!(&v5[52..56], &0xFF00_0000u32.to_le_bytes(), "alpha 掩码");
        assert_eq!(&v5[56..60], &LCS_SRGB.to_le_bytes(), "CSType = sRGB");
        assert_eq!(&v5[108..112], &LCS_GM_IMAGES.to_le_bytes(), "Intent");
        // 像素与 DIB 版同源（V5 头 124B 后起）
        let dib = build_dib_from_png(&png).expect("构建必须成功");
        assert_eq!(v5[124..], dib[52..], "像素数据同源");
    }

    #[test]
    fn unsupported_dib_variants_rejected() {
        let header = |bpp: u16, compression: u32| {
            let mut d = Vec::new();
            wr_u32(&mut d, 40);
            wr_u32(&mut d, 2);
            wr_u32(&mut d, 2);
            wr_u16(&mut d, 1);
            wr_u16(&mut d, bpp);
            wr_u32(&mut d, compression);
            d.resize(64, 0);
            d
        };
        // 16bpp / RLE 压缩 / 非规范掩码 / 零宽 —— 全部 UnsupportedFormat
        assert!(encode_png_from_dib(&header(16, BI_RGB)).is_err());
        assert!(encode_png_from_dib(&header(32, 1)).is_err());
        assert!(encode_png_from_dib(&header(8, BI_RGB)).is_err());
        let mut bad_mask = header(32, BI_BITFIELDS);
        bad_mask[40] = 0x0F; // 非规范 R 掩码
        assert!(encode_png_from_dib(&bad_mask).is_err());
    }

    // —— PL024.8b 文件分支（HDROP 纯逻辑面）——

    /// 独立证据夹具：image crate 直接编码 2×2 无损 BMP（像素精确，非 PNG 分支用）
    fn fixture_bmp() -> Vec<u8> {
        let mut img = image::RgbImage::new(2, 2);
        img.put_pixel(0, 0, image::Rgb([11, 22, 33]));
        img.put_pixel(1, 0, image::Rgb([44, 55, 66]));
        img.put_pixel(0, 1, image::Rgb([77, 88, 99]));
        img.put_pixel(1, 1, image::Rgb([111, 122, 133]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Bmp)
            .expect("BMP 夹具编码必须成功");
        out
    }

    /// 独立证据夹具：image crate 直接编码 2×2 JPEG（嗅探用，有损不比对像素）
    fn fixture_jpeg() -> Vec<u8> {
        let mut img = image::RgbImage::new(2, 2);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([(x * 100) as u8, (y * 100) as u8, 128]);
        }
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut out),
                image::ImageFormat::Jpeg,
            )
            .expect("JPEG 夹具编码必须成功");
        out
    }

    #[test]
    fn is_image_extension_truth_table() {
        for name in [
            "a.png",
            "B.JPG",
            "x.jpeg",
            "y.gif",
            "z.webp",
            "w.bmp",
            r"C:\dir.name\pic.PNG",
        ] {
            assert!(is_image_extension(name), "应识别为图像：{name}");
        }
        for name in ["a.txt", "noext", "a.", "", r"C:\dir.png\file"] {
            assert!(!is_image_extension(name), "不应识别为图像：{name}");
        }
    }

    #[test]
    fn source_file_limit_boundary() {
        assert!(source_file_within_limit(MAX_SOURCE_FILE_BYTES));
        assert!(!source_file_within_limit(MAX_SOURCE_FILE_BYTES + 1));
    }

    #[test]
    fn clipboard_payload_limit_boundary() {
        // FIX017.5 / N-4：PNG/CF_DIB 原始与编码结果 20MB 边界。
        assert!(clipboard_len_within_limit(0));
        assert!(clipboard_len_within_limit(MAX_CLIPBOARD_IMAGE_BYTES));
        assert!(!clipboard_len_within_limit(MAX_CLIPBOARD_IMAGE_BYTES + 1));
    }

    // —— PL025 格式嗅探 + CF_HDROP 数据块（纯逻辑面）——

    #[test]
    fn validate_image_bytes_sniffs_supported_formats() {
        // PNG/JPEG/BMP 嗅探通过；垃圾字节拒（UnsupportedFormat）
        assert!(validate_image_bytes(&fixture_png()).is_ok());
        assert!(validate_image_bytes(&fixture_bmp()).is_ok());
        assert!(validate_image_bytes(&fixture_jpeg()).is_ok());
        assert!(matches!(
            validate_image_bytes(b"definitely not an image"),
            Err(BubbleError::UnsupportedFormat)
        ));
    }

    #[test]
    fn prepare_captured_image_validates_once_and_small_has_no_preview() {
        // FIX016.2 / FIX017.12：捕获路径一次解码；小图不生成预览，坏字节仍严格拒绝。
        reset_prepare_decode_calls();
        assert!(prepare_captured_image(&fixture_png())
            .expect("合法小图必须通过")
            .is_none());
        assert_eq!(prepare_decode_calls(), 1, "合法图只允许一次完整解码");
        assert!(matches!(
            prepare_captured_image(b"<html>not an image</html>"),
            Err(BubbleError::UnsupportedFormat)
        ));
        assert_eq!(prepare_decode_calls(), 1, "格式嗅探失败不得解码");
    }

    #[test]
    fn prepare_captured_image_large_generates_preview() {
        // FIX016.2：宽超阈值时复用同一次解码生成预览，长边 ≤1600。
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            2001,
            1,
            image::Rgba([1, 2, 3, 255]),
        ))
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("大图夹具编码必须成功");
        reset_prepare_decode_calls();
        let preview = prepare_captured_image(&out)
            .expect("合法大图必须通过")
            .expect("大图必须生成预览");
        assert_eq!(prepare_decode_calls(), 1, "大图也只允许一次完整解码");
        let dims = image::ImageReader::new(std::io::Cursor::new(&preview))
            .with_guessed_format()
            .expect("预览格式必须可猜")
            .into_dimensions()
            .expect("预览尺寸必须可读");
        assert_eq!(dims.0, 1600);
        assert_eq!(dims.1, 1);
    }

    #[test]
    fn image_is_usable_requires_full_decode_and_png_idat() {
        assert!(image_is_usable(&fixture_png()));
        assert!(image_is_usable(&fixture_jpeg()));
        assert!(image_is_usable(&fixture_bmp()));

        // PNG 结构完整（IHDR + IEND）但没有非空 IDAT：魔数/尺寸检查会放过，完整判据必须拒。
        let mut no_idat = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        no_idat.extend_from_slice(&13u32.to_be_bytes());
        no_idat.extend_from_slice(b"IHDR");
        no_idat.extend_from_slice(&[0u8; 13]);
        no_idat.extend_from_slice(&[0u8; 4]);
        no_idat.extend_from_slice(&0u32.to_be_bytes());
        no_idat.extend_from_slice(b"IEND");
        no_idat.extend_from_slice(&[0u8; 4]);
        assert!(!image_is_usable(&no_idat), "无 IDAT 的 PNG 不可用");
        assert!(validate_image_bytes(&no_idat).is_err());

        let mut truncated_jpeg = fixture_jpeg();
        truncated_jpeg.truncate(truncated_jpeg.len() / 2);
        assert!(
            !image_is_usable(&truncated_jpeg),
            "截断 JPEG 必须完整解码失败"
        );

        assert!(!image_is_usable(b"<html>not an image</html>"));
    }

    #[test]
    fn png_payload_validation_rejects_truncated_header() {
        let png = fixture_png();
        assert!(png_payload_is_valid(&png));
        let mut signature_only = png.clone();
        signature_only.truncate(8);
        assert!(
            !png_payload_is_valid(&signature_only),
            "仅 PNG 签名/截断头部不得被当作可用载荷"
        );
        let mut truncated = png;
        let half = truncated.len() / 2;
        truncated.truncate(half);
        assert!(
            !png_payload_is_valid(&truncated),
            "截断 IDAT / 缺 IEND 的载荷不得被当作可用图片"
        );
    }

    #[test]
    fn image_extension_maps_supported_formats() {
        assert_eq!(image_extension(&fixture_png()), Some("png"));
        assert_eq!(image_extension(&fixture_bmp()), Some("bmp"));
        assert_eq!(image_extension(&fixture_jpeg()), Some("jpg"));
        assert_eq!(image_extension(b"definitely not an image"), None);
    }

    #[test]
    fn build_dropfiles_header_and_termination() {
        // DROPFILES 头 20 字节（pFiles=20/fWide=1）+ 路径宽字符 + 双 NUL 终止
        let p = std::path::Path::new("C:\\tmp\\a.png");
        let buf = build_dropfiles(&[p]);
        assert_eq!(&buf[0..4], &20u32.to_le_bytes(), "pFiles = 20");
        assert_eq!(&buf[16..20], &1i32.to_le_bytes(), "fWide = TRUE");
        assert_eq!(&buf[buf.len() - 4..], &[0u8, 0, 0, 0], "双 NUL 终止");
        let mut want = Vec::new();
        for u in "C:\\tmp\\a.png".encode_utf16() {
            want.extend_from_slice(&u.to_le_bytes());
        }
        assert!(
            buf.windows(want.len()).any(|w| w == want.as_slice()),
            "路径宽字符在数据块内"
        );
    }

    // —— PATCH002.71：像素构建器与 PNG 路径逐字节一致 ——

    #[test]
    fn pixel_builders_match_png_path() {
        let png = fixture_png();
        let (w, h, rgba) = decode_to_rgba(&png).expect("夹具必须可解");
        assert_eq!(
            build_dib_from_pixels(w, h, &rgba),
            build_dib_from_png(&png).expect("旧路径必须可用"),
            "CF_DIB 必须与旧 PNG 路径逐字节一致"
        );
        assert_eq!(
            build_dibv5_from_pixels(w, h, &rgba),
            build_dibv5_from_png(&png).expect("旧路径必须可用"),
            "CF_DIBV5 必须与旧 PNG 路径逐字节一致"
        );
    }
}
