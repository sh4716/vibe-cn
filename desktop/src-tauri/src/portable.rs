//! Portable mode detection, path redirection, and hardware-aware model auto-selection.
//!
//! When `portable.flag` or a `models/` directory sits next to `vibe.exe`, Vibe runs completely
//! self-contained: configuration, logs, WebView2 data, projects, and pre-bundled models all live
//! beside the executable instead of `%APPDATA%` / `%LOCALAPPDATA%`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use eyre::{Context, Result};
use serde_json::{Map, Value};
use tauri::{AppHandle, Manager};

use crate::config::{DOCUMENTS_SUBFOLDER, STORE_FILENAME};
use crate::error::CommandResult;
use crate::server::GpuDevice;

pub const PORTABLE_MARKER: &str = "portable.flag";
pub const FIRERED_MODEL_FILENAME: &str = "firered-asr2-aed-zh.sherpa";
pub const SENSEVOICE_MODEL_FILENAME: &str = "sensevoice-small.sherpa";
pub const GPU_MODEL_FILENAME: &str = "ggml-large-v3-turbo.bin";
pub const CPU_MODEL_FILENAME: &str = "ggml-small.bin";
pub const FIRERED_MODEL_DISPLAY_NAME: &str = "FireRedASR2-AED（2026 · 中文与20+方言 · 自动标点）";
pub const SENSEVOICE_MODEL_DISPLAY_NAME: &str = "SenseVoiceSmall（极速 · 中/粤/英/日/韩）";
pub const GPU_MODEL_DISPLAY_NAME: &str = "Whisper Large v3 Turbo（全球100语种 · 高精度独显）";
pub const CPU_MODEL_DISPLAY_NAME: &str = "Whisper Small（全球100语种 · 轻量均衡）";

/// 4 GB cards often report ~3.95 GiB of dedicated VRAM via DXGI, so allow a small margin.
pub const MIN_HIGH_VRAM_BYTES: u64 = 3_800 * 1024 * 1024;

pub const DEFAULT_DISPLAY_LANGUAGE: &str = "zh-CN";
pub const DEFAULT_MODEL_MIRROR_URL: &str = "https://hf-mirror.com";

static PORTABLE_ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuAdapterVram {
    pub name: String,
    pub dedicated_vram_bytes: u64,
    pub is_software: bool,
}

/// Detect portable mode from the directory containing the executable.
pub fn detect_portable_root(exe_dir: &Path) -> Option<PathBuf> {
    if exe_dir.join(PORTABLE_MARKER).exists() || exe_dir.join("models").is_dir() {
        Some(exe_dir.to_path_buf())
    } else {
        None
    }
}

/// The portable bundle directory (next to the running executable), or `None` for normal installs.
pub fn portable_root() -> Option<PathBuf> {
    PORTABLE_ROOT
        .get_or_init(|| {
            let exe = std::env::current_exe().ok()?;
            let dir = exe.parent()?;
            detect_portable_root(dir)
        })
        .clone()
}

pub fn is_portable() -> bool {
    portable_root().is_some()
}

/// Directory containing read-only pre-bundled models shipped with the app bundle, if any.
///
/// - On Windows portable builds this is `<exe_dir>/models` (same as `default_models_dir`).
/// - On macOS `.app` bundles this is `Vibe.app/Contents/Resources/models`, kept separate from the
///   writable user `~/Library/Application Support/...` directory so the app works reliably even
///   under Gatekeeper App Translocation or a read-only `/Applications` mount.
pub fn bundled_models_dir(app: &AppHandle) -> Option<PathBuf> {
    if let Some(root) = portable_root() {
        let dir = root.join("models");
        if dir.is_dir() {
            return Some(dir);
        }
    }
    if let Ok(res_dir) = app.path().resource_dir() {
        let dir = res_dir.join("models");
        if dir.is_dir() {
            return Some(dir);
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            let dir = exe_dir.join("../Resources/models");
            if dir.is_dir() {
                return Some(dir);
            }
        }
    }
    None
}

pub fn has_bundled_models(app: &AppHandle) -> bool {
    bundled_models_dir(app).is_some()
}

/// All model directories that should be scanned for installed models:
/// 1. The user's active writable models folder (`get_models_folder`).
/// 2. The read-only bundled models directory (`bundled_models_dir`), if distinct.
pub fn all_model_dirs(app: &AppHandle) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(user_dir) = crate::cmd::app::get_models_folder(app.clone()) {
        dirs.push(user_dir);
    }
    if let Some(bundled) = bundled_models_dir(app) {
        let already_present = dirs.iter().any(|existing| {
            existing == &bundled
                || std::fs::canonicalize(existing)
                    .ok()
                    .zip(std::fs::canonicalize(&bundled).ok())
                    .is_some_and(|(a, b)| a == b)
        });
        if !already_present {
            dirs.push(bundled);
        }
    }
    dirs
}

/// Resolve a helper model (`ggml-silero-v6.2.0.bin`, `nemotron-3-diarization-Q8_0.gguf`, etc.):
/// prefer a valid copy in the user's writable models folder, otherwise fall back to the read-only
/// bundled models folder, and if missing everywhere return the writable path so downloads land safely.
pub fn resolve_helper_model_path_in(user_dir: &Path, bundled_dir: Option<&Path>, filename: &str) -> PathBuf {
    let user_candidate = user_dir.join(filename);
    if user_candidate.is_file() && crate::cmd::download::validate_model_file(&user_candidate).is_ok() {
        return user_candidate;
    }
    if let Some(bundled) = bundled_dir {
        let bundled_candidate = bundled.join(filename);
        if bundled_candidate.is_file() && crate::cmd::download::validate_model_file(&bundled_candidate).is_ok() {
            return bundled_candidate;
        }
    }
    user_candidate
}

pub fn resolve_helper_model_path(app: &AppHandle, filename: &str) -> Result<PathBuf> {
    let user_dir = crate::cmd::app::get_models_folder(app.clone()).map_err(|e| eyre::eyre!("{e:#}"))?;
    let bundled = bundled_models_dir(app);
    Ok(resolve_helper_model_path_in(&user_dir, bundled.as_deref(), filename))
}

pub fn config_dir(app: &AppHandle) -> Result<PathBuf> {
    if let Some(root) = portable_root() {
        return Ok(root.join("data"));
    }
    app.path().app_config_dir().context("Can't get app config directory")
}

pub fn local_data_dir(app: &AppHandle) -> Result<PathBuf> {
    if let Some(root) = portable_root() {
        return Ok(root.join("data"));
    }
    app.path()
        .app_local_data_dir()
        .context("Can't get app local data directory")
}

pub fn cache_dir(app: &AppHandle) -> Result<PathBuf> {
    if let Some(root) = portable_root() {
        return Ok(root.join("data").join("cache"));
    }
    app.path().app_cache_dir().context("Can't get app cache directory")
}

pub fn default_models_dir(app: &AppHandle) -> Result<PathBuf> {
    if let Some(root) = portable_root() {
        return Ok(root.join("models"));
    }
    app.path()
        .app_local_data_dir()
        .context("Can't get default models directory")
}

pub fn default_projects_dir(app: &AppHandle) -> Result<PathBuf> {
    if let Some(root) = portable_root() {
        return Ok(root.join("data").join("projects"));
    }
    Ok(app
        .path()
        .document_dir()
        .context("Can't get documents directory")?
        .join(DOCUMENTS_SUBFOLDER))
}

pub fn webview_data_dir() -> Option<PathBuf> {
    portable_root().map(|root| root.join("data").join("webview"))
}

pub fn store_path(app: &AppHandle) -> Result<PathBuf> {
    Ok(config_dir(app)?.join(STORE_FILENAME))
}

/// Whether a GPU name/description identifies a CPU-emulated software renderer rather than real hardware.
pub fn is_software_renderer_name(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "microsoft basic",
        "basic render",
        "llvmpipe",
        "swiftshader",
        "lavapipe",
        "warp",
        "software",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn names_match(vulkan_text: &str, dxgi_name: &str) -> bool {
    let a = vulkan_text.to_ascii_lowercase();
    let b = dxgi_name.to_ascii_lowercase();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a.contains(&b) || b.contains(&a)
}

/// Decide whether this machine should default to the large GPU model (`Whisper Large v3 Turbo`)
/// instead of the lightweight CPU/iGPU model (`Whisper Small`).
///
/// Rule:
/// - Ignore software renderers (Microsoft Basic Render Driver, llvmpipe, SwiftShader, etc.).
/// - A discrete Vulkan GPU (`type == "gpu"`) qualifies unless DXGI explicitly reports < 3.8 GiB VRAM.
/// - An integrated Vulkan GPU (`type == "igpu"`) qualifies only when DXGI reports >= 3.8 GiB dedicated VRAM.
pub fn has_high_end_gpu(devices: &[GpuDevice], dxgi_adapters: &[GpuAdapterVram]) -> bool {
    for device in devices {
        if is_software_renderer_name(&device.name) || is_software_renderer_name(&device.description) {
            continue;
        }
        let matched = dxgi_adapters
            .iter()
            .find(|adapter| names_match(&device.description, &adapter.name) || names_match(&device.name, &adapter.name));
        if let Some(adapter) = matched {
            if adapter.is_software {
                continue;
            }
            if device.device_type.eq_ignore_ascii_case("gpu") {
                if adapter.dedicated_vram_bytes == 0 || adapter.dedicated_vram_bytes >= MIN_HIGH_VRAM_BYTES {
                    return true;
                }
            } else if device.device_type.eq_ignore_ascii_case("igpu") && adapter.dedicated_vram_bytes >= MIN_HIGH_VRAM_BYTES {
                return true;
            }
        } else if device.device_type.eq_ignore_ascii_case("gpu") {
            return true;
        }
    }
    false
}

#[cfg(windows)]
pub fn query_dxgi_adapters() -> Vec<GpuAdapterVram> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};

    let mut result = Vec::new();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return result;
    };
    let mut index = 0u32;
    loop {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
            break;
        };
        if let Ok(desc) = unsafe { adapter.GetDesc1() } {
            let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end]);
            let is_software = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 || is_software_renderer_name(&name);
            result.push(GpuAdapterVram {
                name,
                dedicated_vram_bytes: desc.DedicatedVideoMemory as u64,
                is_software,
            });
        }
        index += 1;
    }
    result
}

#[cfg(not(windows))]
pub fn query_dxgi_adapters() -> Vec<GpuAdapterVram> {
    Vec::new()
}

fn is_helper_model_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "ggml-silero-v6.2.0.bin"
            | "nemotron-3-diarization-q8_0.gguf"
            | "nemotron-3-diarization-f32.gguf"
            | "diar_streaming_sortformer_4spk-v2.q8_0.gguf"
            | "wespeaker_en_voxceleb_cam++.onnx"
            | "segmentation-3.0.onnx"
    )
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct InstalledModelEntry {
    pub name: String,
    pub path: String,
    pub valid: bool,
    pub reason: Option<String>,
}

/// List every transcription model across `dirs`, deduplicated by lowercase filename so earlier
/// directories (e.g. the user's writable models folder) win over read-only bundled directories.
/// Doing directory enumeration and validation in Rust avoids `tauri-plugin-fs` scope rejections
/// on macOS `.app/Contents/Resources/models` and App Translocation paths.
pub fn list_installed_models_in_dirs(dirs: &[PathBuf]) -> Vec<InstalledModelEntry> {
    let mut seen_names = std::collections::HashSet::<String>::new();
    let mut result = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_helper_model_filename(name) {
                continue;
            }
            let is_weight_ext = path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| {
                ext.eq_ignore_ascii_case("bin")
                    || ext.eq_ignore_ascii_case("gguf")
                    || ext.eq_ignore_ascii_case("sherpa")
            });
            if !is_weight_ext {
                continue;
            }
            if !seen_names.insert(name.to_ascii_lowercase()) {
                continue;
            }
            let (valid, reason) = match crate::cmd::download::validate_model_file(&path) {
                Ok(()) => (true, None),
                Err(err) => (false, Some(err.to_string())),
            };
            result.push(InstalledModelEntry {
                name: name.to_string(),
                path: path.to_string_lossy().to_string(),
                valid,
                reason,
            });
        }
    }
    result
}

fn is_valid_transcription_model(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if is_helper_model_filename(name) {
        return false;
    }
    let is_weight_ext = path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| {
        ext.eq_ignore_ascii_case("bin")
            || ext.eq_ignore_ascii_case("gguf")
            || ext.eq_ignore_ascii_case("sherpa")
    });
    if !is_weight_ext {
        return false;
    }
    crate::cmd::download::validate_model_file(path).is_ok()
}

/// Select the best valid transcription model in `models_dir`.
///
/// Priority:
/// 1. Bundled 2026 Chinese + multi-dialect ONNX flagship (`firered-asr2-aed-zh.sherpa`), which
///    runs smoothly on ordinary CPUs without GPU VRAM requirements.
/// 2. Bundled ultra-fast multilingual ONNX model (`sensevoice-small.sherpa`).
/// 3. Hardware-matched Whisper models (`ggml-large-v3-turbo.bin` on >= 4 GB GPU, `ggml-small.bin` otherwise).
pub fn select_best_model_in_dir(models_dir: &Path, prefer_gpu_model: bool) -> Option<PathBuf> {
    let preferred: &[&str] = if prefer_gpu_model {
        &[
            FIRERED_MODEL_FILENAME,
            SENSEVOICE_MODEL_FILENAME,
            GPU_MODEL_FILENAME,
            "whisper-large-v3-turbo.bin",
            CPU_MODEL_FILENAME,
            "whisper-small.bin",
        ]
    } else {
        &[
            FIRERED_MODEL_FILENAME,
            SENSEVOICE_MODEL_FILENAME,
            CPU_MODEL_FILENAME,
            "whisper-small.bin",
            GPU_MODEL_FILENAME,
            "whisper-large-v3-turbo.bin",
        ]
    };
    for name in preferred {
        let candidate = models_dir.join(name);
        if is_valid_transcription_model(&candidate) {
            return Some(candidate);
        }
    }
    let mut others: Vec<PathBuf> = std::fs::read_dir(models_dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_valid_transcription_model(path))
        .collect();
    others.sort();
    others.into_iter().next()
}

/// Select the best valid transcription model across one or more model directories, invoking
/// `detect_gpu` lazily **only** when neither Sherpa model is available and both a large GPU
/// Whisper model and a small CPU Whisper model exist to disambiguate.
///
/// Avoiding an unconditional `vibe-server devices` probe during startup prevents macOS first-run
/// Gatekeeper/Metal initialization (or stalled GPU drivers on Windows) from delaying app launch
/// or blocking `bootstrap_defaults` before `model.path` is persisted.
pub fn select_best_model_with_lazy_gpu<F>(dirs: &[PathBuf], detect_gpu: F) -> Option<PathBuf>
where
    F: FnOnce() -> bool,
{
    let find_first = |names: &[&str]| -> Option<PathBuf> {
        for name in names {
            for dir in dirs {
                let candidate = dir.join(name);
                if is_valid_transcription_model(&candidate) {
                    return Some(candidate);
                }
            }
        }
        None
    };

    if let Some(sherpa_model) = find_first(&[FIRERED_MODEL_FILENAME, SENSEVOICE_MODEL_FILENAME]) {
        return Some(sherpa_model);
    }

    let gpu_whisper = find_first(&[GPU_MODEL_FILENAME, "whisper-large-v3-turbo.bin"]);
    let cpu_whisper = find_first(&[CPU_MODEL_FILENAME, "whisper-small.bin"]);
    match (gpu_whisper, cpu_whisper) {
        (Some(gpu), Some(cpu)) => return Some(if detect_gpu() { gpu } else { cpu }),
        (Some(gpu), None) => return Some(gpu),
        (None, Some(cpu)) => return Some(cpu),
        (None, None) => {}
    }

    let mut others: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if is_valid_transcription_model(&path) {
                    others.push(path);
                }
            }
        }
    }
    others.sort();
    others.into_iter().next()
}

/// Select the best valid transcription model across one or more model directories.
pub fn select_best_model_in_dirs(dirs: &[PathBuf], prefer_gpu_model: bool) -> Option<PathBuf> {
    select_best_model_with_lazy_gpu(dirs, || prefer_gpu_model)
}

/// If a saved model path moved (e.g. portable folder moved to a new drive, or macOS `Vibe.app`
/// moved from Downloads / App Translocation into `/Applications`), relocate it across `dirs`.
pub fn relocate_model_path_in_dirs(saved_path: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let existing = Path::new(saved_path);
    if is_valid_transcription_model(existing) {
        return Some(existing.to_path_buf());
    }
    let file_name = saved_path
        .rsplit(['/', '\\'])
        .find(|segment| !segment.is_empty())?;
    for dir in dirs {
        let candidate = dir.join(file_name);
        if is_valid_transcription_model(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// If a saved portable model path moved to a new drive/directory, relocate it inside `models_dir`.
#[allow(dead_code)]
pub fn relocate_model_path(saved_path: &str, models_dir: &Path) -> Option<PathBuf> {
    relocate_model_path_in_dirs(saved_path, &[models_dir.to_path_buf()])
}

/// Detect hardware capability using `vibe-server devices` + DXGI VRAM metadata.
pub fn detect_prefer_gpu_model(app: &AppHandle) -> bool {
    let devices = crate::cmd::server_cmd::resolve_server_binary(app)
        .ok()
        .and_then(|binary| crate::server::list_gpu_devices(&binary).ok())
        .unwrap_or_default();
    let dxgi = query_dxgi_adapters();
    let prefer = has_high_end_gpu(&devices, &dxgi);
    tracing::info!(
        vulkan_devices = ?devices,
        dxgi_adapters = ?dxgi,
        prefer_gpu_model = prefer,
        "hardware capability probe finished"
    );
    prefer
}

/// Initialize Chinese Portable Edition defaults and hardware-aware model selection before the UI loads.
pub fn bootstrap_defaults(app: &AppHandle) {
    let Ok(store) = crate::cmd::config::get_store(app) else {
        tracing::warn!("portable bootstrap skipped: could not open store");
        return;
    };

    let mut changed = false;

    if store.get("general.displayLanguage").is_none() {
        store.set("general.displayLanguage", Value::String(DEFAULT_DISPLAY_LANGUAGE.to_string()));
        changed = true;
    }
    if store.get("analytics_enabled").is_none() {
        store.set("analytics_enabled", Value::Bool(false));
        changed = true;
    }
    if store.get("general.autoUpdate").is_none() {
        store.set("general.autoUpdate", Value::Bool(false));
        changed = true;
    }
    if store.get("model.mirrorUrl").is_none() {
        store.set("model.mirrorUrl", Value::String(DEFAULT_MODEL_MIRROR_URL.to_string()));
        changed = true;
    }
    if store.get("transcription.forceSimplifiedChinese").is_none() {
        store.set("transcription.forceSimplifiedChinese", Value::Bool(true));
        changed = true;
    }

    let model_dirs: Vec<PathBuf> = all_model_dirs(app).into_iter().filter(|d| d.is_dir()).collect();
    if !model_dirs.is_empty() {
        // Ensure bundled models get clear Chinese labels in the model dropdown across all model dirs.
        let mut names = match store.get("model.displayNames") {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        let mut names_changed = false;
        for models_dir in &model_dirs {
            for (file, label) in [
                (FIRERED_MODEL_FILENAME, FIRERED_MODEL_DISPLAY_NAME),
                (SENSEVOICE_MODEL_FILENAME, SENSEVOICE_MODEL_DISPLAY_NAME),
                (GPU_MODEL_FILENAME, GPU_MODEL_DISPLAY_NAME),
                (CPU_MODEL_FILENAME, CPU_MODEL_DISPLAY_NAME),
            ] {
                let candidate = models_dir.join(file);
                if candidate.is_file() {
                    let key = candidate.to_string_lossy().to_string();
                    if !names.contains_key(&key) {
                        names.insert(key, Value::String(label.to_string()));
                        names_changed = true;
                    }
                }
            }
            if let Ok(entries) = std::fs::read_dir(models_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if crate::sherpa::is_sherpa_model_path(&path) {
                        let key = path.to_string_lossy().to_string();
                        if !names.contains_key(&key) {
                            if let Ok(manifest) = crate::sherpa::SherpaModelManifest::load(&path) {
                                names.insert(key, Value::String(manifest.name));
                                names_changed = true;
                            }
                        }
                    }
                }
            }
        }
        if names_changed {
            store.set("model.displayNames", Value::Object(names));
            changed = true;
        }

        // Relocate or auto-select the active model so first launch lands directly on the main UI.
        let current = store
            .get("model.path")
            .and_then(|value| value.as_str().map(str::to_string))
            .filter(|value| !value.is_empty());

        let next_model = match current.as_deref() {
            Some(saved) => relocate_model_path_in_dirs(saved, &model_dirs)
                .or_else(|| select_best_model_with_lazy_gpu(&model_dirs, || detect_prefer_gpu_model(app))),
            None => select_best_model_with_lazy_gpu(&model_dirs, || detect_prefer_gpu_model(app)),
        };

        tracing::info!(
            model_dirs = ?model_dirs,
            current_model = ?current,
            selected_model = ?next_model,
            "portable bootstrap model resolution finished"
        );

        if let Some(selected) = next_model {
            let selected_str = selected.to_string_lossy().to_string();
            if current.as_deref() != Some(selected_str.as_str()) {
                tracing::info!("bootstrap selected model: {}", selected_str);
                store.set("model.path", Value::String(selected_str));
                changed = true;
            }
        }
    }

    if changed {
        if let Err(error) = crate::cmd::config::save_store(app) {
            tracing::warn!("could not persist portable bootstrap defaults: {error:#}");
        }
    }
}

#[tauri::command]
pub fn is_portable_mode(app_handle: AppHandle) -> bool {
    is_portable() || has_bundled_models(&app_handle)
}

#[tauri::command]
pub fn get_bundled_models_folder(app_handle: AppHandle) -> Option<PathBuf> {
    bundled_models_dir(&app_handle)
}

#[tauri::command]
pub fn list_installed_models_cmd(
    app_handle: AppHandle,
    folder: Option<String>,
) -> CommandResult<Vec<InstalledModelEntry>> {
    let mut dirs = Vec::new();
    if let Some(custom) = folder.filter(|s| !s.trim().is_empty()) {
        dirs.push(PathBuf::from(custom));
    } else if let Ok(user_dir) = crate::cmd::app::get_models_folder(app_handle.clone()) {
        dirs.push(user_dir);
    }
    if let Some(bundled) = bundled_models_dir(&app_handle) {
        let already_present = dirs.iter().any(|existing| {
            existing == &bundled
                || std::fs::canonicalize(existing)
                    .ok()
                    .zip(std::fs::canonicalize(&bundled).ok())
                    .is_some_and(|(a, b)| a == b)
        });
        if !already_present {
            dirs.push(bundled);
        }
    }
    Ok(list_installed_models_in_dirs(&dirs))
}

#[tauri::command]
pub fn resolve_helper_model_path_cmd(app_handle: AppHandle, filename: String) -> CommandResult<PathBuf> {
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
    {
        return Err(eyre::eyre!("Invalid helper model filename: {filename}").into());
    }
    Ok(resolve_helper_model_path(&app_handle, &filename)?)
}

/// Pick the hardware-appropriate model from the active and bundled models folders.
#[tauri::command]
pub async fn select_recommended_model(app_handle: AppHandle) -> CommandResult<Option<String>> {
    let dirs = all_model_dirs(&app_handle);
    Ok(
        select_best_model_with_lazy_gpu(&dirs, || detect_prefer_gpu_model(&app_handle))
            .map(|path| path.to_string_lossy().to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vibe-portable-{name}-{}", crate::ffmpeg::random_string(10)));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_dummy_ggml(path: &Path) {
        let mut bytes = vec![0u8; 300 * 1024];
        bytes[..4].copy_from_slice(b"lmgg");
        std::fs::write(path, bytes).unwrap();
    }

    fn gpu(name: &str, description: &str, device_type: &str) -> GpuDevice {
        GpuDevice {
            index: 0,
            name: name.to_string(),
            description: description.to_string(),
            device_type: device_type.to_string(),
        }
    }

    #[test]
    fn detects_portable_mode_from_flag_or_models_dir() {
        let dir = scratch("detect");
        assert_eq!(detect_portable_root(&dir), None);

        std::fs::write(dir.join(PORTABLE_MARKER), b"").unwrap();
        assert_eq!(detect_portable_root(&dir), Some(dir.clone()));

        std::fs::remove_file(dir.join(PORTABLE_MARKER)).unwrap();
        std::fs::create_dir(dir.join("models")).unwrap();
        assert_eq!(detect_portable_root(&dir), Some(dir.clone()));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn high_end_gpu_detection_distinguishes_discrete_igpu_vram_and_software() {
        // No GPU -> false
        assert!(!has_high_end_gpu(&[], &[]));

        // Software renderer -> false
        assert!(!has_high_end_gpu(
            &[gpu("Vulkan0", "Microsoft Basic Render Driver", "gpu")],
            &[]
        ));
        assert!(!has_high_end_gpu(&[gpu("Vulkan0", "llvmpipe (LLVM 17)", "gpu")], &[]));

        // Discrete GPU with >= 4GB VRAM -> true
        assert!(has_high_end_gpu(
            &[gpu("Vulkan0", "NVIDIA GeForce RTX 4060", "gpu")],
            &[GpuAdapterVram {
                name: "NVIDIA GeForce RTX 4060".into(),
                dedicated_vram_bytes: 8 * 1024 * 1024 * 1024,
                is_software: false,
            }]
        ));

        // Discrete GPU with only 2GB VRAM -> false
        assert!(!has_high_end_gpu(
            &[gpu("Vulkan0", "NVIDIA GeForce GT 1030", "gpu")],
            &[GpuAdapterVram {
                name: "NVIDIA GeForce GT 1030".into(),
                dedicated_vram_bytes: 2 * 1024 * 1024 * 1024,
                is_software: false,
            }]
        ));

        // Low-VRAM integrated GPU (128MB) -> false
        assert!(!has_high_end_gpu(
            &[gpu("Vulkan0", "Intel(R) UHD Graphics", "igpu")],
            &[GpuAdapterVram {
                name: "Intel(R) UHD Graphics".into(),
                dedicated_vram_bytes: 128 * 1024 * 1024,
                is_software: false,
            }]
        ));

        // High-VRAM integrated GPU (4GB+) -> true
        assert!(has_high_end_gpu(
            &[gpu("Vulkan0", "AMD Radeon(TM) 780M Graphics", "igpu")],
            &[GpuAdapterVram {
                name: "AMD Radeon(TM) 780M Graphics".into(),
                dedicated_vram_bytes: 4 * 1024 * 1024 * 1024,
                is_software: false,
            }]
        ));
    }

    #[test]
    fn selects_gpu_or_cpu_bundled_model_and_skips_helpers() {
        let dir = scratch("select");
        write_dummy_ggml(&dir.join(GPU_MODEL_FILENAME));
        write_dummy_ggml(&dir.join(CPU_MODEL_FILENAME));
        write_dummy_ggml(&dir.join("ggml-silero-v6.2.0.bin"));

        assert_eq!(
            select_best_model_in_dir(&dir, true),
            Some(dir.join(GPU_MODEL_FILENAME))
        );
        assert_eq!(
            select_best_model_in_dir(&dir, false),
            Some(dir.join(CPU_MODEL_FILENAME))
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn prefers_sherpa_chinese_dialect_model_when_present() {
        let dir = scratch("sherpa-prio");
        write_dummy_ggml(&dir.join(GPU_MODEL_FILENAME));
        write_dummy_ggml(&dir.join(CPU_MODEL_FILENAME));

        let assets = dir.join("sherpa").join("fr");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("encoder.int8.onnx"), b"enc").unwrap();
        std::fs::write(assets.join("decoder.int8.onnx"), b"dec").unwrap();
        std::fs::write(assets.join("tokens.txt"), b"a 0\n").unwrap();
        std::fs::write(
            dir.join(FIRERED_MODEL_FILENAME),
            r#"{
                "version": 1,
                "id": "firered-asr2-aed-zh",
                "name": "FireRedASR2-AED",
                "engine": "fire_red_asr",
                "encoder": "sherpa/fr/encoder.int8.onnx",
                "decoder": "sherpa/fr/decoder.int8.onnx",
                "tokens": "sherpa/fr/tokens.txt"
            }"#,
        )
        .unwrap();

        assert_eq!(
            select_best_model_in_dir(&dir, true),
            Some(dir.join(FIRERED_MODEL_FILENAME))
        );
        assert_eq!(
            select_best_model_in_dir(&dir, false),
            Some(dir.join(FIRERED_MODEL_FILENAME))
        );
        let relocated = relocate_model_path(r"Z:\Moved\Vibe\models\firered-asr2-aed-zh.sherpa", &dir);
        assert_eq!(relocated, Some(dir.join(FIRERED_MODEL_FILENAME)));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn relocates_model_after_moving_portable_folder() {
        let dir = scratch("relocate");
        write_dummy_ggml(&dir.join(CPU_MODEL_FILENAME));
        let relocated = relocate_model_path(r"X:\OldDrive\Vibe-CN\models\ggml-small.bin", &dir);
        assert_eq!(relocated, Some(dir.join(CPU_MODEL_FILENAME)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn selects_and_relocates_across_writable_user_and_readonly_bundled_dirs() {
        let user_dir = scratch("macos-user");
        let bundled_dir = scratch("macos-bundled");
        write_dummy_ggml(&bundled_dir.join(CPU_MODEL_FILENAME));

        let assets = bundled_dir.join("sherpa").join("fr");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("encoder.int8.onnx"), b"enc").unwrap();
        std::fs::write(assets.join("decoder.int8.onnx"), b"dec").unwrap();
        std::fs::write(assets.join("tokens.txt"), b"a 0\n").unwrap();
        std::fs::write(
            bundled_dir.join(FIRERED_MODEL_FILENAME),
            r#"{
                "version": 1,
                "id": "firered-asr2-aed-zh",
                "name": "FireRedASR2-AED",
                "engine": "fire_red_asr",
                "encoder": "sherpa/fr/encoder.int8.onnx",
                "decoder": "sherpa/fr/decoder.int8.onnx",
                "tokens": "sherpa/fr/tokens.txt"
            }"#,
        )
        .unwrap();

        let dirs = vec![user_dir.clone(), bundled_dir.clone()];
        assert_eq!(
            select_best_model_in_dirs(&dirs, false),
            Some(bundled_dir.join(FIRERED_MODEL_FILENAME))
        );
        // Simulate macOS app moved from AppTranslocation to /Applications/Vibe.app
        let relocated = relocate_model_path_in_dirs(
            "/private/var/folders/xx/AppTranslocation/Vibe.app/Contents/Resources/models/firered-asr2-aed-zh.sherpa",
            &dirs,
        );
        assert_eq!(relocated, Some(bundled_dir.join(FIRERED_MODEL_FILENAME)));

        // Helper model falls back to bundled dir when absent in user dir, prefers user override, and
        // targets user dir when missing everywhere (safe for read-only .app bundles).
        write_dummy_ggml(&bundled_dir.join("ggml-silero-v6.2.0.bin"));
        assert_eq!(
            resolve_helper_model_path_in(&user_dir, Some(&bundled_dir), "ggml-silero-v6.2.0.bin"),
            bundled_dir.join("ggml-silero-v6.2.0.bin")
        );
        assert_eq!(
            resolve_helper_model_path_in(&user_dir, Some(&bundled_dir), "missing-helper.gguf"),
            user_dir.join("missing-helper.gguf")
        );
        write_dummy_ggml(&user_dir.join("ggml-silero-v6.2.0.bin"));
        assert_eq!(
            resolve_helper_model_path_in(&user_dir, Some(&bundled_dir), "ggml-silero-v6.2.0.bin"),
            user_dir.join("ggml-silero-v6.2.0.bin")
        );

        // Rust-side listing discovers bundled models even when user_dir has none, skips helpers,
        // and lets user_dir override duplicate filenames.
        let listed = list_installed_models_in_dirs(&dirs);
        let listed_names: Vec<&str> = listed.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(listed_names, vec![FIRERED_MODEL_FILENAME, CPU_MODEL_FILENAME]);
        assert!(listed.iter().all(|m| m.valid));

        write_dummy_ggml(&user_dir.join(CPU_MODEL_FILENAME));
        let listed_override = list_installed_models_in_dirs(&dirs);
        let small = listed_override.iter().find(|m| m.name == CPU_MODEL_FILENAME).unwrap();
        assert_eq!(small.path, user_dir.join(CPU_MODEL_FILENAME).to_string_lossy());

        std::fs::remove_dir_all(&user_dir).unwrap();
        std::fs::remove_dir_all(&bundled_dir).unwrap();
    }

    #[test]
    fn lazy_gpu_detection_skips_probe_when_sherpa_or_single_whisper_exists() {
        let dir = scratch("lazy-gpu");
        write_dummy_ggml(&dir.join(CPU_MODEL_FILENAME));

        // Only Whisper Small exists -> no GPU probe needed.
        let mut probed = false;
        let selected = select_best_model_with_lazy_gpu(std::slice::from_ref(&dir), || {
            probed = true;
            true
        });
        assert_eq!(selected, Some(dir.join(CPU_MODEL_FILENAME)));
        assert!(!probed, "should not spawn GPU probe when only one Whisper tier is installed");

        // Both Whisper Large v3 Turbo and Small exist (without Sherpa) -> must probe GPU.
        write_dummy_ggml(&dir.join(GPU_MODEL_FILENAME));
        let mut probed = false;
        let selected = select_best_model_with_lazy_gpu(std::slice::from_ref(&dir), || {
            probed = true;
            true
        });
        assert_eq!(selected, Some(dir.join(GPU_MODEL_FILENAME)));
        assert!(probed, "should probe GPU when both Whisper GPU and CPU models compete");

        // Once FireRedASR2-AED is present, it wins immediately without probing GPU.
        let assets = dir.join("sherpa").join("fr");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("encoder.int8.onnx"), b"enc").unwrap();
        std::fs::write(assets.join("decoder.int8.onnx"), b"dec").unwrap();
        std::fs::write(assets.join("tokens.txt"), b"a 0\n").unwrap();
        std::fs::write(
            dir.join(FIRERED_MODEL_FILENAME),
            r#"{
                "version": 1,
                "id": "firered-asr2-aed-zh",
                "name": "FireRedASR2-AED",
                "engine": "fire_red_asr",
                "encoder": "sherpa/fr/encoder.int8.onnx",
                "decoder": "sherpa/fr/decoder.int8.onnx",
                "tokens": "sherpa/fr/tokens.txt"
            }"#,
        )
        .unwrap();

        let mut probed = false;
        let selected = select_best_model_with_lazy_gpu(std::slice::from_ref(&dir), || {
            probed = true;
            true
        });
        assert_eq!(selected, Some(dir.join(FIRERED_MODEL_FILENAME)));
        assert!(!probed, "should not spawn GPU probe when bundled Sherpa model is valid");

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
