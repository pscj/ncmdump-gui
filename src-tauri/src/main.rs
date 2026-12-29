#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod flac_lyrics;

use serde::Serialize;
use std::collections::{HashSet, VecDeque};
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use tauri::{Emitter, Manager};

#[derive(Serialize)]
struct FileEntry {
    path: String,
    name: String,
    size: u64,
}

#[derive(Serialize)]
struct ScanResult {
    files: Vec<FileEntry>,
    warnings: Vec<String>,
}

#[derive(Clone, Serialize)]
struct ConversionEvent {
    kind: String,
    path: String,
    message: String,
    cancelled: bool,
}

#[derive(Default)]
struct RunState {
    running: bool,
    cancel: Option<Arc<AtomicBool>>,
}

fn is_ncm(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext == "ncm")
}

fn scan_inputs(paths: &[String]) -> ScanResult {
    let mut files = Vec::new();
    let mut warnings = Vec::new();
    let mut seen = HashSet::new();
    let mut stack: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    while let Some(path) = stack.pop() {
        let metadata = match fs::metadata(&path) {
            Ok(meta) => meta,
            Err(error) => {
                warnings.push(format!("无法读取 {}：{}", path.display(), error));
                continue;
            }
        };
        if metadata.is_dir() {
            match fs::read_dir(&path) {
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Ok(entry) => {
                                // Skip directory symlinks so a link cannot recurse forever.
                                if entry.file_type().is_ok_and(|kind| kind.is_symlink()) { continue; }
                                stack.push(entry.path());
                            }
                            Err(error) => warnings.push(format!("读取 {} 失败：{}", path.display(), error)),
                        }
                    }
                }
                Err(error) => warnings.push(format!("无法打开 {}：{}", path.display(), error)),
            }
        } else if metadata.is_file() && is_ncm(&path) {
            let absolute = fs::canonicalize(&path).unwrap_or(path);
            let value = absolute.to_string_lossy().into_owned();
            if seen.insert(value.clone()) {
                files.push(FileEntry {
                    name: absolute.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                    path: value,
                    size: metadata.len(),
                });
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    ScanResult { files, warnings }
}

#[tauri::command]
fn scan_paths(paths: Vec<String>) -> ScanResult {
    scan_inputs(&paths)
}

fn find_ncmdump() -> Option<PathBuf> {
    let filename = if cfg!(windows) { "ncmdump.exe" } else { "ncmdump" };
    let mut directories = Vec::new();
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            directories.push(dir.to_path_buf());
            // macOS bundle: <app>.app/Contents/MacOS/<gui> -> directory beside .app.
            if cfg!(target_os = "macos") {
                if let Some(outside_app) = dir.parent().and_then(Path::parent).and_then(Path::parent) {
                    directories.push(outside_app.to_path_buf());
                }
            }
        }
    }
    if let Ok(cwd) = env::current_dir() { directories.push(cwd); }
    #[cfg(target_os = "macos")]
    {
        // Finder 启动的应用通常没有 shell 的 PATH，因此也检查常见的包管理器安装目录。
        directories.extend(["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"].map(PathBuf::from));
    }
    if let Some(path) = env::var_os("PATH") { directories.extend(env::split_paths(&path)); }
    directories.into_iter().map(|dir| dir.join(filename)).find(|candidate| candidate.is_file())
}

fn emit(app: &tauri::AppHandle, kind: &str, path: &Path, message: String) {
    let _ = app.emit("conversion-event", ConversionEvent {
        kind: kind.into(), path: path.to_string_lossy().into_owned(), message, cancelled: false,
    });
}

fn cleanup_converted(path: &Path, delete_ncm: bool, delete_lrc: bool) -> Vec<String> {
    let mut warnings = Vec::new();
    if delete_lrc {
        let lrc = path.with_extension("lrc");
        match fs::remove_file(&lrc) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => warnings.push(format!("删除 LRC 失败：{}（{}）", lrc.display(), error)),
        }
    }
    if delete_ncm {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) => warnings.push(format!("删除 NCM 失败：{}（{}）", path.display(), error)),
        }
    }
    warnings
}

enum LyricsOutcome {
    Missing,
    Embedded,
    NonFlac,
}

fn embed_lyrics(path: &Path) -> Result<LyricsOutcome, String> {
    let lrc = path.with_extension("lrc");
    let lyrics = match fs::read_to_string(&lrc) {
        Ok(lyrics) => lyrics,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(LyricsOutcome::Missing),
        Err(error) => return Err(format!("读取 {} 失败：{error}", lrc.display())),
    };
    let flac = path.with_extension("flac");
    if !flac.is_file() {
        if path.with_extension("mp3").is_file() { return Ok(LyricsOutcome::NonFlac); }
        return Err(format!("找不到转换后的 FLAC：{}", flac.display()));
    }
    flac_lyrics::write_lyrics(&flac, &lyrics)
        .map_err(|error| format!("写入 {} 失败：{error}", flac.display()))?;
    Ok(LyricsOutcome::Embedded)
}

#[tauri::command]
fn start_conversion(app: tauri::AppHandle, state: tauri::State<'_, Arc<Mutex<RunState>>>, paths: Vec<String>, write_lyrics: bool, delete_ncm: bool, delete_lrc: bool) -> Result<(), String> {
    if paths.is_empty() { return Err("请先添加 NCM 文件".into()); }
    let executable = find_ncmdump().ok_or("找不到 ncmdump。请将它放在应用旁、当前文件夹，或加入 PATH。")?;
    let mut run = state.lock().map_err(|_| "任务状态不可用")?;
    if run.running { return Err("已有转换任务正在运行".into()); }
    let cancel = Arc::new(AtomicBool::new(false));
    run.running = true;
    run.cancel = Some(cancel.clone());
    drop(run);
    let state = state.inner().clone();
    thread::spawn(move || {
        let queue = Arc::new(Mutex::new(VecDeque::from(paths)));
        let total = queue.lock().map(|q| q.len()).unwrap_or(0);
        let available_workers = thread::available_parallelism().map_or(1, |count| count.get());
        let worker_count = total.min(available_workers);
        let _ = app.emit("conversion-event", ConversionEvent {
            kind: "started".into(), path: String::new(),
            message: format!("开始转换 {total} 个文件，最多 {worker_count} 个并行"),
            cancelled: false,
        });
        let mut workers = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let queue = queue.clone();
            let cancel = cancel.clone();
            let executable = executable.clone();
            let app = app.clone();
            workers.push(thread::spawn(move || loop {
                if cancel.load(Ordering::SeqCst) { break; }
                let path = {
                    let mut queue = match queue.lock() { Ok(q) => q, Err(_) => break };
                    if cancel.load(Ordering::SeqCst) { break; }
                    match queue.pop_front() { Some(path) => PathBuf::from(path), None => break }
                };
                emit(&app, "running", &path, format!("开始转换：{}", path.display()));
                let result = Command::new(&executable).arg(&path).output();
                match result {
                    Ok(output) if output.status.success()
                        && String::from_utf8_lossy(&output.stdout).contains("[Done]") => {
                        let lyrics_outcome = if write_lyrics {
                            match embed_lyrics(&path) {
                                Ok(outcome) => outcome,
                                Err(error) => {
                                    emit(&app, "failed", &path, format!("转换成功，但写入歌词失败：{}（{}）；已保留 NCM 和 LRC", path.display(), error));
                                    continue;
                                }
                            }
                        } else { LyricsOutcome::Missing };
                        let keep_lrc = write_lyrics && matches!(lyrics_outcome, LyricsOutcome::NonFlac);
                        let warnings = cleanup_converted(&path, delete_ncm, delete_lrc && !keep_lrc);
                        let mut message = format!("转换完成：{}", path.display());
                        if write_lyrics {
                            match lyrics_outcome {
                                LyricsOutcome::Embedded => message.push_str("；已写入歌词"),
                                LyricsOutcome::Missing => message.push_str("；未找到同名 LRC"),
                                LyricsOutcome::NonFlac => message.push_str("；输出为 MP3，未写入歌词，已保留 LRC"),
                            }
                        }
                        if !warnings.is_empty() { message.push_str(&format!("；{}", warnings.join("；"))); }
                        emit(&app, "done", &path, message);
                    }
                    Ok(output) => {
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        let detail = stderr.trim();
                        let detail = if detail.is_empty() {
                            if output.status.success() { "ncmdump 未报告转换成功".to_string() }
                            else { format!("退出码：{}", output.status) }
                        } else { detail.to_string() };
                        emit(&app, "failed", &path, format!("转换失败：{}（{}）", path.display(), detail));
                    }
                    Err(error) => emit(&app, "failed", &path, format!("启动 ncmdump 失败：{}（{}）", path.display(), error)),
                }
            }));
        }
        for worker in workers { let _ = worker.join(); }
        let was_cancelled = cancel.load(Ordering::SeqCst);
        if let Ok(mut run) = state.lock() { run.running = false; run.cancel = None; }
        let _ = app.emit("conversion-event", ConversionEvent {
            kind: "finished".into(), path: String::new(),
            message: if was_cancelled { "转换已停止".into() } else { "全部转换任务已完成".into() },
            cancelled: was_cancelled,
        });
    });
    Ok(())
}

#[tauri::command]
fn stop_conversion(state: tauri::State<'_, Arc<Mutex<RunState>>>) -> Result<(), String> {
    let run = state.lock().map_err(|_| "任务状态不可用")?;
    if let Some(cancel) = &run.cancel { cancel.store(true, Ordering::SeqCst); }
    Ok(())
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .manage(Arc::new(Mutex::new(RunState::default())))
        .invoke_handler(tauri::generate_handler![scan_paths, start_conversion, stop_conversion])
        .run(tauri::generate_context!())
        .expect("failed to run NCM GUI");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_nested_ncm_files_without_duplicates() {
        let root = env::temp_dir().join(format!("ncm-gui-scan-{}", std::process::id()));
        let nested = root.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.join("a.ncm"), b"a").unwrap();
        fs::write(nested.join("b.ncm"), b"bb").unwrap();
        fs::write(nested.join("skip.txt"), b"x").unwrap();
        let result = scan_inputs(&[root.to_string_lossy().into_owned(), root.join("a.ncm").to_string_lossy().into_owned()]);
        assert_eq!(result.files.len(), 2);
        assert!(result.warnings.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cleanup_only_removes_selected_files() {
        let root = env::temp_dir().join(format!("ncm-gui-cleanup-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let ncm = root.join("song.ncm");
        let lrc = root.join("song.lrc");
        let other = root.join("other.lrc");
        fs::write(&ncm, b"ncm").unwrap();
        fs::write(&lrc, b"lrc").unwrap();
        fs::write(&other, b"other").unwrap();
        assert!(cleanup_converted(&ncm, false, true).is_empty());
        assert!(ncm.exists());
        assert!(!lrc.exists());
        assert!(other.exists());
        assert!(cleanup_converted(&ncm, true, false).is_empty());
        assert!(!ncm.exists());
        assert!(other.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn embeds_lyrics_before_source_cleanup() {
        let root = env::temp_dir().join(format!("ncm-gui-embed-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let ncm = root.join("song.ncm");
        let lrc = root.join("song.lrc");
        let flac = root.join("song.flac");
        fs::write(&ncm, b"source").unwrap();
        fs::write(&lrc, b"{\"t\":1000,\"c\":[{\"tx\":\"test\"}]}\n").unwrap();
        let mut flac_data = b"fLaC".to_vec();
        flac_data.extend_from_slice(&[0x80, 0, 0, 34]);
        flac_data.extend_from_slice(&[0; 34]);
        flac_data.extend_from_slice(b"audio");
        fs::write(&flac, flac_data).unwrap();

        assert!(matches!(embed_lyrics(&ncm).unwrap(), LyricsOutcome::Embedded));
        assert!(fs::read(&flac).unwrap().windows(b"LYRICS=[00:01.00]test".len()).any(|part| part == b"LYRICS=[00:01.00]test"));
        assert!(cleanup_converted(&ncm, true, true).is_empty());
        assert!(!ncm.exists());
        assert!(!lrc.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn malformed_lyrics_leave_sources_available() {
        let root = env::temp_dir().join(format!("ncm-gui-embed-error-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let ncm = root.join("song.ncm");
        let lrc = root.join("song.lrc");
        let flac = root.join("song.flac");
        fs::write(&ncm, b"source").unwrap();
        fs::write(&lrc, b"{\"t\":1000,\"c\":[").unwrap();
        fs::write(&flac, b"fLaC\x80\0\0\x22").unwrap();
        assert!(embed_lyrics(&ncm).is_err());
        assert!(ncm.exists());
        assert!(lrc.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
