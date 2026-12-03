//! 替换 IPA 内 .app 的桌面图标（App Icon）。
//!
//! 原理：
//!   1. 删除 `Assets.car`（编译后的资源目录，优先级高于散图，留着它 iOS 不会看我们的文件）。
//!   2. 把用户提供的图片裁成正方形 → 缩放为 iOS 全量标准尺寸 → 写入 .app 根目录。
//!   3. 改写 Info.plist 的 `CFBundleIcons` → `CFBundlePrimaryIcon` → `CFBundleIconFiles`，
//!      删掉 `CFBundleIconName`（这个键指向 Assets.car 里的图标集名称）。
//!
//! iOS 自动按 @2x / @3x / ~ipad 后缀选择正确分辨率。
//! 支持的输入格式：PNG、JPEG（通过 `image` crate 的 `png` + `jpeg` 特性）。

use crate::log_msg;
use anyhow::{Context, Result};
use image::imageops::FilterType;
use image::DynamicImage;
use plist::{Dictionary, Value};
use std::fs;
use std::io::Cursor;
use std::path::Path;

/// (文件名不含后缀, 实际像素尺寸)。
/// iOS 的 `CFBundleIconFiles` 只列不带 @2x/@3x/~ipad 与扩展名的基础名，
/// 系统自行匹配最佳分辨率的散图。
const ICON_SIZES: &[(&str, &str, u32)] = &[
    // (base_name, file_suffix, pixel_size)
    ("AppIcon60x60", "@2x", 120),
    ("AppIcon60x60", "@3x", 180),
    ("AppIcon76x76", "", 76),
    ("AppIcon76x76", "@2x~ipad", 152),
    ("AppIcon83.5x83.5", "@2x~ipad", 167),
    ("AppIcon40x40", "@2x", 80),
    ("AppIcon40x40", "@3x", 120),
    ("AppIcon29x29", "@2x", 58),
    ("AppIcon29x29", "@3x", 87),
    ("AppIcon20x20", "@2x", 40),
    ("AppIcon20x20", "@3x", 60),
];

/// 用 `image_path` 指向的图片替换 `app_dir`（.app）的桌面图标。
///
/// - 图片被裁成正方形（取短边中心区域）后按比例缩放到每个目标尺寸；
/// - 写入 .app 根目录的 PNG 文件；
/// - 更新 Info.plist 的 CFBundleIcons；
/// - 删除 Assets.car（若存在），让 iOS 使用我们的散图。
pub fn set_app_icon(app_dir: &Path, image_path: &Path) -> Result<()> {
    if !app_dir.is_dir() {
        anyhow::bail!("未找到 .app 目录：{}", app_dir.display());
    }
    let img = image::open(image_path)
        .with_context(|| format!("无法打开图标图片：{}", image_path.display()))?;
    let square = crop_to_square(&img);
    log_msg(&format!(
        "图标替换：原图 {}×{} → 裁切正方形 {}×{}",
        img.width(), img.height(), square.width(), square.height()
    ));

    // 收集 CFBundleIconFiles 中需要的「基础名」（去重）。
    let mut base_names: Vec<&str> = Vec::new();
    for (base, suffix, size) in ICON_SIZES {
        let filename = format!("{base}{suffix}.png");
        let dest = app_dir.join(&filename);
        let resized = square.resize_exact(*size, *size, FilterType::Lanczos3);
        // 用 write_to 编码到内存再落盘：DynamicImage 在 image 0.25 没有 save_with_format，
        // write_to（Write + Seek）是稳定 API，同时避免依赖文件扩展名推断格式。
        let mut png_bytes = Vec::new();
        resized
            .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .with_context(|| format!("编码图标 PNG 失败：{size}×{size}"))?;
        fs::write(&dest, &png_bytes)
            .with_context(|| format!("写入图标失败：{}", dest.display()))?;
        if !base_names.contains(base) {
            base_names.push(base);
        }
    }
    log_msg(&format!(
        "图标替换：写入 {} 个尺寸（{}）",
        ICON_SIZES.len(),
        base_names.join(", ")
    ));

    // 删除 Assets.car，避免它覆盖散图。
    let car = app_dir.join("Assets.car");
    if car.exists() {
        fs::remove_file(&car).context("删除 Assets.car 失败")?;
        log_msg("已删除 Assets.car（避免覆盖自定义图标）");
    }

    // 修改 Info.plist 的 CFBundleIcons。
    update_plist_icons(app_dir, &base_names)?;

    Ok(())
}

/// 裁成正方形：取图片中心短边区域。
fn crop_to_square(img: &DynamicImage) -> DynamicImage {
    let (w, h) = (img.width(), img.height());
    if w == h {
        return img.clone();
    }
    let side = w.min(h);
    let x = (w - side) / 2;
    let y = (h - side) / 2;
    img.crop_imm(x, y, side, side)
}

/// 更新 Info.plist 的 CFBundleIcons → CFBundlePrimaryIcon → CFBundleIconFiles。
/// 同时删除 CFBundleIconName（指向 Assets.car 的引用）。
fn update_plist_icons(app_dir: &Path, base_names: &[&str]) -> Result<()> {
    let plist_path = app_dir.join("Info.plist");
    let data = fs::read(&plist_path)
        .with_context(|| format!("读取 Info.plist 失败：{}", plist_path.display()))?;
    let is_binary = data.starts_with(b"bplist00");
    let mut value: Value = plist::from_bytes(&data).context("解析 Info.plist 失败")?;
    let dict = value
        .as_dictionary_mut()
        .ok_or_else(|| anyhow::anyhow!("Info.plist 顶层不是字典"))?;

    // 删除 CFBundleIconName（这是 asset catalog 编译后的引用名）。
    dict.remove("CFBundleIconName");

    // 构建 CFBundleIcons → CFBundlePrimaryIcon → CFBundleIconFiles 数组。
    // 不写 CFBundleIconName：那是 asset catalog 编译后的引用名，我们没有 catalog。
    let icon_files: Vec<Value> = base_names
        .iter()
        .map(|n| Value::String(n.to_string()))
        .collect();
    let mut primary = Dictionary::new();
    primary.insert("CFBundleIconFiles".to_string(), Value::Array(icon_files));
    let mut icons = Dictionary::new();
    icons.insert("CFBundlePrimaryIcon".to_string(), Value::Dictionary(primary));
    dict.insert("CFBundleIcons".to_string(), Value::Dictionary(icons));

    // iPad 独立图标（iOS 9+ 可单独指定，这里跟 iPhone 一样）。
    let mut icons_ipad = Dictionary::new();
    icons_ipad.insert(
        "CFBundlePrimaryIcon".to_string(),
        Value::Dictionary({
            let mut p = Dictionary::new();
            p.insert("CFBundleIconFiles".to_string(), {
                let files: Vec<Value> = base_names
                    .iter()
                    .map(|n| Value::String(n.to_string()))
                    .collect();
                Value::Array(files)
            });
            p
        }),
    );
    dict.insert("CFBundleIcons~ipad".to_string(), Value::Dictionary(icons_ipad));

    // 写回原格式（二进制 plist 保持二进制，XML 保持 XML）。
    let mut out = Vec::new();
    if is_binary {
        plist::to_writer_binary(&mut out, &value)?;
    } else {
        plist::to_writer_xml(&mut out, &value)?;
    }
    fs::write(&plist_path, &out)
        .with_context(|| format!("写入 Info.plist 失败：{}", plist_path.display()))?;
    log_msg("Info.plist CFBundleIcons 已更新");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_sizes_cover_required() {
        // 确保有 120/180/152/167 这些核心尺寸（iPhone/iPad 主屏 + App Store）。
        let sizes: Vec<u32> = ICON_SIZES.iter().map(|(_, _, s)| *s).collect();
        assert!(sizes.contains(&120));
        assert!(sizes.contains(&180));
        assert!(sizes.contains(&152));
        assert!(sizes.contains(&167));
    }

    #[test]
    fn crop_square_non_square() {
        let img = DynamicImage::new_rgb8(200, 100);
        let sq = crop_to_square(&img);
        assert_eq!(sq.width(), 100);
        assert_eq!(sq.height(), 100);
    }

    #[test]
    fn crop_square_already_square() {
        let img = DynamicImage::new_rgb8(512, 512);
        let sq = crop_to_square(&img);
        assert_eq!(sq.width(), 512);
        assert_eq!(sq.height(), 512);
    }
}
