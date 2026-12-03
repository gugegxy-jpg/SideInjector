//! `.deb` 文件解析（dpkg-deb 归档）—— 从中提取可注入的 dylib。
//!
//! `.deb` 是 `ar` 容器，里面通常有三个成员：
//!   - `debian-binary/`   —— 版本号（`2.0\n`）
//!   - `control.tar.*`    —— 元数据（control / md5sums 等）
//!   - `data.tar.*`       —— 真正的文件树
//! 其中 `data.tar.*` 的 `*` 一般是 `.gz`（iOS 越境社区 Sileo / Cydia 仓库最常见），
//! 也有 `.xz` / `.zst` / 未压缩的形式。本模块支持 gz 与 uncompressed；
//! 遇到其它压缩格式会明确报「暂不支持」，而不是当没找到。
//!
//! iOS tweak 的 dylib 通常位于 `data.tar` 中的下列前缀之一：
//!   - `var/jb/usr/lib/*.dylib`   —— rootless（procursus / Sileo 现代包）
//!   - `usr/lib/*.dylib`          —— rootful（老 Cydia 包）
//!   - `Library/MobileSubstrate/DynamicLibraries/*.dylib` —— 传统 Substrate 布局
//! 我们只提取这些路径下的 `*.dylib`（`.so` 也接受，兼容部分工具型包），
//! 其它文件（资源、plist、launchd 配置等）对注入无用，直接跳过。

use crate::log_msg;
use anyhow::{bail, Context, Result};
use flate2::read::GzDecoder;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// ar 全局魔数（Debian 变体）：`!<arch>\n`。
const AR_MAGIC: &[u8] = b"!<arch>\n";
/// ar 每条头固定 60 字节：name(16) mtime(12) uid(6) gid(6) mode(8) size(10) fmag(2)。
const AR_HEADER_LEN: usize = 60;
/// ar 成员头结尾的两字节校验（`` `\n ``）。
const AR_HEADER_FMAG: &[u8] = b"`\n";

/// 一条 ar 成员（name + 数据切片）。
struct ArMember<'a> {
    name: &'a str,
    data: &'a [u8],
}

/// 解析 ar 容器，返回按出现顺序排列的成员。
///
/// 只做「够用」的实现：不处理 Debian 长文件名扩展表（`//`），因为 iOS tweak 的
/// `control.tar.gz` / `data.tar.gz` 都是短名字，落在 16 字节槽里刚好；BSD `#1/`
/// 长名同理不需要。真遇到不认识的形态直接失败并把成员名打到日志，便于定位。
fn parse_ar(bytes: &[u8]) -> Result<Vec<ArMember<'_>>> {
    if !bytes.starts_with(AR_MAGIC) {
        bail!("不是 ar 容器（魔数不匹配），可能不是有效的 .deb 文件");
    }
    let mut off = AR_MAGIC.len();
    let mut out = Vec::new();
    while off + AR_HEADER_LEN <= bytes.len() {
        let hdr = &bytes[off..off + AR_HEADER_LEN];
        if &hdr[AR_HEADER_LEN - 2..] != AR_HEADER_FMAG {
            bail!("ar 成员头结尾校验失败（offset={off}）");
        }
        let field = |s: usize, e: usize| std::str::from_utf8(&hdr[s..e]).unwrap_or("").trim();
        let raw_name = field(0, 16);
        let size_str = field(48, 58);
        let size: usize = size_str
            .parse()
            .with_context(|| format!("ar 成员大小非法：{size_str:?}"))?;
        let data_start = off + AR_HEADER_LEN;
        let data_end = data_start
            .checked_add(size)
            .context("ar 成员大小溢出")?;
        if data_end > bytes.len() {
            bail!("ar 成员数据越界：声明 {size} 字节，实际只剩 {}", bytes.len() - data_start);
        }
        // Debian ar 命名约定：名字以 `/` 结尾；BSD 变体可能带 `#1/` 前缀（这里不支持，报错更清晰）。
        let name = if let Some(stripped) = raw_name.strip_suffix('/') {
            stripped
        } else if raw_name.starts_with("#1/") {
            bail!("暂不支持 BSD 风格长文件名 ar 成员（{raw_name}）");
        } else {
            raw_name
        };
        out.push(ArMember { name, data: &bytes[data_start..data_end] });
        // 数据段末尾按 2 字节对齐；下一个头部从对齐后的位置开始。
        let mut next = data_end;
        if next % 2 == 1 {
            next += 1;
        }
        if next > bytes.len() {
            next = bytes.len();
        }
        off = next;
    }
    // 尾部残留（一般是一两个换行 padding）忽略；但如果剩下的明显是下一条头，说明解析提前退出。
    let tail = bytes.len() - off;
    if tail > 2 {
        bail!("ar 尾部有 {tail} 字节未解析，容器可能已损坏");
    }
    Ok(out)
}

/// 判断 tar 内条目路径是否是「要提取的 dylib」。
///
/// 只认 iOS tweak 常见的三个安装前缀，避免把依赖库（比如 `usr/lib/libfoo.dylib`）
/// 或者 framework 内部片段也一并塞进注入列表 —— 那些不是给 LC_LOAD_DYLIB 用的。
fn is_tweak_dylib(rel: &str) -> bool {
    // 去掉 tar 路径常带的 `./` 前缀。
    let rel = rel.strip_prefix("./").unwrap_or(rel);
    let file = rel.rsplit('/').next().unwrap_or("");
    let lower = file.to_ascii_lowercase();
    if !(lower.ends_with(".dylib") || lower.ends_with(".so")) {
        return false;
    }
    rel.starts_with("var/jb/usr/lib/")
        || rel.starts_with("usr/lib/")
        || rel.starts_with("Library/MobileSubstrate/DynamicLibraries/")
}

/// 从 `data.tar.*` 的原始字节里判断压缩格式，返回解压后的读取器。
///
/// 目前支持 `.gz` 和未压缩 tar；其它格式（xz/zst）返回明确错误。
/// 生命周期：返回的读取器借用 `raw`，由调用方保证 `raw` 在读取期间存活。
fn open_data_tar<'a>(name: &str, raw: &'a [u8]) -> Result<Box<dyn Read + 'a>> {
    if name.ends_with(".gz") || name.ends_with(".gzip") {
        let d = GzDecoder::new(raw);
        return Ok(Box::new(d));
    }
    if name.ends_with(".tar") {
        return Ok(Box::new(raw));
    }
    if name.ends_with(".xz") {
        bail!("暂不支持 data.tar.xz 压缩格式的 deb，请用 dpkg-deb -Zgzip 重新打包");
    }
    if name.ends_with(".zst") {
        bail!("暂不支持 data.tar.zst 压缩格式的 deb，请用 dpkg-deb -Zgzip 重新打包");
    }
    bail!("无法识别 data.tar 的压缩格式：{name}");
}

/// 从 `.deb` 提取所有可注入的 dylib 到 `out_dir`，返回它们的绝对路径（按 deb 内出现顺序）。
///
/// 只做提取，不做注入；调用方拿到路径列表后按现有 dylib 流程注入即可。
/// 若同名文件已存在于 `out_dir`，会自动追加 `-2`、`-3` 后缀避免互相覆盖。
pub fn extract_dylibs(deb: &Path, out_dir: &Path) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(out_dir)
        .with_context(|| format!("创建 deb 输出目录失败：{}", out_dir.display()))?;
    let bytes = fs::read(deb)
        .with_context(|| format!("读取 deb 失败：{}", deb.display()))?;
    let members = parse_ar(&bytes).context("解析 .deb（ar 容器）失败")?;
    let data = members
        .iter()
        .find(|m| m.name.starts_with("data.tar"))
        .with_context(|| {
            let names: Vec<_> = members.iter().map(|m| m.name).collect();
            format!(".deb 内未找到 data.tar.*（可见成员：{names:?}）")
        })?;
    log_msg(&format!(
        "deb: {} → data 成员 {}（{} 字节）",
        deb.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
        data.name,
        data.data.len()
    ));

    let reader = open_data_tar(data.name, data.data)
        .context("解压 .deb 的 data.tar 失败")?;
    let mut archive = tar::Archive::new(reader);

    let mut extracted: Vec<PathBuf> = Vec::new();
    let mut used_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let entries = archive.entries().context("读取 data.tar 条目失败")?;
    let mut skipped = 0usize;
    for entry in entries {
        let mut entry = match entry {
            Ok(e) => e,
            Err(e) => {
                log_msg(&format!("deb: 跳过损坏的 tar 条目：{e}"));
                continue;
            }
        };
        let path = match entry.path() {
            Ok(p) => p.to_path_buf(),
            Err(_) => continue,
        };
        let rel = path.to_string_lossy().replace('\\', "/");
        if !is_tweak_dylib(&rel) {
            skipped += 1;
            continue;
        }
        // 只接受普通文件（tar 里可能是符号链接指向 dylib，我们不解析目标）。
        if !entry.header().entry_type().is_file() {
            skipped += 1;
            continue;
        }
        let stem = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if stem.is_empty() {
            continue;
        }
        let unique = unique_file_name(&stem, &mut used_names);
        let dest = out_dir.join(&unique);
        let mut outf = fs::File::create(&dest)
            .with_context(|| format!("创建提取文件失败：{}", dest.display()))?;
        std::io::copy(&mut entry, &mut outf)
            .with_context(|| format!("写入 {unique} 失败"))?;
        log_msg(&format!("deb: 提取 dylib → {unique}（源路径 {rel}）"));
        extracted.push(dest);
    }
    if extracted.is_empty() {
        bail!(
            ".deb 中未找到可注入的 dylib（跳过 {skipped} 个非 tweak 条目）；\
             预期路径：var/jb/usr/lib/*.dylib 或 usr/lib/*.dylib 或 \
             Library/MobileSubstrate/DynamicLibraries/*.dylib"
        );
    }
    log_msg(&format!(
        "deb: 共提取 {} 个 dylib，跳过 {skipped} 个非 tweak 条目",
        extracted.len()
    ));
    Ok(extracted)
}

/// 已有重名时追加 `-2`、`-3`……保持 `.dylib` / `.so` 后缀不变。
fn unique_file_name(name: &str, used: &mut std::collections::HashSet<String>) -> String {
    if used.insert(name.to_string()) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let mut i = 2;
    loop {
        let candidate = format!("{stem}-{i}{ext}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_tweak_dylib_paths() {
        assert!(is_tweak_dylib("./var/jb/usr/lib/Foo.dylib"));
        assert!(is_tweak_dylib("usr/lib/Bar.dylib"));
        assert!(is_tweak_dylib("Library/MobileSubstrate/DynamicLibraries/Baz.dylib"));
        assert!(is_tweak_dylib("usr/lib/Qux.so"));
    }

    #[test]
    fn rejects_non_dylib_or_wrong_prefix() {
        assert!(!is_tweak_dylib("usr/lib/libdependency.dylib.plist"));
        assert!(!is_tweak_dylib("./DEBIAN/control"));
        assert!(!is_tweak_dylib("./Applications/Foo.app/Foo"));
        // 只写文件名不算 tweak 目录。
        assert!(!is_tweak_dylib("Foo.dylib"));
        // 目录前缀必须完整（防止 usr/libfoo/ 之类被误认）。
        assert!(!is_tweak_dylib("usr/library/Foo.dylib"));
    }

    #[test]
    fn unique_name_preserves_extension() {
        let mut used = std::collections::HashSet::new();
        assert_eq!(unique_file_name("Foo.dylib", &mut used), "Foo.dylib");
        assert_eq!(unique_file_name("Foo.dylib", &mut used), "Foo-2.dylib");
        assert_eq!(unique_file_name("Foo.dylib", &mut used), "Foo-3.dylib");
        assert_eq!(unique_file_name("Bar.so", &mut used), "Bar.so");
        assert_eq!(unique_file_name("Bar.so", &mut used), "Bar-2.so");
    }

    /// 手工构造最小可用的 ar 容器 + 空 gzip data.tar，验证 ar 解析器不崩。
    #[test]
    fn parses_minimal_ar_container() {
        // 空 gzip：gzip 头 10 字节 + deflate 空块 + CRC/size。
        let empty_gz: &[u8] = &[
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0x03, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let mut buf: Vec<u8> = Vec::new();
        buf.extend_from_slice(AR_MAGIC);
        let name = format!("{:<16}", "data.tar.gz/");
        let hdr = format!(
            "{}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
            name, "0", "0", "0", "100644", empty_gz.len()
        );
        assert_eq!(hdr.len(), AR_HEADER_LEN, "构造的头必须刚好 60 字节");
        buf.extend_from_slice(hdr.as_bytes());
        buf.extend_from_slice(empty_gz);
        if buf.len() % 2 == 1 {
            buf.push(b'\n');
        }
        let members = parse_ar(&buf).expect("ar 解析应成功");
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].name, "data.tar.gz");
        assert_eq!(members[0].data.len(), empty_gz.len());
    }
}
