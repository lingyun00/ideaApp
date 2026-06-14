use tauri::{Manager, State, Emitter};
use tauri::tray::TrayIconBuilder;
use tauri::menu::{Menu, MenuItem, CheckMenuItem, PredefinedMenuItem};
use tauri::image::Image;
use serde::{Deserialize, Serialize};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[cfg(target_os = "macos")]
use objc2_app_kit::{NSWindow, NSWindowCollectionBehavior, NSPanel, NSWindowStyleMask};
#[cfg(target_os = "macos")]
use objc2::{ClassType, define_class, MainThreadOnly};

// An `NSPanel` subclass whose only job is to answer YES to `canBecomeKeyWindow` /
// `canBecomeMainWindow`.
//
// A *borderless* `NSPanel` answers NO to both by default, which means the panel can
// float on screen but can never take keyboard focus — so clicking the note input or
// typing does nothing (exactly the "点击没反应不能输入" regression). Overriding these
// to YES restores text input while keeping the non-activating, floats-over-fullscreen
// behaviour intact.
#[cfg(target_os = "macos")]
define_class!(
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "IdeasOverlayPanel"]
    struct OverlayPanel;

    impl OverlayPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            true
        }
    }
);

// ===== CGEventTap-based global hotkey (works with Accessory activation policy) =====

#[cfg(target_os = "macos")]
mod hotkey {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::OnceLock;
    use tauri::Manager;

    static APP_HANDLE: OnceLock<tauri::AppHandle> = OnceLock::new();

    type CGEventRef = *mut c_void;
    type CGEventTapProxy = *mut c_void;

    extern "C" {
        fn CGEventTapCreate(
            tap: u32, place: u32, options: u32,
            eventsOfInterest: u64,
            callback: extern "C" fn(CGEventTapProxy, u32, CGEventRef, *mut c_void) -> CGEventRef,
            refcon: *mut c_void,
        ) -> *mut c_void;
        fn CGEventTapEnable(tap: *mut c_void, enable: bool);
        fn CFMachPortCreateRunLoopSource(alloc: *const c_void, port: *mut c_void, order: i64) -> *mut c_void;
        fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
        fn CFRunLoopGetMain() -> *mut c_void;
        fn CGEventGetFlags(event: CGEventRef) -> u64;
        fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
        static kCFRunLoopCommonModes: *const c_void;
    }

    // Store tap ref for re-enabling on timeout
    static TAP_REF: OnceLock<usize> = OnceLock::new();

    extern "C" fn event_tap_callback(
        _proxy: CGEventTapProxy,
        event_type: u32,
        event: CGEventRef,
        _refcon: *mut c_void,
    ) -> CGEventRef {
        // catch_unwind prevents panic from aborting across FFI boundary
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // Re-enable tap if macOS disabled it due to timeout
            if event_type == 0xFFFFFFFE {
                if let Some(&tap_addr) = TAP_REF.get() {
                    unsafe { CGEventTapEnable(tap_addr as *mut c_void, true); }
                }
                return false;
            }
            if event_type != 10 { return false; } // kCGEventKeyDown = 10

            unsafe {
                let flags = CGEventGetFlags(event);
                let keycode = CGEventGetIntegerValueField(event, 9);
                let has_cmd = (flags & (1u64 << 20)) != 0;
                let has_shift = (flags & (1u64 << 17)) != 0;

                if has_cmd && has_shift && keycode == 49 {
                    if let Some(handle) = APP_HANDLE.get() {
                        if let Some(win) = handle.get_webview_window("main") {
                            let is_vis = win.is_visible().unwrap_or(false);
                            if is_vis {
                                super::hide_overlay_window(&win);
                            } else {
                                // Schedule show on main thread — DON'T call from extern "C" callback
                                let inner = handle.clone();
                                handle.run_on_main_thread(move || {
                                    super::show_overlay_activating(&inner);
                                }).ok();
                            }
                        }
                    }
                    return true;
                }
            }
            false
        }));

        match result {
            Ok(true) => ptr::null_mut(),
            _ => event,
        }
    }

    pub fn register(handle: &tauri::AppHandle) {
        APP_HANDLE.set(handle.clone()).ok();
        unsafe {
            let mask: u64 = 1u64 << 10;
            let tap = CGEventTapCreate(0, 0, 0, mask, event_tap_callback, ptr::null_mut());
            if tap.is_null() {
                eprintln!("⚠️  Cannot create event tap — Accessibility permission required.");
                notify_accessibility_needed(handle);
                return;
            }
            TAP_REF.set(tap as usize).ok();
            let source = CFMachPortCreateRunLoopSource(ptr::null(), tap, 0);
            CFRunLoopAddSource(CFRunLoopGetMain(), source, kCFRunLoopCommonModes);
        }
    }

    /// CGEventTap creation failed — almost always a missing Accessibility permission.
    /// Surface a visible, actionable notification (delayed slightly so it lands after
    /// the app has finished launching) instead of only a silent stderr line.
    fn notify_accessibility_needed(handle: &tauri::AppHandle) {
        use tauri_plugin_notification::NotificationExt;
        let h = handle.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let _ = h
                .notification()
                .builder()
                .title("「想法池」需要辅助功能权限")
                .body("全局快捷键 ⇧⌘Space 需要辅助功能权限：系统设置 → 隐私与安全性 → 辅助功能，勾选本应用后重启应用。")
                .show();
        });
    }
}

// ===== Models =====

#[derive(Serialize, Deserialize, Clone)]
struct Idea {
    id: String,
    content: String,
    created_at: String,
    #[serde(default, deserialize_with = "migrate_images")]
    images: Vec<String>,
    tags: Vec<String>,
    #[serde(default = "default_status")]
    status: String,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    due_date: Option<String>,
    #[serde(default)]
    deleted_at: Option<String>,
}

fn default_status() -> String { "pending".to_string() }

fn migrate_images<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where D: serde::Deserializer<'de> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrVec {
        String(Option<String>),
        Vec(Vec<String>),
    }

    match StringOrVec::deserialize(deserializer)? {
        StringOrVec::String(Some(s)) => Ok(vec![s]),
        StringOrVec::String(None) => Ok(vec![]),
        StringOrVec::Vec(v) => Ok(v),
    }
}

// ===== App State =====

struct AppState {
    file_lock: Mutex<()>,
    auto_hide: AtomicBool,
    activating: AtomicBool,
    shown_at_ms: AtomicU64, // timestamp of last window show — blur-handler respects grace period
}

/// The tray menu's "auto-hide" checkbox. Stored at startup so `set_auto_hide`
/// (called by the front-end on load and whenever the preference changes) can
/// mirror the value into the menu's checkmark, keeping tray and UI in sync.
static AUTO_HIDE_ITEM: OnceLock<CheckMenuItem<tauri::Wry>> = OnceLock::new();

// ===== Helpers =====

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn get_data_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn load_ideas_from_file(path: &PathBuf) -> Result<Vec<Idea>, String> {
    if !path.exists() {
        return Ok(vec![]);
    }
    let data = fs::read_to_string(path).map_err(|e| e.to_string())?;
    if data.trim().is_empty() {
        return Ok(vec![]);
    }
    serde_json::from_str(&data).map_err(|e| e.to_string())
}

/// Atomic write: write to .tmp then rename to prevent data corruption on crash
fn atomic_write(path: &PathBuf, content: &str) -> Result<(), String> {
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, content).map_err(|e| e.to_string())?;
    fs::rename(&tmp_path, path).map_err(|e| e.to_string())?;
    Ok(())
}

/// Validate that a file name is safe (no path traversal)
fn validate_image_name(name: &str) -> Result<(), String> {
    if name.contains('/') || name.contains('\\') || name.contains("..") || name.is_empty() {
        return Err("非法的文件名".to_string());
    }
    Ok(())
}

/// Shared backbone for every write command: take the file lock, load ideas, let
/// `f` mutate them (it also gets the data dir for image side-effects), then persist
/// atomically. Each command body only expresses its own change.
fn with_ideas<T>(
    app: &tauri::AppHandle,
    state: &AppState,
    f: impl FnOnce(&mut Vec<Idea>, &Path) -> Result<T, String>,
) -> Result<T, String> {
    let _lock = state.file_lock.lock().unwrap_or_else(|e| e.into_inner());
    let data_dir = get_data_dir(app)?;
    let ideas_file = data_dir.join("ideas.json");
    let mut ideas = load_ideas_from_file(&ideas_file)?;
    let result = f(&mut ideas, &data_dir)?;
    let json = serde_json::to_string_pretty(&ideas).map_err(|e| e.to_string())?;
    atomic_write(&ideas_file, &json)?;
    Ok(result)
}

/// Read-only counterpart of `with_ideas`: load under the lock, hand to `f`, no write.
fn read_ideas<T>(
    app: &tauri::AppHandle,
    state: &AppState,
    f: impl FnOnce(Vec<Idea>) -> T,
) -> Result<T, String> {
    let _lock = state.file_lock.lock().unwrap_or_else(|e| e.into_inner());
    let ideas_file = get_data_dir(app)?.join("ideas.json");
    Ok(f(load_ideas_from_file(&ideas_file)?))
}

/// Decode a base64 PNG into `images/<uuid>.png`, returning the file name.
fn save_image(data_dir: &Path, b64: &str) -> Result<String, String> {
    let images_dir = data_dir.join("images");
    fs::create_dir_all(&images_dir).map_err(|e| e.to_string())?;
    let name = format!("{}.png", uuid::Uuid::new_v4());
    let decoded = BASE64.decode(b64).map_err(|e| e.to_string())?;
    fs::write(images_dir.join(&name), decoded).map_err(|e| e.to_string())?;
    Ok(name)
}

/// Best-effort delete of a physical image file (ignored if already gone).
fn delete_image_file(data_dir: &Path, name: &str) {
    let _ = fs::remove_file(data_dir.join("images").join(name));
}

// ===== Commands =====

#[tauri::command]
fn save_idea(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    content: String,
    image_data: Option<String>,
    tags: Vec<String>,
    due_date: Option<String>,
) -> Result<Idea, String> {
    let idea = with_ideas(&app, &state, |ideas, data_dir| {
        let mut images = Vec::new();
        if let Some(data) = image_data.as_deref().filter(|d| !d.is_empty()) {
            images.push(save_image(data_dir, data)?);
        }
        let idea = Idea {
            id: uuid::Uuid::new_v4().to_string(),
            content,
            created_at: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
            images,
            tags,
            status: "pending".to_string(),
            pinned: false,
            due_date,
            deleted_at: None,
        };
        ideas.insert(0, idea.clone());
        Ok(idea)
    })?;
    // Notify the browse window (if open) to refresh its list live.
    let _ = app.emit("ideas-updated", ());
    Ok(idea)
}

#[tauri::command]
fn load_ideas(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<Vec<Idea>, String> {
    read_ideas(&app, &state, |ideas| {
        ideas.into_iter().filter(|i| i.deleted_at.is_none()).collect()
    })
}

#[tauri::command]
fn update_idea(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
    content: String,
    image_data: Option<String>,
    tags: Vec<String>,
    due_date: Option<String>,
) -> Result<Idea, String> {
    with_ideas(&app, &state, |ideas, data_dir| {
        let new_image = match image_data.as_deref().filter(|d| !d.is_empty()) {
            Some(data) => Some(save_image(data_dir, data)?),
            None => None,
        };
        let idea = ideas.iter_mut().find(|i| i.id == id).ok_or("idea not found")?;
        idea.content = content;
        idea.tags = tags;
        idea.due_date = due_date;
        if let Some(name) = new_image {
            idea.images.push(name);
        }
        Ok(idea.clone())
    })
}

#[tauri::command]
fn update_status(app: tauri::AppHandle, state: State<'_, AppState>, id: String, status: String) -> Result<(), String> {
    with_ideas(&app, &state, |ideas, _| {
        let idea = ideas.iter_mut().find(|i| i.id == id).ok_or("idea not found")?;
        idea.status = status;
        Ok(())
    })
}

#[tauri::command]
fn toggle_pin(app: tauri::AppHandle, state: State<'_, AppState>, id: String) -> Result<bool, String> {
    with_ideas(&app, &state, |ideas, _| {
        let idea = ideas.iter_mut().find(|i| i.id == id).ok_or("idea not found")?;
        idea.pinned = !idea.pinned;
        Ok(idea.pinned)
    })
}

#[tauri::command]
fn add_image(app: tauri::AppHandle, state: State<'_, AppState>, id: String, image_data: String) -> Result<String, String> {
    with_ideas(&app, &state, |ideas, data_dir| {
        let name = save_image(data_dir, &image_data)?;
        let idea = ideas.iter_mut().find(|i| i.id == id).ok_or("idea not found")?;
        idea.images.push(name.clone());
        Ok(name)
    })
}

#[tauri::command]
fn remove_idea_image(app: tauri::AppHandle, state: State<'_, AppState>, id: String, image_name: String) -> Result<(), String> {
    validate_image_name(&image_name)?;
    with_ideas(&app, &state, |ideas, data_dir| {
        delete_image_file(data_dir, &image_name);
        let idea = ideas.iter_mut().find(|i| i.id == id).ok_or("idea not found")?;
        idea.images.retain(|img| img != &image_name);
        Ok(())
    })
}

#[tauri::command]
fn delete_idea(app: tauri::AppHandle, state: State<'_, AppState>, id: String) -> Result<(), String> {
    with_ideas(&app, &state, |ideas, _| {
        let idea = ideas.iter_mut().find(|i| i.id == id).ok_or("idea not found")?;
        // Soft delete: set timestamp instead of removing
        idea.deleted_at = Some(chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string());
        Ok(())
    })
}

#[tauri::command]
fn clear_done_ideas(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<u32, String> {
    with_ideas(&app, &state, |ideas, _| {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let mut count = 0u32;
        for idea in ideas.iter_mut() {
            if idea.status == "done" && idea.deleted_at.is_none() {
                idea.deleted_at = Some(now.clone());
                count += 1;
            }
        }
        Ok(count)
    })
}

#[tauri::command]
fn empty_trash(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<u32, String> {
    with_ideas(&app, &state, |ideas, data_dir| {
        let mut count = 0u32;
        for idea in ideas.iter() {
            if idea.deleted_at.is_some() {
                for img in &idea.images {
                    delete_image_file(data_dir, img);
                }
                count += 1;
            }
        }
        // Remove soft-deleted ideas permanently
        ideas.retain(|i| i.deleted_at.is_none());
        Ok(count)
    })
}

#[tauri::command]
fn get_trash_count(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<u32, String> {
    read_ideas(&app, &state, |ideas| {
        ideas.iter().filter(|i| i.deleted_at.is_some()).count() as u32
    })
}

#[tauri::command]
fn load_trash(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<Vec<Idea>, String> {
    read_ideas(&app, &state, |ideas| {
        ideas.into_iter().filter(|i| i.deleted_at.is_some()).collect()
    })
}

#[tauri::command]
fn restore_idea(app: tauri::AppHandle, state: State<'_, AppState>, id: String) -> Result<(), String> {
    with_ideas(&app, &state, |ideas, _| {
        let idea = ideas.iter_mut().find(|i| i.id == id).ok_or("idea not found")?;
        idea.deleted_at = None;
        Ok(())
    })
}

#[tauri::command]
fn permanently_delete_idea(app: tauri::AppHandle, state: State<'_, AppState>, id: String) -> Result<(), String> {
    with_ideas(&app, &state, |ideas, data_dir| {
        let pos = ideas.iter().position(|i| i.id == id).ok_or("idea not found")?;
        let idea = ideas.remove(pos);
        for img in &idea.images {
            delete_image_file(data_dir, img);
        }
        Ok(())
    })
}

#[tauri::command]
fn rename_tag(app: tauri::AppHandle, state: State<'_, AppState>, old_name: String, new_name: String) -> Result<u32, String> {
    with_ideas(&app, &state, |ideas, _| {
        let mut count = 0u32;
        for idea in ideas.iter_mut() {
            if let Some(pos) = idea.tags.iter().position(|t| t == &old_name) {
                idea.tags[pos] = new_name.clone();
                // Deduplicate in case new_name already exists
                idea.tags.sort();
                idea.tags.dedup();
                count += 1;
            }
        }
        Ok(count)
    })
}

#[tauri::command]
fn delete_tag(app: tauri::AppHandle, state: State<'_, AppState>, tag_name: String) -> Result<u32, String> {
    with_ideas(&app, &state, |ideas, _| {
        let mut count = 0u32;
        for idea in ideas.iter_mut() {
            let before = idea.tags.len();
            idea.tags.retain(|t| t != &tag_name);
            if idea.tags.len() < before {
                count += 1;
            }
        }
        Ok(count)
    })
}

#[tauri::command]
fn set_auto_hide(state: State<'_, AppState>, enabled: bool) -> Result<(), String> {
    state.auto_hide.store(enabled, Ordering::Relaxed);
    // Mirror into the tray menu's checkbox. This command runs off the main
    // thread, so `set_checked` (which marshals to the main thread) is safe here.
    if let Some(item) = AUTO_HIDE_ITEM.get() {
        let _ = item.set_checked(enabled);
    }
    Ok(())
}

#[tauri::command]
fn get_auto_hide(state: State<'_, AppState>) -> Result<bool, String> {
    Ok(state.auto_hide.load(Ordering::Relaxed))
}

/// Open the browse window (capture window's ⌘K, or anywhere the front-end wants
/// to jump to browsing). Capture and browse are decoupled windows now.
#[tauri::command]
fn open_browse(app: tauri::AppHandle) -> Result<(), String> {
    show_browse_window(&app);
    Ok(())
}

/// Summon the capture overlay (browse window's ⌘N → quick-capture a new idea).
/// Commands run off the main thread, so hop to the main thread before touching
/// AppKit (show_overlay_window / hide call orderFront / orderOut directly).
#[tauri::command]
fn show_capture(app: tauri::AppHandle) -> Result<(), String> {
    let h = app.clone();
    app.run_on_main_thread(move || show_overlay_activating(&h)).ok();
    Ok(())
}

/// Hide the capture overlay — used by the front-end's "save & go", ⌘W and Esc.
/// The front-end's own getCurrentWindow().hide() is unreliable on this reclassed
/// NSPanel, so hide via the same native orderOut path the blur handler uses.
#[tauri::command]
fn hide_capture(app: tauri::AppHandle) -> Result<(), String> {
    let h = app.clone();
    app.run_on_main_thread(move || {
        if let Some(win) = h.get_webview_window("main") {
            hide_overlay_window(&win);
        }
    }).ok();
    Ok(())
}

#[tauri::command]
fn get_image_base64(app: tauri::AppHandle, path: String) -> Result<String, String> {
    validate_image_name(&path)?;
    let data_dir = get_data_dir(&app)?;
    let img_path = data_dir.join("images").join(&path);
    let data = fs::read(&img_path).map_err(|e| e.to_string())?;
    Ok(BASE64.encode(&data))
}

/// Read clipboard image via macOS NSPasteboard.
/// Compiles a tiny Swift binary once and reuses it for fast subsequent reads.
#[tauri::command]
fn read_clipboard_image(app: tauri::AppHandle) -> Result<String, String> {
    use std::process::Command;

    let binary_path = get_clipboard_binary_path(&app)?;

    // Check if clipboard has image (quick check via osascript)
    let output = Command::new("osascript")
        .args(&["-e", "return (count of (clipboard info for «class PNGf»)) > 0"])
        .output()
        .map_err(|e| format!("osascript failed: {}", e))?;

    let has_image = String::from_utf8_lossy(&output.stdout).trim() == "true";
    if !has_image {
        return Err("剪贴板中没有图片".to_string());
    }

    // Use cached compiled binary (fast)
    let output = Command::new(&binary_path)
        .output()
        .map_err(|e| format!("执行剪贴板读取失败: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("读取剪贴板图片失败: {}", stderr));
    }

    let b64 = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if b64.is_empty() {
        return Err("剪贴板图片为空".to_string());
    }

    Ok(b64)
}

/// Get path to the cached clipboard reader binary, compiling if needed.
fn get_clipboard_binary_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let data_dir = get_data_dir(app)?;
    let binary_path = data_dir.join("clipboard_reader");

    if binary_path.exists() {
        return Ok(binary_path);
    }

    // Compile Swift binary once
    let swift_code = r#"
import AppKit
import Foundation

let pb = NSPasteboard.general
guard let data = pb.data(forType: .png) else {
    FileHandle.standardError.write(Data("no png data\n".utf8))
    exit(1)
}
let b64 = data.base64EncodedString()
print(b64)
"#;

    let output = std::process::Command::new("swiftc")
        .args(&["-o", binary_path.to_str().unwrap(), "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            if let Some(ref mut stdin) = child.stdin {
                stdin.write_all(swift_code.as_bytes())?;
            }
            child.wait_with_output()
        })
        .map_err(|e| format!("编译剪贴板读取工具失败: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("编译失败: {}", stderr));
    }

    Ok(binary_path)
}

// (helpers defined above: get_data_dir, load_ideas_from_file, atomic_write, validate_image_name)

// ===== macOS: floating overlay window =====

/// Configure the main window ONCE at startup so it behaves like a Slidepad/SideNotes
/// floating panel:
/// - `CanJoinAllSpaces`    → shows on every Space
/// - `FullScreenAuxiliary` → can float ABOVE other apps' fullscreen windows. tao's
///   `set_visible_on_all_workspaces` deliberately omits this flag, so we set the
///   collection behavior here directly.
/// - level `25` (NSStatusWindowLevel) → stays above normal & floating windows
/// - `hidesOnDeactivate = false` → macOS won't auto-hide it; our blur handler does.
///
/// Gets THIS window's NSWindow straight from `ns_window()` — no more iterating
/// `NSApp.windows()` and guessing which one is the main window.
#[cfg(target_os = "macos")]
fn configure_overlay_window(win: &tauri::WebviewWindow) {
    let ptr = match win.ns_window() {
        Ok(p) if !p.is_null() => p,
        _ => return,
    };

    // Turn the window into a NON-ACTIVATING PANEL. This is the keystone for floating
    // ABOVE other apps' fullscreen windows:
    //
    // A plain NSWindow can only receive keyboard focus (needed to type a note) by the
    // app becoming active — and activating an Accessory app while the user is inside a
    // fullscreen app makes macOS animate back to the desktop Space. That's exactly the
    // "呼出时被踢回桌面" bug.
    //
    // `NSWindowStyleMaskNonactivatingPanel` lets the panel become key WITHOUT activating
    // the owning app, so `makeKeyWindow` no longer triggers a Space switch. The mask only
    // takes effect on an NSPanel instance, so we re-class the backing NSWindow to NSPanel
    // first (the Wry window is a plain NSWindow subclass; NSPanel is also an NSWindow
    // subclass, so the memory layout is compatible and the WKWebView subview is untouched).
    //
    // SAFETY: object_setClass is the standard ObjC runtime call for in-place re-classing;
    // we run it once at startup on the main thread before the window is ever shown.
    unsafe {
        extern "C" {
            fn object_setClass(
                obj: *mut std::ffi::c_void,
                cls: *const std::ffi::c_void,
            ) -> *const std::ffi::c_void;
        }
        let panel_class = OverlayPanel::class();
        object_setClass(ptr, (panel_class as *const objc2::runtime::AnyClass).cast());
        let panel: &NSPanel = &*ptr.cast::<NSPanel>();
        panel.setStyleMask(panel.styleMask() | NSWindowStyleMask::NonactivatingPanel);
    }

    // SAFETY: ns_window() returns the NSWindow (now NSPanel) backing this WebviewWindow.
    // We only call AppKit setters on it, from the main thread (startup / main-thread callbacks).
    let ns_window: &NSWindow = unsafe { &*ptr.cast::<NSWindow>() };
    ns_window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    ns_window.setHidesOnDeactivate(false);
    ns_window.setLevel(25); // NSStatusWindowLevel
    // No system shadow: this is a transparent overlay, and macOS would draw the
    // shadow around the whole window rect rather than the floating card. The
    // capture-box uses its own CSS shadow instead.
    ns_window.setHasShadow(false);
}

/// Show the overlay on the CURRENT Space without triggering a Space switch.
///
/// Why we avoid `win.show()` / `win.set_focus()`:
/// - `win.show()`  → tao calls `makeKeyAndOrderFront` via `run_on_main`
///   (async), which can implicitly activate the accessory app and cause
///   macOS to switch Spaces.
/// - `win.set_focus()` → tao explicitly calls
///   `[NSApp activateIgnoringOtherApps:YES]`, which DEFINITELY switches
///   Spaces when the user is in a fullscreen app.
///
/// Instead we use NSWindow-level APIs directly (all synchronous):
/// - `orderFrontRegardless` → brings the window to the front of the
///   CURRENT Space without app activation.  Works with `CanJoinAllSpaces`
///   and `FullScreenAuxiliary` to float above fullscreen apps.
/// - `makeKeyWindow` → gives keyboard focus without activating the app.
///
/// `is_visible()` in tao reads native `[NSWindow isVisible]` (no internal
/// state tracking), so native ordering is fully compatible with Tauri's
/// visibility checks used in the toggle logic.
fn show_overlay_window(win: &tauri::WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        let ptr = match win.ns_window() {
            Ok(p) if !p.is_null() => p,
            _ => return,
        };
        let ns_window: &NSWindow = unsafe { &*ptr.cast::<NSWindow>() };
        // Re-assert collection behavior + level in case anything reset them
        ns_window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        ns_window.setLevel(25); // NSStatusWindowLevel
        ns_window.orderFrontRegardless();
        ns_window.makeKeyWindow();
    }
    #[cfg(not(target_os = "macos"))]
    {
        win.show().ok();
        win.set_focus().ok();
    }
}

/// Hide the overlay using native NSWindow API.
///
/// `win.hide()` calls tao's `order_out_sync` which goes through `run_on_main`
/// (async). Using `orderOut` directly is synchronous and consistent with our
/// native show path. `is_visible()` reads native `isVisible`, so this correctly
/// updates the value that the hotkey/tray toggle logic checks.
#[cfg(target_os = "macos")]
fn hide_overlay_window(win: &tauri::WebviewWindow) {
    if let Ok(ptr) = win.ns_window() {
        if !ptr.is_null() {
            let ns_window: &NSWindow = unsafe { &*ptr.cast::<NSWindow>() };
            ns_window.orderOut(None);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn hide_overlay_window(win: &tauri::WebviewWindow) {
    win.hide().ok();
}

/// Show the overlay and arm the `activating` guard (plus its 500ms reset) so the
/// blur-handler won't immediately hide it. Shared by the tray, the tray menu and
/// the global hotkey so every entry point shows the panel identically.
fn show_overlay_activating(handle: &tauri::AppHandle) {
    let win = match handle.get_webview_window("main") {
        Some(w) => w,
        None => return,
    };
    let state = handle.state::<AppState>();
    state.activating.store(true, Ordering::Relaxed);
    show_overlay_window(&win);
    state.shown_at_ms.store(now_ms(), Ordering::Relaxed);
    let h = handle.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        h.state::<AppState>().activating.store(false, Ordering::Relaxed);
    });
}

/// Toggle overlay visibility — used by the tray left-click and the menu's
/// "show / hide" item.
fn toggle_overlay(handle: &tauri::AppHandle) {
    if let Some(win) = handle.get_webview_window("main") {
        if win.is_visible().unwrap_or(false) {
            hide_overlay_window(&win);
        } else {
            show_overlay_activating(handle);
        }
    }
}

/// Show (and focus) the standalone browse window. Unlike the capture overlay this
/// is an ordinary, resizable, decorated window — no NSPanel / overlay treatment —
/// opened from the tray's "打开浏览" item or the capture window's ⌘K.
fn show_browse_window(handle: &tauri::AppHandle) {
    if let Some(win) = handle.get_webview_window("browse") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

// ===== Main =====

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_notification::init())
        .manage(AppState {
            file_lock: Mutex::new(()),
            auto_hide: AtomicBool::new(true),
            activating: AtomicBool::new(true), // true initially to block blur-handler during startup
            shown_at_ms: AtomicU64::new(0),
        })
        .setup(|app| {
            let data_dir = app.path().app_data_dir().unwrap();
            fs::create_dir_all(&data_dir).ok();

            // Auto-clean: remove soft-deleted ideas older than 30 days
            let ideas_file = data_dir.join("ideas.json");
            if ideas_file.exists() {
                if let Ok(mut ideas) = load_ideas_from_file(&ideas_file) {
                    let now = chrono::Local::now();
                    let mut cleaned = 0u32;
                    let mut images_to_delete: Vec<String> = Vec::new();
                    ideas.retain(|idea| {
                        if let Some(ref deleted_at) = idea.deleted_at {
                            if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(deleted_at, "%Y-%m-%d %H:%M:%S") {
                                // `.single()` not `.unwrap()`: a DST transition can make the
                                // local time ambiguous/nonexistent — skip cleanup, don't panic.
                                if let Some(deleted_time) = dt.and_local_timezone(chrono::Local).single() {
                                    if now.signed_duration_since(deleted_time).num_days() > 30 {
                                        images_to_delete.extend(idea.images.clone());
                                        cleaned += 1;
                                        return false;
                                    }
                                }
                            }
                        }
                        true
                    });
                    if cleaned > 0 {
                        for img in &images_to_delete {
                            let img_path = data_dir.join("images").join(img);
                            let _ = fs::remove_file(img_path);
                        }
                        if let Ok(json) = serde_json::to_string_pretty(&ideas) {
                            let _ = atomic_write(&ideas_file, &json);
                        }
                    }
                }
            }

            // Global shortcut: Cmd+Shift+Space via CGEventTap (works with Accessory policy)
            #[cfg(target_os = "macos")]
            hotkey::register(app.handle());

            // ===== Tray icon =====
            // ONE tray (id "main") with an explicit icon. Left-click toggles the
            // overlay; right-click opens a menu. The duplicate auto-tray that the
            // old `tauri.conf.json` `trayIcon` block used to spawn — which carried
            // no click handler and was the "icon that did nothing" — has been
            // removed, so there's no longer a second, dead icon beside this one.
            let auto_hide_now = app.state::<AppState>().auto_hide.load(Ordering::Relaxed);
            let mi_toggle = MenuItem::with_id(app, "tray_toggle", "呼出 / 隐藏想法池", true, None::<&str>)?;
            let mi_browse = MenuItem::with_id(app, "tray_browse", "打开浏览界面", true, None::<&str>)?;
            let mi_autohide = CheckMenuItem::with_id(app, "tray_autohide", "失焦时自动隐藏", true, auto_hide_now, None::<&str>)?;
            let mi_quit = MenuItem::with_id(app, "tray_quit", "退出想法池", true, None::<&str>)?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            let tray_menu = Menu::with_items(app, &[&mi_toggle, &mi_browse, &sep1, &mi_autohide, &sep2, &mi_quit])?;
            // Remember the check item so `set_auto_hide` can keep its checkmark in
            // sync with the front-end's stored preference.
            AUTO_HIDE_ITEM.set(mi_autohide).ok();

            TrayIconBuilder::with_id("main")
                .icon(Image::from_bytes(include_bytes!("../icons/icon.png")).expect("tray icon decode failed"))
                .icon_as_template(true)
                .tooltip("想法池（⇧⌘Space 呼出）")
                .menu(&tray_menu)
                .show_menu_on_left_click(true)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "tray_toggle" => toggle_overlay(app),
                    "tray_browse" => show_browse_window(app),
                    "tray_autohide" => {
                        let next = !app.state::<AppState>().auto_hide.load(Ordering::Relaxed);
                        app.state::<AppState>().auto_hide.store(next, Ordering::Relaxed);
                        let _ = app.emit("tray:auto-hide-changed", next);
                        // set_checked marshals to the main thread and blocks on the
                        // reply; we're already ON the main thread here, so doing it
                        // inline would deadlock. Hand it to a worker thread instead.
                        std::thread::spawn(move || {
                            if let Some(item) = AUTO_HIDE_ITEM.get() {
                                let _ = item.set_checked(next);
                            }
                        });
                    }
                    "tray_quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;

            // Window event handlers
            let win = app.get_webview_window("main").unwrap();

            let win_close = win.clone();
            let win_blur = win.clone();
            let blur_handle = app.handle().clone();
            win.on_window_event(move |event| {
                match event {
                    tauri::WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        hide_overlay_window(&win_close);
                    }
                    tauri::WindowEvent::Focused(false) => {
                        let state = blur_handle.state::<AppState>();
                        if state.activating.load(Ordering::Relaxed) { return; }
                        let auto_hide = state.auto_hide.load(Ordering::Relaxed);
                        if !auto_hide { return; }
                        // Short grace so the brief blur during show() doesn't hide it.
                        let shown = state.shown_at_ms.load(Ordering::Relaxed);
                        if shown > 0 && now_ms().saturating_sub(shown) < 400 { return; }
                        // This callback already runs on the main thread, so hide right
                        // here, synchronously. The previous worker-thread + run_on_main
                        // path is what made hiding lag 5s+: once the app lost focus its
                        // run loop went idle and the queued hide task just sat there.
                        hide_overlay_window(&win_blur);
                    }
                    _ => {}
                }
            });

            // Browse window: it's an ordinary window (no overlay/auto-hide). Closing
            // it just hides it so the app keeps living in the tray.
            if let Some(browse_win) = app.get_webview_window("browse") {
                let bw = browse_win.clone();
                browse_win.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = bw.hide();
                    }
                });
            }

            // macOS: make the app a true accessory + turn the window into a floating
            // overlay panel — the keystone for the Slidepad/SideNotes behaviour.
            #[cfg(target_os = "macos")]
            {
                // Accessory: no Dock icon, no Cmd-Tab entry, and showing the panel
                // does NOT switch Spaces or demote the foreground app.
                app.set_activation_policy(tauri::ActivationPolicy::Accessory);
                // Float above everything, including other apps' fullscreen windows.
                configure_overlay_window(&win);

                // Browse window: an ordinary resizable window, but under the accessory
                // policy macOS hides it when the app loses focus. Turn that off so you
                // can organize ideas and look at something else side by side without
                // the browse window vanishing. (Capture-window logic is untouched.)
                if let Some(bw) = app.get_webview_window("browse") {
                    if let Ok(ptr) = bw.ns_window() {
                        if !ptr.is_null() {
                            let ns: &NSWindow = unsafe { &*ptr.cast::<NSWindow>() };
                            ns.setHidesOnDeactivate(false);
                        }
                    }
                }

                // Block the blur-handler from auto-hiding the window during startup.
                app.state::<AppState>().activating.store(true, Ordering::Relaxed);
                app.state::<AppState>().shown_at_ms.store(now_ms(), Ordering::Relaxed);
                let reset_handle = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(3000));
                    reset_handle.state::<AppState>().activating.store(false, Ordering::Relaxed);
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            save_idea,
            load_ideas,
            update_idea,
            update_status,
            toggle_pin,
            add_image,
            remove_idea_image,
            delete_idea,
            clear_done_ideas,
            empty_trash,
            get_trash_count,
            load_trash,
            restore_idea,
            permanently_delete_idea,
            rename_tag,
            delete_tag,
            set_auto_hide,
            get_auto_hide,
            open_browse,
            show_capture,
            hide_capture,
            get_image_base64,
            read_clipboard_image,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app_handle, event| {
            // Menubar/tray app: closing a window or pressing ⌘Q must NOT quit the
            // app — it lives in the tray. `ExitRequested` carries `code: None` for
            // those user-driven cases and `code: Some(_)` only when WE call
            // `app.exit()` (the tray's "退出" item). So we prevent the former and
            // let the latter through; the window is hidden so it visually "closes".
            if let tauri::RunEvent::ExitRequested { code: None, api, .. } = event {
                api.prevent_exit();
                if let Some(win) = app_handle.get_webview_window("main") {
                    hide_overlay_window(&win);
                }
                if let Some(win) = app_handle.get_webview_window("browse") {
                    let _ = win.hide();
                }
            }
        });
}
