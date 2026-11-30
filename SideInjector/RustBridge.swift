import Foundation

// 与 Rust core 的 FFI 对应（函数名即 Rust 的 #[no_mangle] 符号）
/// 日志回调：(消息, 级别)。级别 0 = 重要（界面显示），1 = 细节（只进后台日志文件）。
@_silgen_name("si_set_log_callback")
func si_set_log_callback(_ cb: @escaping @convention(c) (UnsafePointer<CChar>, Int32) -> Void)

@_silgen_name("si_unzip_ipa")
func si_unzip_ipa(_ ipa: UnsafePointer<CChar>, _ out: UnsafePointer<CChar>) -> Int32

@_silgen_name("si_inject_dylib")
func si_inject_dylib(_ app: UnsafePointer<CChar>, _ src: UnsafePointer<CChar>, _ name: UnsafePointer<CChar>) -> Int32

@_silgen_name("si_extract_dylibs_from_deb")
func si_extract_dylibs_from_deb(_ deb: UnsafePointer<CChar>, _ outDir: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>?

@_silgen_name("si_set_app_icon")
func si_set_app_icon(_ app: UnsafePointer<CChar>, _ imagePath: UnsafePointer<CChar>) -> Int32

@_silgen_name("si_sign_bundle")
func si_sign_bundle(_ app: UnsafePointer<CChar>, _ p12: UnsafePointer<CChar>?, _ pw: UnsafePointer<CChar>, _ prov: UnsafePointer<CChar>?, _ team: UnsafePointer<CChar>?) -> Int32

@_silgen_name("si_zip_ipa")
func si_zip_ipa(_ dir: UnsafePointer<CChar>, _ out: UnsafePointer<CChar>) -> Int32

@_silgen_name("si_set_bundle_info")
func si_set_bundle_info(_ app: UnsafePointer<CChar>, _ bundleId: UnsafePointer<CChar>?, _ displayName: UnsafePointer<CChar>?) -> Int32

@_silgen_name("si_ipa_info")
func si_ipa_info(_ ipa: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>?

@_silgen_name("si_sync_extension_ids")
func si_sync_extension_ids(_ app: UnsafePointer<CChar>) -> Int32

@_silgen_name("si_install_ipa")
func si_install_ipa(_ ipa: UnsafePointer<CChar>, _ pairing: UnsafePointer<CChar>?) -> Int32

@_silgen_name("si_install_ipa_with_policy")
func si_install_ipa_with_policy(_ ipa: UnsafePointer<CChar>, _ pairing: UnsafePointer<CChar>?, _ policy: Int32,
                                _ ownBundleId: UnsafePointer<CChar>, _ expectedBundleId: UnsafePointer<CChar>) -> Int32

@_silgen_name("si_install_result")
func si_install_result() -> UnsafeMutablePointer<CChar>?

@_silgen_name("si_install_progress")
func si_install_progress() -> Int32

@_silgen_name("si_pairing_start")
func si_pairing_start(_ outPath: UnsafePointer<CChar>) -> Int32

@_silgen_name("si_pairing_status")
func si_pairing_status() -> Int32

@_silgen_name("si_pairing_service_port")
func si_pairing_service_port() -> Int32

@_silgen_name("si_pairing_service_identifier")
func si_pairing_service_identifier() -> UnsafePointer<CChar>?

@_silgen_name("si_pairing_txt_json")
func si_pairing_txt_json() -> UnsafePointer<CChar>?

@_silgen_name("si_pairing_pin")
func si_pairing_pin() -> UnsafePointer<CChar>?

@_silgen_name("si_pairing_device_name")
func si_pairing_device_name() -> UnsafePointer<CChar>?

@_silgen_name("si_pairing_error")
func si_pairing_error() -> UnsafePointer<CChar>?

@_silgen_name("si_string_free")
func si_string_free(_ p: UnsafeMutablePointer<CChar>?)

final class RustBridge {
    static let shared = RustBridge()
    private var logCb: (@convention(c) (UnsafePointer<CChar>, Int32) -> Void)?

    private init() {
        let cb: @convention(c) (UnsafePointer<CChar>, Int32) -> Void = { ptr, level in
            if let s = String(validatingUTF8: ptr) {
                // level 0 = 重要（界面显示）；1 = 细节（只进后台日志文件，界面不显示）。
                if level == 0 {
                    LogStore.shared.append(s)
                } else {
                    LogStore.shared.appendDetail(s)
                }
            }
        }
        logCb = cb
        si_set_log_callback(cb)
    }

    func unzip(ipa: String, out: String) -> Int32 {
        ipa.withCString { a in out.withCString { o in si_unzip_ipa(a, o) } }
    }

    func inject(app: String, dylib src: String, name: String) -> Int32 {
        app.withCString { a in src.withCString { s in name.withCString { n in si_inject_dylib(a, s, n) } } }
    }

    /// 从 `.deb` 提取可注入的 dylib 到 `outDir`，返回提取后的绝对路径列表（失败为 nil）。
    ///
    /// `deb` 内部实现：ar 容器 → data.tar.gz → 按 iOS tweak 布局（var/jb/usr/lib/，usr/lib/，
    /// Library/MobileSubstrate/DynamicLibraries/）挑出 .dylib / .so。只处理 gzip，xz/zst 会回错误日志。
    func extractDylibsFromDeb(deb: String, outDir: String) -> [String]? {
        guard let p = deb.withCString({ d in
            outDir.withCString({ o in si_extract_dylibs_from_deb(d, o) })
        }) else { return nil }
        defer { si_string_free(p) }
        let json = String(cString: p)
        guard let data = json.data(using: .utf8),
              let arr = (try? JSONSerialization.jsonObject(with: data)) as? [String] else { return [] }
        return arr
    }

    func sign(app: String, p12: String?, pw: String, prov: String?, team: String) -> Int32 {
        app.withCString { a in
            pw.withCString { w in
                team.withCString { t in
                    // 空字符串视为未选择，传 NULL 让 Rust 给出明确的「缺少证书/描述文件」报错，
                    // 而不是 fs::read("") 报出误导性的 “no such file or directory”。
                    if let p = p12, !p.isEmpty {
                        return p.withCString { pc in
                            if let pr = prov, !pr.isEmpty {
                                return pr.withCString { prc in si_sign_bundle(a, pc, w, prc, t) }
                            }
                            return si_sign_bundle(a, pc, w, nil, t)
                        }
                    } else if let pr = prov, !pr.isEmpty {
                        return pr.withCString { prc in si_sign_bundle(a, nil, w, prc, t) }
                    } else {
                        return si_sign_bundle(a, nil, w, nil, t)
                    }
                }
            }
        }
    }

    func zip(dir: String, out: String) -> Int32 {
        dir.withCString { d in out.withCString { o in si_zip_ipa(d, o) } }
    }

    func setBundleInfo(app: String, bundleId: String, displayName: String) -> Int32 {
        app.withCString { a in
            bundleId.withCString { b in
                displayName.withCString { d in si_set_bundle_info(a, b, d) }
            }
        }
    }

    /// 读取 IPA 自带信息（JSON：bundleId / displayName / extensionMismatch）。
    /// **只读**：不解包、不改任何文件；只读 zip 的中央目录与两个极小的 Info.plist。
    /// 注意：解析成本 ∝ 条目数，调用方应放到后台线程（见 Model.refreshIpaInfo）。
    func ipaInfo(ipa: String) -> String? {
        guard let p = ipa.withCString({ si_ipa_info($0) }) else { return nil }
        defer { si_string_free(p) }
        return String(cString: p)
    }

    /// **显式**把嵌套扩展的 Bundle ID 对齐到主 App（修复第三方改包自带的错配）。
    /// 只有用户主动勾选「同步嵌套扩展 Bundle ID」时才应调用。
    func syncExtensionIDs(app: String) -> Int32 {
        app.withCString { si_sync_extension_ids($0) }
    }

    /// 替换 .app 的桌面图标。传入 .app 目录路径和图标源图片（PNG/JPG）的绝对路径。
    func setAppIcon(app: String, imagePath: String) -> Int32 {
        app.withCString { a in imagePath.withCString { i in si_set_app_icon(a, i) } }
    }

    /// 安装到设备。`pairing` 为配对文件路径（经典通路需要；RSD 通路可传 nil）。
    func install(ipa: String, pairing: String?, policy: InstallPolicy,
                 ownBundleId: String, expectedBundleId: String) -> Int32 {
        ipa.withCString { i in
            ownBundleId.withCString { own in
                expectedBundleId.withCString { expected in
                    if let pairing {
                        return pairing.withCString { p in
                            si_install_ipa_with_policy(i, p, policy.rawValue, own, expected)
                        }
                    }
                    return si_install_ipa_with_policy(i, nil, policy.rawValue, own, expected)
                }
            }
        }
    }

    func installResultJSON() -> String? {
        guard let p = si_install_result() else { return nil }
        defer { si_string_free(p) }
        return String(cString: p)
    }

    /// 安装进度（-1=未开始/失败，0…100）。设备端安装由 Rust 走 RSD 链路，进度靠轮询。
    func installProgress() -> Int32 { si_install_progress() }

    // MARK: - 设备端自配对

    func pairingStart(outPath: String) -> Int32 {
        outPath.withCString { si_pairing_start($0) }
    }

    func pairingStatus() -> Int32 { si_pairing_status() }

    func pairingServicePort() -> Int32 { si_pairing_service_port() }

    private func pairingString(_ f: () -> UnsafePointer<CChar>?) -> String? {
        guard let p = f() else { return nil }
        defer { si_string_free(UnsafeMutablePointer(mutating: p)) }
        return String(cString: p)
    }

    func pairingServiceIdentifier() -> String? { pairingString { si_pairing_service_identifier() } }
    func pairingTxtJSON() -> String? { pairingString { si_pairing_txt_json() } }
    func pairingPIN() -> String? { pairingString { si_pairing_pin() } }
    func pairingDeviceName() -> String? { pairingString { si_pairing_device_name() } }
    func pairingError() -> String? { pairingString { si_pairing_error() } }
}
