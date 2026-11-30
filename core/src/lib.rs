//! SideInjector Rust core —— 通过 FFI 暴露给 SwiftUI App 调用。
//!
//! 五大能力：
//!   1. si_unzip_ipa  —— 解 IPA（zip）到目录
//!   2. si_inject_dylib —— 往主二进制插入 LC_LOAD_DYLIB（用 constructor 自动执行的 dylib）
//!   3. si_sign_bundle —— 用导入的开发证书重签整个 .app（apple-codesign 库，见 sign.rs）
//!   4. si_zip_ipa    —— 把 .app 目录重新打包成 IPA
//!   5. si_install_ipa —— 设备端安装（CoreDevice/RSD 链路，协议来自 idevice crate，见 install.rs）
//!
//! 所有函数返回 0 表示成功，-1 表示失败；失败原因通过日志回调吐出。
//!
//! 开源出处（署名）：
//!   - apple-codesign / apple-bundles —— indygreg/apple-platform-rs（MPL-2.0）→ sign.rs、logbridge.rs
//!   - idevice —— jkcoxson/idevice（MIT）→ install.rs、pair.rs
//!   - SideInstaller —— FrizzleM/SideInstaller（自定义许可，禁止商业使用，须署名）→
//!     pair.rs、InstallEngine.swift、PairingController.swift、Theme.swift、ContentView.swift
//!   完整说明见仓库根目录 THIRD_PARTY_NOTICES.md 与 README「代码出处与致谢」。

mod inject;
mod sign;
mod install;
mod rp;
mod ziputil;
mod pair;
mod bundle;
mod logbridge;
mod deb;
mod icon;

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};

/// 日志回调：`(消息, 级别)`。级别 0 = 重要（界面显示），1 = 细节（只进后台日志文件）。
type LogCb = extern "C" fn(*const c_char, c_int);
static mut LOG_CB: Option<LogCb> = None;

fn emit(msg: &str, level: c_int) {
    unsafe {
        if let Some(cb) = LOG_CB {
            if let Ok(c) = CString::new(msg) {
                cb(c.as_ptr(), level);
            }
        }
    }
}

/// **重要日志**：界面上会显示（阶段、汇总、自检、错误）。
pub(crate) fn log_msg(msg: &str) {
    emit(msg, 0);
}

/// **细节日志**：只写进后台日志文件（逐项进度、上游库内部输出、诊断细节），
/// 界面不显示 —— 否则一次签名上万行会把界面拖垮。
pub(crate) fn log_detail(msg: &str) {
    emit(msg, 1);
}

#[no_mangle]
pub extern "C" fn si_set_log_callback(cb: LogCb) {
    unsafe { LOG_CB = Some(cb); }
}

fn to_str(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(p).to_str().ok().map(|s| s.to_string()) }
}

#[no_mangle]
pub extern "C" fn si_unzip_ipa(ipa: *const c_char, out: *const c_char) -> c_int {
    let (Some(ipa), Some(out)) = (to_str(ipa), to_str(out)) else {
        log_msg("si_unzip_ipa: null argument");
        return -1;
    };
    match ziputil::unzip(std::path::Path::new(&ipa), std::path::Path::new(&out)) {
        Ok(_) => 0,
        Err(e) => {
            log_msg(&format!("unzip error: {e}"));
            -1
        }
    }
}

#[no_mangle]
pub extern "C" fn si_inject_dylib(
    app: *const c_char,
    dylib_src: *const c_char,
    dylib_name: *const c_char,
) -> c_int {
    let (Some(app), Some(src), Some(name)) =
        (to_str(app), to_str(dylib_src), to_str(dylib_name))
    else {
        log_msg("si_inject_dylib: null argument");
        return -1;
    };
    match inject::inject_dylib(
        std::path::Path::new(&app),
        std::path::Path::new(&src),
        &name,
    ) {
        Ok(_) => 0,
        Err(e) => {
            log_msg(&format!("inject error: {e}"));
            -1
        }
    }
}

/// 修改 .app 的 Info.plist：Bundle ID 与显示名（两者均为空则不做任何修改）。
#[no_mangle]
pub extern "C" fn si_set_bundle_info(
    app: *const c_char,
    bundle_id: *const c_char,
    display_name: *const c_char,
) -> c_int {
    let app = match to_str(app) {
        Some(s) => s,
        None => {
            log_msg("si_set_bundle_info: null app");
            return -1;
        }
    };
    let bundle_id = to_str(bundle_id);
    let display_name = to_str(display_name);
    match bundle::set_bundle_info(
        std::path::Path::new(&app),
        bundle_id.as_deref(),
        display_name.as_deref(),
    ) {
        Ok(_) => 0,
        Err(e) => {
            log_msg(&format!("set_bundle_info error: {e}"));
            -1
        }
    }
}

/// 读取 IPA 自带信息（**只读**，不解包、不改任何文件），返回 JSON：
/// `{"bundleId":"…","displayName":"…","extensionMismatch":["…"]}`；
/// 失败返回 null。Swift 侧用 `si_string_free` 释放。
///
/// 用途：首页把「当前值」作为**提示**展示（而不是填进输入框），并判断用户是否真的改过；
/// 同时在导入时就提示「这个包自带扩展 ID 前缀错配」（那种包不改就装不上）。
#[no_mangle]
pub extern "C" fn si_ipa_info(ipa: *const c_char) -> *mut c_char {
    let Some(ipa) = to_str(ipa) else {
        return std::ptr::null_mut();
    };
    match ziputil::ipa_info(std::path::Path::new(&ipa)) {
        Ok(info) => {
            let json = serde_json::json!({
                "bundleId": info.bundle_id,
                "displayName": info.display_name,
                "extensionMismatch": info.mismatched_extensions,
            })
            .to_string();
            match CString::new(json) {
                Ok(c) => c.into_raw(),
                Err(_) => std::ptr::null_mut(),
            }
        }
        Err(e) => {
            log_msg(&format!("读取 IPA 信息失败：{e}"));
            std::ptr::null_mut()
        }
    }
}

/// **显式**把嵌套扩展的 Bundle ID 对齐到主 App（修复第三方改包自带的错配）。
///
/// 只有用户主动勾选「同步嵌套扩展 Bundle ID」时才会调用 —— 改扩展 ID 属于产物语义变更
/// （见 bundle::sync_extension_ids 的说明），不做自动触发。
#[no_mangle]
pub extern "C" fn si_sync_extension_ids(app: *const c_char) -> c_int {
    let Some(app) = to_str(app) else {
        log_msg("si_sync_extension_ids: null app");
        return -1;
    };
    match bundle::sync_extension_ids(std::path::Path::new(&app)) {
        Ok(n) => {
            log_msg(&format!("嵌套扩展 Bundle ID 同步：共改写 {n} 个"));
            0
        }
        Err(e) => {
            log_msg(&format!("sync_extension_ids error: {e}"));
            -1
        }
    }
}

#[no_mangle]
pub extern "C" fn si_sign_bundle(
    app: *const c_char,
    p12: *const c_char,
    p12_password: *const c_char,
    prov: *const c_char,
    team_id: *const c_char,
) -> c_int {
    let app = match to_str(app) {
        Some(s) => s,
        None => {
            log_msg("si_sign_bundle: null app path");
            return -1;
        }
    };
    let p12 = to_str(p12);
    let pw = to_str(p12_password).unwrap_or_default();
    let prov = to_str(prov);
    let team = to_str(team_id);
    // 打开 apple-codesign / apple-bundles 的内部日志（它们的 IO 错误不带路径）。
    logbridge::init();
    match sign::sign_bundle(
        std::path::Path::new(&app),
        p12.as_deref(),
        &pw,
        prov.as_deref(),
        team.as_deref(),
    ) {
        Ok(_) => 0,
        Err(e) => {
            // 用 {:#} 打印完整错误链（上下文 + 根因），便于定位是哪个文件缺失。
            log_msg(&format!("sign error: {e:#}"));
            -1
        }
    }
}

#[no_mangle]
pub extern "C" fn si_zip_ipa(dir: *const c_char, out: *const c_char) -> c_int {
    let (Some(dir), Some(out)) = (to_str(dir), to_str(out)) else {
        log_msg("si_zip_ipa: null argument");
        return -1;
    };
    match ziputil::zip_dir(std::path::Path::new(&dir), std::path::Path::new(&out)) {
        Ok(_) => 0,
        Err(e) => {
            log_msg(&format!("zip error: {e}"));
            -1
        }
    }
}

#[no_mangle]
pub extern "C" fn si_install_ipa(ipa: *const c_char, pairing: *const c_char) -> c_int {
    let Some(ipa) = to_str(ipa) else {
        log_msg("si_install_ipa: null path");
        return -1;
    };
    // 打开库内部日志（log + tracing）——安装链路里要看 idevice 的告警。
    logbridge::init();
    // 配对文件可选：经典通路（lockdownd + 配对记录）需要它，RSD 通路不需要。
    let pairing = to_str(pairing);
    install::install_ipa(
        std::path::Path::new(&ipa),
        pairing.as_deref().map(std::path::Path::new),
        install::InstallPolicy::Ask, "", "",
    )
}

/// 0=成功，1=同 Bundle ID 待选择，-1=失败。策略：0=询问，1=覆盖，2=卸载重装。
#[no_mangle]
pub extern "C" fn si_install_ipa_with_policy(
    ipa: *const c_char,
    pairing: *const c_char,
    policy: c_int,
    own_bundle_id: *const c_char,
    expected_bundle_id: *const c_char,
) -> c_int {
    let Some(ipa) = to_str(ipa) else { return -1; };
    let Ok(policy) = install::InstallPolicy::from_raw(policy) else { return -1; };
    let pairing = to_str(pairing);
    logbridge::init();
    install::install_ipa(
        std::path::Path::new(&ipa),
        pairing.as_deref().map(std::path::Path::new),
        policy,
        &to_str(own_bundle_id).unwrap_or_default(),
        &to_str(expected_bundle_id).unwrap_or_default(),
    )
}

/// 本次安装的冲突信息或错误 JSON；调用方通过 si_string_free 释放。
#[no_mangle]
pub extern "C" fn si_install_result() -> *mut c_char {
    install::result_json()
        .and_then(|s| CString::new(s).ok())
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

/// 安装进度：-1=未开始/失败，0..100=进行中，100=完成。Swift 侧轮询它更新 UI。
#[no_mangle]
pub extern "C" fn si_install_progress() -> c_int {
    install::install_percent()
}

/// 释放由 core 分配并返回给 Swift 的 C 字符串。
#[no_mangle]
pub extern "C" fn si_string_free(p: *mut c_char) {
    if !p.is_null() {
        unsafe { drop(CString::from_raw(p)); }
    }
}

/// 替换 .app 的桌面图标。0=成功，-1=失败。
#[no_mangle]
pub extern "C" fn si_set_app_icon(
    app: *const c_char,
    image_path: *const c_char,
) -> c_int {
    let (Some(app), Some(img)) = (to_str(app), to_str(image_path)) else {
        log_msg("si_set_app_icon: null argument");
        return -1;
    };
    match icon::set_app_icon(std::path::Path::new(&app), std::path::Path::new(&img)) {
        Ok(_) => 0,
        Err(e) => {
            log_msg(&format!("图标替换失败：{e:#}"));
            -1
        }
    }
}

/// 从 `.deb` 里提取可注入的 dylib 到 `out_dir`。
/// 成功返回 JSON 数组（提取后的绝对路径列表），失败返回 `null`。
/// 调用方用 `si_string_free` 释放返回的字符串。
///
/// 用途：首页选 `.deb` 后把里面的 tweak dylib 抽出来，当作普通 dylib 走现有注入链路，
/// 避免在 Swift 侧重新实现 ar/gzip/tar 解析。
#[no_mangle]
pub extern "C" fn si_extract_dylibs_from_deb(
    deb: *const c_char,
    out_dir: *const c_char,
) -> *mut c_char {
    let (Some(deb_path), Some(out)) = (to_str(deb), to_str(out_dir)) else {
        log_msg("si_extract_dylibs_from_deb: null argument");
        return std::ptr::null_mut();
    };
    match crate::deb::extract_dylibs(std::path::Path::new(&deb_path), std::path::Path::new(&out)) {
        Ok(files) => {
            let strs: Vec<String> = files.iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            let json = serde_json::to_string(&strs).unwrap_or_default();
            CString::new(json).map(CString::into_raw).unwrap_or(std::ptr::null_mut())
        }
        Err(e) => {
            log_msg(&format!("deb 提取失败：{e:#}"));
            std::ptr::null_mut()
        }
    }
}
