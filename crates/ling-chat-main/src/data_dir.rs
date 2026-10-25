use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
static EXEC_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 初始化所有目录缓存（必须在 App 启动时调用一次）。
pub fn init_dir(app: &tauri::AppHandle) {
    EXEC_DIR
        .set(resolve_exec_dir())
        .expect("执行文件目录已初始化 — 请勿重复调用 init_dir");
    DATA_DIR
        .set(resolve_data_dir(app))
        .expect("数据目录已初始化 — 请勿重复调用 init_dir");
}

/// 获取已缓存的 data 目录（必须先调用 `init_dir`）。
pub fn get_data_dir() -> &'static PathBuf {
    DATA_DIR
        .get()
        .expect("数据目录未初始化 — 请先调用函数 init_dir")
}

/// 获取执行文件所在目录（必须先调用 `init_dir`）。
pub fn get_exec_dir() -> &'static Path {
    EXEC_DIR
        .get()
        .expect("执行文件目录未初始化 — 请先调用函数 init_dir")
}

fn resolve_exec_dir() -> PathBuf {
    std::env::current_exe()
        .expect("无法解析获取执行文件路径")
        .parent()
        .expect("执行文件路径不包含父目录")
        .to_path_buf()
}

/// 获取已缓存的 data 目录；没初始化时返回 `None`。
///
/// 给「直接构造服务、不走 App 启动流程」的调用方用（单测、集成测试、外部工具）——
/// 它们拿不到 AppHandle，调用 [`get_data_dir`] 会直接 panic。
pub fn try_get_data_dir() -> Option<&'static PathBuf> {
    DATA_DIR.get()
}

/// 解析 data 目录路径。
///
/// 优先级：
/// 1. Android：应用专属外部存储 (/storage/emulated/0/Android/data/<package>/files)
/// 2. iOS：沙盒 Documents 目录（配合 Info.ios.plist 的文件共享键，「文件」App 可见）
/// 3. 桌面端开发模式（debug）：项目根目录下的 `data/`
/// 4. 桌面端便携发布：exe 所在目录下的 `data/`（存在时）
/// 5. 桌面端安装发布：各平台应用数据目录
#[cfg(target_os = "android")]
fn resolve_data_dir(app: &tauri::AppHandle) -> PathBuf {
    use tauri_plugin_android_fs::{AndroidFsExt, AppDir};
    app.android_fs()
        .app_storage()
        .resolve_path(None, AppDir::Data)
        .expect("无法解析 Android 外部文件目录")
}

#[cfg(target_os = "ios")]
fn resolve_data_dir(app: &tauri::AppHandle) -> PathBuf {
    use tauri::Manager;
    // 不要改回 app_data_dir()，那部分对「文件」App 不可见
    app.path().document_dir().expect("无法解析 iOS 文档目录")
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn resolve_data_dir(app: &tauri::AppHandle) -> PathBuf {
    if cfg!(debug_assertions) {
        // 桌面端开发模式：项目根目录的 data/
        // 本 crate 位于 <repo>/crates/ling-chat-main，故需上跳两级回仓库根。
        return PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("data");
    }

    // 便携版：exe 旁有 data/ 时直接使用。AppImage 挂载点为只读，排除。
    let appimage = std::env::var_os("APPIMAGE");
    let portable = resolve_exec_dir().join("data");
    if appimage.is_none() && portable.is_dir() {
        return portable;
    }

    // 安装版：Windows %APPDATA%、macOS Application Support、Linux 遵循 XDG
    use tauri::Manager;

    // Linux 系统安装（deb/rpm/AppImage）：安装包资源是只读的，data 放用户目录，
    // 并从安装包资源目录播种。
    #[cfg(target_os = "linux")]
    {
        let data_dir = app
            .path()
            .app_data_dir()
            .expect("无法解析应用数据目录")
            .join("data");
        prepare_linux_data_dir(app, &data_dir);
        return data_dir;
    }

    #[cfg(not(target_os = "linux"))]
    {
        app.path().app_data_dir().expect("无法解析应用数据目录")
    }
}

/// Linux 发布版：把安装包里的只读资源播种到可写的用户数据目录。
///
/// 安装包资源位于 `resource_dir()/data/`（deb/rpm 为 `/usr/lib/LingChat/data`，
/// AppImage 为 AppDir 内同一路径），包含 `.official/` 与 `third_party/`。
#[cfg(target_os = "linux")]
fn prepare_linux_data_dir(app: &tauri::AppHandle, data_dir: &std::path::Path) {
    use tauri::Manager;

    let Ok(resource_dir) = app.path().resource_dir() else {
        return;
    };
    let resource_data = resource_dir.join("data");
    if !resource_data.exists() {
        return;
    }

    // 首次启动（尚未写入 .seeded）：整体复制 .official/ 与 third_party/。
    if !data_dir.join(".seeded").exists() {
        if let Err(e) = crate::resource_sync::sync::copy_dir_recursive(&resource_data, data_dir) {
            tracing::error!("播种用户数据目录失败: {e}");
        }
        return;
    }

    // 后续启动：安装包升级后，把新版本 .official/ 放进数据目录，交给前端增量同步。
    let resource_official = resource_data.join(".official");
    if !resource_official.exists() {
        return;
    }
    let resource_manifest = resource_official.join("data_manifest.json");
    let local_manifest = data_dir.join("data_manifest.json");
    let newer = match (
        crate::manifest::DataManifest::load(&resource_manifest),
        crate::manifest::DataManifest::load(&local_manifest),
    ) {
        (Ok(resource), Ok(local)) => resource.data_version > local.data_version,
        (Ok(_), Err(_)) => true,
        _ => false,
    };
    if newer {
        if let Err(e) = crate::resource_sync::sync::copy_dir_recursive(
            &resource_official,
            &data_dir.join(".official"),
        ) {
            tracing::error!("更新 .official 失败: {e}");
        }
    }
}

/// 首次启动时将内嵌资源播种到 data 目录。
///
/// - 移动端（android/ios）：从 APK 中解压 data.7z
/// - 桌面端：从安装包的 `data/.official/` 复制 default 资源
pub fn seed_data_dir(app: &tauri::AppHandle) -> anyhow::Result<()> {
    let data_dir = get_data_dir().clone();
    let seeded = data_dir.join(".seeded");

    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let local_manifest_path = data_dir.join("data_manifest.json");
        let was_seeded = seeded.exists();
        let needs_full = !was_seeded;
        // 比较打包清单与本地清单。若 .seeded 已存在但打包内容有新增，
        // 仅增量补齐缺失文件，不覆盖本地已有/已改动数据。
        let packaged_manifest = read_packaged_manifest(app)?;
        let local_manifest = local_manifest_path
            .exists()
            .then(|| crate::manifest::DataManifest::load(&local_manifest_path).ok())
            .flatten();
        let needs_refresh = needs_full
            || match (&packaged_manifest, &local_manifest) {
                (Some(p), Some(l)) => l.diff(p).files_to_add.iter().any(|_| true),
                (Some(_), None) => true,
                _ => false,
            };

        if !needs_refresh {
            return Ok(());
        }

        let skip_existing = was_seeded && needs_refresh && !needs_full;
        seed_via_fs_plugin(app, &data_dir, skip_existing)?;
        if let Some(p) = packaged_manifest {
            p.save(&local_manifest_path)?;
        }
        std::fs::write(&seeded, b"")
            .map_err(|e| anyhow::anyhow!("failed to write .seeded marker: {}", e))?;
        tracing::info!("Data directory seeding complete (mobile)");
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        seed_desktop(app, &data_dir, &seeded)?;
    }

    Ok(())
}

/// 定位内嵌默认资源 `.official/` 所在目录。
///
/// 开发版/便携版：位于 data_dir 下；安装版（含 AppImage）：资源被 Tauri 放进
/// 只读的 resource_dir 下，data_dir 里没有，需回退到 resource_dir 读取。
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn get_official_dir(app: &tauri::AppHandle) -> Option<PathBuf> {
    use tauri::Manager;

    let local = get_data_dir().join(".official");
    if local.exists() {
        return Some(local);
    }

    // 开发版 data/ 已是工作副本，不需要回退；仅安装版需要读只读资源目录
    if cfg!(debug_assertions) {
        return None;
    }

    let bundled = app
        .path()
        .resource_dir()
        .ok()?
        .join("data")
        .join(".official");
    bundled.exists().then_some(bundled)
}

/// 桌面端播种逻辑。
///
/// - `.official/` 不存在 → 无需操作
/// - `.seeded` 不存在 → 首次启动，仅复制缺失文件，不覆盖已有数据、不删除源文件
/// - `.seeded` 存在 + `.official` 存在 → 更新待同步（留给前端 check_resource_sync）
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn seed_desktop(
    app: &tauri::AppHandle,
    data_dir: &std::path::Path,
    seeded: &std::path::Path,
) -> anyhow::Result<()> {
    let Some(official) = get_official_dir(app) else {
        return Ok(());
    };

    if !seeded.exists() {
        // 首次启动：全量播种
        tracing::info!("First launch — seeding from {:?}", official);
        crate::resource_sync::sync::seed_full_from_official(data_dir, &official)?;
        std::fs::write(seeded, b"")?;
        tracing::info!("Seed complete");
    }
    // seeded 存在 + official 存在 → 更新待处理，不自动操作

    Ok(())
}

/// 通过 tauri-plugin-fs 读取打包的 data.7z 并解压到 data_dir。
#[cfg(any(target_os = "android", target_os = "ios"))]
fn seed_via_fs_plugin(
    app: &tauri::AppHandle,
    data_dir: &std::path::Path,
    skip_existing: bool,
) -> anyhow::Result<()> {
    use anyhow::Context;
    use tauri::Manager;
    use tauri_plugin_fs::FsExt;

    let resource_dir = app
        .path()
        .resource_dir()
        .context("failed to resolve resource_dir on mobile")?;

    let base = resource_dir.to_string_lossy();
    let base = base.trim_end_matches('/');

    let archive_asset = format!("{}/data/data.7z", base);

    let archive_bytes = app
        .fs()
        .read(std::path::Path::new(&archive_asset))
        .with_context(|| format!("failed to read data.7z from {}", archive_asset))?;

    tracing::info!("Extracting data.7z ({} bytes, skip_existing={})", archive_bytes.len(), skip_existing);

    // 归档在内存中，extract_sevenz 需要文件路径，先落盘到临时文件再解压。
    let tmp_archive = data_dir.join(".data_seed_tmp.7z");
    std::fs::write(&tmp_archive, &archive_bytes)
        .context("failed to stage data.7z to temp file")?;

    let result = crate::utils::archive::extract_sevenz(
        &tmp_archive,
        data_dir,
        skip_existing,
        &tokio_util::sync::CancellationToken::new(),
        &|_| {},
    );
    let _ = std::fs::remove_file(&tmp_archive);
    result.context("failed to extract data.7z")?;

    tracing::info!("Data extraction from data.7z complete");
    Ok(())
}

/// 读取打包在资源目录（data.7z 之外）的 `data/data_manifest.json`。
///
/// 构建脚本 `prepare-bundled-resources.mjs` 会把清单额外复制一份放到
/// `data/data_manifest.json`，供这里快速读取，无需全量解压 data.7z 即可
/// 得知默认资源文件集合，从而判断是否要增量补齐缺失文件。
#[cfg(any(target_os = "android", target_os = "ios"))]
fn read_packaged_manifest(
    app: &tauri::AppHandle,
) -> anyhow::Result<Option<crate::manifest::DataManifest>> {
    use anyhow::Context;
    use tauri::Manager;
    use tauri_plugin_fs::FsExt;

    let base = app
        .path()
        .resource_dir()
        .context("failed to resolve resource_dir on mobile")?;
    let base = base.to_string_lossy();
    let base = base.trim_end_matches('/');
    let asset = format!("{}/data/data_manifest.json", base);

    match app.fs().read(std::path::Path::new(&asset)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| anyhow::anyhow!("failed to parse packaged manifest: {e}")),
        Err(_) => Ok(None),
    }
}
