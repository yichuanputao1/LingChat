//! 平台适配。
//!
//! - Windows：WebView2 启动参数（HDR 色彩配置、独显优先）。它们必须在 WebView2 环境创建
//!   （`Builder::build()`）**之前**设置，因此无法走 Tauri 的设置体系，只能在此处
//!   直接读 store 文件并写进程环境变量。
//! - Android：panic → logcat 桥。移动端 panic 会被 `stop_unwind` 捕获后 abort，
//!   而 stderr 在设备上不可见，需显式转投 logcat。
//!
//! 本模块原先位于 crate 根（`lib.rs`）。

/// 读取 settings.json 中的布尔开关（仅 Windows）。
///
/// 必须在 WebView2 环境创建（`Builder::build()`）之前调用——此时 `AppHandle` 尚不存在，
/// 只能直接解析 store 文件。store 位于 `%APPDATA%\<identifier>\settings.json`
/// （tauri-plugin-store 的 flat 点号键）。文件缺失、解析失败或键缺失时返回 `default`。
#[cfg(target_os = "windows")]
fn read_bool_setting(identifier: &str, key: &str, default: bool) -> bool {
    use serde_json::Value;

    let Some(appdata) = std::env::var("APPDATA").ok() else {
        return default;
    };
    let path = std::path::Path::new(&appdata)
        .join(identifier)
        .join(ling_chat_main::config::STORE_FILE);

    let Ok(content) = std::fs::read_to_string(path) else {
        return default;
    };
    let Ok(json) = serde_json::from_str::<Value>(&content) else {
        return default;
    };
    json.get(key).and_then(Value::as_bool).unwrap_or(default)
}

/// Windows：设置 WebView2 启动参数。
///
/// 通过 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` 传入：
/// - 未开启 HDR 模式时 `--force-color-profile=scrgb-linear`，避免 HDR 屏上的二次色彩映射；
/// - 开启「强制独显」时 `--force-high-performance-gpu`，让 GPU 进程优先选择独立显卡。
///
/// 非 Windows 平台为空实现，以便 `run()` 调用点无需 `#[cfg]`。
#[cfg(target_os = "windows")]
pub fn apply_webview2_browser_args(identifier: &str) {
    use ling_chat_main::config::keys;

    let mut args: Vec<&str> = Vec::new();
    if !read_bool_setting(identifier, keys::HDR_MODE_ENABLED, false) {
        args.push("--force-color-profile=scrgb-linear");
    }
    if read_bool_setting(identifier, keys::FORCE_HIGH_PERFORMANCE_GPU, true) {
        args.push("--force-high-performance-gpu");
    }
    if args.is_empty() {
        return;
    }

    // 调用点在 WebView2 创建之前，尚无其它线程读取环境变量。
    unsafe {
        std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", args.join(" "));
    }
}

/// 非 Windows 平台无需设置 WebView2 启动参数。
#[cfg(not(target_os = "windows"))]
pub fn apply_webview2_browser_args(_identifier: &str) {}

/// 经 liblog 写一行到 logcat（tag = `LingChatRust`）。
#[cfg(target_os = "android")]
fn android_log_write(msg: &str) {
    use std::ffi::CString;
    use std::os::raw::c_char;

    unsafe extern "C" {
        fn __android_log_write(prio: i32, tag: *const c_char, text: *const c_char) -> i32;
    }

    // ANDROID_LOG_ERROR
    const PRIO_ERROR: i32 = 6;
    // logcat 中用于过滤本桥输出的 tag。
    const TAG: &[u8] = b"LingChatRust\0";

    if let Ok(text) = CString::new(msg) {
        // SAFETY: 两个指针都指向 NUL 结尾的合法 C 字符串，liblog 只读取它们。
        unsafe {
            __android_log_write(PRIO_ERROR, TAG.as_ptr().cast(), text.as_ptr());
        }
    }
}

/// 启动早期诊断通道：Android 写 logcat，其它平台写 stderr。
///
/// tracing 订阅器装配之前的失败没有任何可见输出：移动端 panic 会被 `stop_unwind`
/// 捕获后直接 abort，而 panic 详情只写向 stderr（Android 上是 /dev/null）。启动编排
/// 各阶段用它留痕，便于在真机上定位"打开即闪退"。
pub fn early_log(msg: &str) {
    #[cfg(target_os = "android")]
    android_log_write(msg);

    #[cfg(not(target_os = "android"))]
    eprintln!("[early] {msg}");
}

/// Android：把 Rust panic 信息写入 logcat。
///
/// 移动端的 `run()` 被 `tauri::mobile_entry_point` 生成的 `stop_unwind` 包裹：panic
/// 会被它捕获后立刻 `std::process::abort()`（见 tauri-macros 的 mobile.rs）。panic
/// 详情只写 stderr，而 Android 上应用的 stderr 通向 /dev/null（user 版系统上
/// `log.redirect-stdio` 不可设置），因此表现为"打开即闪退"却查不到任何原因。
///
/// 必须在 `run()` 的最前面调用——启动早期的 panic 才有记录。
#[cfg(target_os = "android")]
pub fn install_panic_logger() {
    use std::sync::Once;

    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // 先发一个固定标记：即使下面的消息因任何原因写不出去，
            // 也能确定"panic hook 确实被触发过"。
            android_log_write("PANIC 触发");
            match info.location() {
                Some(loc) => android_log_write(&format!(
                    "PANIC: {}:{}:{}",
                    loc.file(),
                    loc.line(),
                    loc.column()
                )),
                None => android_log_write("PANIC: 位置未知"),
            }
            // liblog 走 C 字符串，消息里的 NUL 会让 CString 构造失败而整条丢失。
            android_log_write(&format!("PANIC 消息: {}", info).replace('\0', "\\0"));
            // 保留 std 原有行为（stderr 打印），便于连接调试器时对照。
            previous(info);
        }));
    });
}

/// 非 Android 平台无需 logcat 桥（stderr 可见）。
#[cfg(not(target_os = "android"))]
pub fn install_panic_logger() {}
