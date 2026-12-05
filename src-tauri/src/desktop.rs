use logsearch_desktop::{
    search::{FileOutcome, SearchOptions},
    sources,
    workspace::{FilterResults, Workspace},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, FilePath};

#[derive(Default)]
struct Desktop {
    data: Arc<Workspace>,
    auxiliary: Mutex<HashMap<AuxLane, (u64, Arc<AtomicBool>)>>,
    readers: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

#[derive(Deserialize, Hash, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum AuxLane {
    Find,
    Filter,
}

impl Desktop {
    fn aux_token(&self, lane: AuxLane, generation: u64, cancelled: bool) -> Arc<AtomicBool> {
        let mut lanes = self.auxiliary.lock().unwrap();
        if let Some((current, token)) = lanes.get(&lane) {
            if *current > generation {
                return Arc::new(AtomicBool::new(true));
            }
            if *current == generation {
                if cancelled {
                    token.store(true, Ordering::Release);
                }
                return token.clone();
            }
            token.store(true, Ordering::Release);
        }
        let token = Arc::new(AtomicBool::new(cancelled));
        lanes.insert(lane, (generation, token.clone()));
        token
    }
}

#[tauri::command]
fn cancel_aux(state: State<'_, Desktop>, lane: AuxLane, generation: u64) {
    state.aux_token(lane, generation, true);
}

#[tauri::command]
async fn find_in_file(
    state: State<'_, Desktop>,
    key: String,
    needle: String,
    encoding: String,
    generation: u64,
) -> Result<FileOutcome, String> {
    let data = state.data.clone();
    let token = state.aux_token(AuxLane::Find, generation, false);
    background(move || data.find_in_file(&key, &needle, &encoding, &token)).await
}

#[tauri::command]
async fn filter_results(
    state: State<'_, Desktop>,
    request_id: u64,
    needle: String,
    generation: u64,
) -> Result<FilterResults, String> {
    let data = state.data.clone();
    let token = state.aux_token(AuxLane::Filter, generation, false);
    background(move || data.filter_results(request_id, &needle, &token)).await
}

async fn background<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(job)
        .await
        .map_err(|e| e.to_string())?
}

fn local_path(path: FilePath) -> Result<PathBuf, String> {
    path.into_path().map_err(|e| e.to_string())
}

#[tauri::command]
async fn add_sources(
    state: State<'_, Desktop>,
    paths: Vec<String>,
) -> Result<Vec<sources::SourceNode>, String> {
    let data = state.data.clone();
    background(move || data.add(&paths)).await
}

#[tauri::command]
async fn pick_sources(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, Desktop>,
    directories: bool,
) -> Result<Option<Vec<sources::SourceNode>>, String> {
    let data = state.data.clone();
    background(move || {
        let dialog = app.dialog().file().set_parent(&window);
        let selected = if directories {
            dialog.set_title("选择日志文件夹").blocking_pick_folders()
        } else {
            dialog.set_title("选择日志或压缩包").blocking_pick_files()
        };
        let Some(selected) = selected else {
            return Ok(None);
        };
        let paths = selected
            .into_iter()
            .map(|p| local_path(p).map(|p| p.to_string_lossy().into_owned()))
            .collect::<Result<Vec<_>, _>>()?;
        data.add(&paths).map(Some)
    })
    .await
}

#[tauri::command]
fn remove_source(
    state: State<'_, Desktop>,
    key: String,
) -> Result<Vec<sources::SourceNode>, String> {
    state.data.remove(&key)
}

#[tauri::command]
fn start_search(
    app: AppHandle,
    state: State<'_, Desktop>,
    request_id: u64,
    query: SearchOptions,
) -> Result<(), String> {
    let (run, compiled) = state.data.begin(request_id, &query)?;
    tauri::async_runtime::spawn_blocking(move || {
        run.execute(&compiled, &query.encoding, |event| {
            let _ = app.emit_to("main", "search-update", &event);
        });
    });
    Ok(())
}

#[tauri::command]
fn stop_search(state: State<'_, Desktop>, request_id: u64) {
    state.data.stop(request_id);
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn read_window(
    state: State<'_, Desktop>,
    key: String,
    start_line: usize,
    count: usize,
    encoding: Option<String>,
    focus_line: Option<usize>,
    focus_column: Option<usize>,
    lane: Option<String>,
) -> Result<sources::ReadWindow, String> {
    let node = state.data.node(&key)?;
    let token = Arc::new(AtomicBool::new(false));
    if let Some(name @ ("viewer" | "context")) = lane.as_deref() {
        if let Some(previous) = state
            .readers
            .lock()
            .unwrap()
            .insert(name.into(), token.clone())
        {
            previous.store(true, Ordering::Release);
        }
    }
    background(move || {
        sources::read_window(
            &node,
            encoding.as_deref(),
            start_line.max(1),
            count.clamp(1, 1000),
            focus_line.unwrap_or(0),
            focus_column.unwrap_or(0),
            &token,
        )
        .map_err(|e| e.to_string())
    })
    .await
}

#[derive(Serialize)]
struct SourceInfo {
    path: String,
    size: i64,
    encoding: String,
}

#[tauri::command]
async fn source_info(state: State<'_, Desktop>, key: String) -> Result<SourceInfo, String> {
    let node = state.data.node(&key)?;
    background(move || {
        let encoding = if node.children.is_none() {
            sources::probe_encoding(&node).map_err(|e| e.to_string())?
        } else {
            String::new()
        };
        Ok(SourceInfo {
            path: node.display_path(),
            size: node.size,
            encoding,
        })
    })
    .await
}

#[tauri::command]
fn reveal_source(state: State<'_, Desktop>, key: String) -> Result<(), String> {
    let node = state.data.node(&key)?;
    let disk = node.disk_path();
    let folder = if disk.is_dir() {
        disk
    } else {
        disk.parent().ok_or("文件所在目录不可用")?
    };
    std::process::Command::new("explorer.exe")
        .arg(folder)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn export_hits(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, Desktop>,
    request_id: u64,
) -> Result<Option<String>, String> {
    let data = state.data.clone();
    background(move || {
        let output = app
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("导出命中结果")
            .set_file_name("日志检索结果.csv")
            .add_filter("CSV 文件", &["csv"])
            .add_filter("制表符文本", &["txt"])
            .blocking_save_file();
        let Some(output) = output else {
            return Ok(None);
        };
        let path = local_path(output)?;
        data.export(request_id, &path)?;
        Ok(Some(path.to_string_lossy().into_owned()))
    })
    .await
}

#[tauri::command]
fn load_preferences() -> serde_json::Value {
    std::env::var_os("USERPROFILE")
        .map(|home| PathBuf::from(home).join(".logsearch_tool_preferences.json"))
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

#[derive(Serialize, Deserialize)]
struct WindowPlacement {
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    maximized: bool,
}

fn placement_path(app: &AppHandle) -> Option<PathBuf> {
    Some(app.path().app_local_data_dir().ok()?.join("window.json"))
}

fn previous_placement(app: &AppHandle) -> Option<WindowPlacement> {
    if let Some(saved) = placement_path(app)
        .and_then(|p| fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
    {
        return Some(saved);
    }
    let prefs = load_preferences();
    let geometry = prefs.pointer("/settings/geometry")?.as_str()?;
    let bounds = regex::Regex::new(r"^(\d+)x(\d+)([+-]\d+)([+-]\d+)$")
        .ok()?
        .captures(geometry)?;
    Some(WindowPlacement {
        width: bounds[1].parse().ok()?,
        height: bounds[2].parse().ok()?,
        x: bounds[3].parse().ok()?,
        y: bounds[4].parse().ok()?,
        maximized: false,
    })
}

fn restore_window(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let Some(p) = previous_placement(app) else {
        return;
    };
    if let Ok(monitors) = window.available_monitors() {
        let visible = monitors.iter().any(|m| {
            let (x, y) = (i64::from(p.x), i64::from(p.y));
            let at = m.position();
            let size = m.size();
            x >= i64::from(at.x)
                && y >= i64::from(at.y)
                && x + 100 < i64::from(at.x) + i64::from(size.width)
                && y + 60 < i64::from(at.y) + i64::from(size.height)
        });
        if visible && (500..=16000).contains(&p.width) && (350..=10000).contains(&p.height) {
            let _ = window.set_size(tauri::PhysicalSize::new(p.width, p.height));
            let _ = window.set_position(tauri::PhysicalPosition::new(p.x, p.y));
        }
    }
    if p.maximized {
        let _ = window.maximize();
    }
}

fn save_window(window: &tauri::Window) {
    if window.is_minimized().unwrap_or(true) {
        return;
    }
    let Some(path) = placement_path(window.app_handle()) else {
        return;
    };
    let (Ok(size), Ok(pos), Ok(maximized)) = (
        window.inner_size(),
        window.outer_position(),
        window.is_maximized(),
    ) else {
        return;
    };
    let mut p = WindowPlacement {
        width: size.width,
        height: size.height,
        x: pos.x,
        y: pos.y,
        maximized,
    };
    if maximized {
        if let Some(saved) = previous_placement(window.app_handle()) {
            p = WindowPlacement { maximized, ..saved };
        }
    }
    if let (Some(dir), Ok(bytes)) = (path.parent(), serde_json::to_vec(&p)) {
        if fs::create_dir_all(dir).is_ok() {
            let _ = fs::write(path, bytes);
        }
    }
}

pub fn run() {
    tauri::Builder::default()
        .manage(Desktop::default())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            restore_window(app.handle());
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                save_window(window);
            }
        })
        .invoke_handler(tauri::generate_handler![
            add_sources,
            pick_sources,
            remove_source,
            start_search,
            stop_search,
            read_window,
            find_in_file,
            filter_results,
            cancel_aux,
            source_info,
            reveal_source,
            export_hits,
            load_preferences
        ])
        .build(tauri::generate_context!())
        .expect("日志检索工具启动失败")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                let state = app.state::<Desktop>();
                state.data.shutdown();
                for (_, token) in state.auxiliary.lock().unwrap().values() {
                    token.store(true, Ordering::Release);
                }
                for flag in state.readers.lock().unwrap().values() {
                    flag.store(true, Ordering::Release);
                }
                sources::clear_cache();
            }
        });
}
