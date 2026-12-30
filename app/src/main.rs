//! LodiSave for Windows: a tray panel that saves the link or image you copied, captures a screen
//! area, and keeps a library of saves. Saves go to Downloads\LodiSave, next to the browser
//! extension's.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod accounts;
mod clip;
mod defender;
mod drive;
mod gallery;
mod game;
mod host;
mod library;
mod links;
mod faces;

#[tauri::command]
async fn face_count(app: AppHandle, path: String) -> Result<u32, String> {
    let checked = app.state::<Gallery>().check(&path)?;
    tauri::async_runtime::spawn_blocking(move || {
        faces::detect(&checked.to_string_lossy()).map_err(|e| e.to_string())
    }).await.map_err(|e| e.to_string())?
}
mod mp4;
mod recovery;
mod search;
mod share;
mod thumb;
mod update;

use drive::Drive;
use gallery::Gallery;
use library::Store;
use recovery::Recovery;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, State, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tauri_plugin_opener::OpenerExt;
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::core::{HSTRING, PCWSTR};

/// The panel is 380x600; the window adds room for its shadow.
const W: f64 = 404.0;
const H: f64 = 624.0;
const SHORTCUT: &str = "ctrl+alt+l";
const REPO: &str = "https://github.com/jherobred/LodiSave";

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn save_dir(app: &AppHandle) -> PathBuf {
    // LODISAVE_DIR points LodiSave at another folder, to test without touching real saves.
    let dir = std::env::var_os("LODISAVE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| app.path().download_dir().unwrap_or_else(|_| std::env::temp_dir()).join("LodiSave"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Controlled folder access (Windows Security) stops unknown apps from writing to protected
/// folders, and it can protect Downloads. Checking first lets the panel say so instead of failing
/// halfway or quietly settling for a lower-quality file.
pub fn writable(dir: &Path) -> Result<(), String> {
    let probe = dir.join(format!(".lodisave-{}", std::process::id()));
    std::fs::create_dir_all(dir).and_then(|_| std::fs::write(&probe, b"")).map_err(|_| "blocked".to_string())?;
    let _ = std::fs::remove_file(probe);
    Ok(())
}

/// Paths the panel and the gallery hand back must stay inside the save folder or a folder added to
/// the gallery.
fn inside(app: &AppHandle, path: &str) -> Result<PathBuf, String> {
    let dir = save_dir(app);
    library::within(&dir, path).map(|rel| library::at(&dir, &rel)).or_else(|e| app.state::<Gallery>().check(path).map_err(|_| e))
}

/// Several paths from the panel, as paths in the save folder, checked by `inside`'s rule.
fn rels(app: &AppHandle, paths: &[String]) -> Result<Vec<String>, String> {
    let dir = save_dir(app);
    paths.iter().map(|p| library::within(&dir, p)).collect()
}

/// Files a save just made start unmarked in the library, with the link they came from.
fn fresh(app: &AppHandle, paths: &[PathBuf], source: Option<&str>) {
    let paths: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    if let Ok(rels) = rels(app, &paths) {
        app.state::<Store>().fresh(&rels, source);
    }
}

static HIDDEN_AT: AtomicU64 = AtomicU64::new(0);
/// Counts shows, so a close waiting for its animation knows the panel came back meanwhile.
static SHOWN: AtomicU64 = AtomicU64::new(0);

/// Above the tray icon at `anchor`, or at the bottom-right of the screen. A peek shows the panel
/// without taking focus, to report a save that finished in the background.
fn show_panel(app: &AppHandle, anchor: Option<(i32, i32)>, peek: bool) {
    let Some(win) = app.get_webview_window("panel") else { return };
    let monitor = anchor
        .and_then(|(x, y)| app.monitor_from_point(x as f64, y as f64).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    if let Some(m) = monitor {
        let (scale, area) = (m.scale_factor(), m.work_area());
        let (w, h) = ((W * scale).round() as i32, (H * scale).round() as i32);
        let (left, top) = (area.position.x, area.position.y);
        let (right, bottom) = (left + area.size.width as i32, top + area.size.height as i32);
        let x = anchor.map_or(right - w, |(ax, _)| (ax - w / 2).clamp(left, (right - w).max(left)));
        // The taskbar is usually at the bottom; a top taskbar puts the panel under it.
        let y = match anchor {
            Some((_, ay)) if ay < (top + bottom) / 2 => top,
            _ => bottom - h,
        };
        // Windows makes the window at the system scale, which with a 125% laptop screen and a 100%
        // monitor is the wrong size for the monitor it shows on, and a hidden window isn't rescaled.
        // Moved first so any rescale happens, then sized for this monitor, so it fits where it lands.
        let _ = win.set_position(PhysicalPosition::new(x, y));
        let _ = win.set_size(PhysicalSize::new(w as u32, h as u32));
        let _ = win.set_position(PhysicalPosition::new(x, y));
    }
    SHOWN.fetch_add(1, Ordering::SeqCst);
    let _ = win.show();
    if !peek {
        let _ = win.set_focus();
    }
    let _ = win.emit("panel://shown", serde_json::json!({ "peek": peek }));
}

fn hide_panel(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("panel") {
        let _ = win.hide();
    }
}

/// Hides the panel once its closing animation has played, unless it is shown again meanwhile.
fn close_panel(app: &AppHandle) {
    if !panel_visible(app) {
        return;
    }
    let shown = SHOWN.load(Ordering::SeqCst);
    let _ = app.emit_to("panel", "panel://closing", ());
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(140));
        if SHOWN.load(Ordering::SeqCst) == shown {
            hide_panel(&app);
        }
    });
}

/// A save that finished while the panel was away peeks without taking focus. While gaming it
/// waits until the game ends.
static NOTICE: AtomicBool = AtomicBool::new(false);
fn notice(app: &AppHandle) {
    if game::on() {
        NOTICE.store(true, Ordering::SeqCst);
    } else {
        show_panel(app, None, true);
    }
}

fn toggle_panel(app: &AppHandle, anchor: (i32, i32)) {
    let visible = app.get_webview_window("panel").and_then(|w| w.is_visible().ok()).unwrap_or(false);
    // A click on the tray icon blurs the panel first, which hides it. That click meant "close".
    if visible {
        hide_panel(app);
    } else if now_ms().saturating_sub(HIDDEN_AT.load(Ordering::SeqCst)) > 300 {
        show_panel(app, Some(anchor), false);
    }
}

fn panel_visible(app: &AppHandle) -> bool {
    app.get_webview_window("panel").and_then(|w| w.is_visible().ok()).unwrap_or(false)
}

fn start_capture(app: &AppHandle) {
    if let Err(code) = writable(&save_dir(app)) {
        show_panel(app, None, false);
        let _ = app.emit("capture://failed", code);
        return;
    }
    hide_panel(app);
    let app = app.clone();
    std::thread::spawn(move || {
        if let Some(path) = clip::capture(&save_dir(&app)) {
            fresh(&app, std::slice::from_ref(&path), None);
            notice(&app);
            let _ = app.emit("capture://saved", path);
        }
    });
}

#[derive(Serialize)]
struct Clip {
    link: Option<String>,
    image: bool,
}

#[tauri::command]
fn clipboard() -> Clip {
    let link = clip::link();
    let image = link.is_none() && clip::has_image();
    Clip { link, image }
}

#[tauri::command]
async fn save_link(app: AppHandle, url: String, repeat: Option<bool>) -> Result<Vec<PathBuf>, String> {
    if repeat != Some(true) && app.state::<Store>().saved_before(&url) {
        return Err("duplicate".into());
    }
    let (worker, link) = (app.clone(), url.clone());
    let result = tauri::async_runtime::spawn_blocking(move || {
        // The sign-in for the link's site, as a cookies.txt that is deleted when `jar` drops right
        // after the save, a failed one too.
        let jar = accounts::jar(&worker, &url);
        links::save(&worker, &url, &save_dir(&worker), jar.as_ref().map(accounts::Jar::path))
    })
    .await
    .map_err(|e| e.to_string())?;
    if let Ok(paths) = &result {
        fresh(&app, paths, Some(&link));
    }
    if !panel_visible(&app) {
        notice(&app);
    }
    result
}

#[tauri::command]
fn save_clipboard_image(app: AppHandle) -> Result<PathBuf, String> {
    let path = clip::save_image(&save_dir(&app), "Image")?;
    fresh(&app, std::slice::from_ref(&path), None);
    Ok(path)
}

#[tauri::command]
fn capture(app: AppHandle) {
    start_capture(&app);
}

#[derive(Serialize)]
struct Library {
    items: Vec<library::Item>,
    albums: Vec<String>,
    ffmpeg: bool,
}

/// Every save, for the library and the home page's Recent.
#[tauri::command]
fn library(app: AppHandle, store: State<Store>) -> Library {
    let (items, albums) = library::list(&save_dir(&app), &store);
    Library { items, albums, ffmpeg: library::ffmpeg() }
}

/// Marks files as favorites ("fav"), hidden from the home page ("hidden"), blurred ("blur") or
/// shown clear while everything else is blurred ("clear"), or unmarks them.
#[tauri::command]
fn mark(app: AppHandle, store: State<Store>, paths: Vec<String>, what: String, on: bool) -> Result<(), String> {
    let rels = rels(&app, &paths)?;
    match what.as_str() {
        "fav" => store.edit(&rels, |m| m.fav = on),
        "hidden" => store.edit(&rels, |m| m.hidden = on),
        "blur" => store.edit(&rels, |m| m.blur = on),
        "clear" => store.edit(&rels, |m| m.clear = on),
        _ => return Err("what".into()),
    }
    Ok(())
}

#[tauri::command]
fn rename(app: AppHandle, store: State<Store>, path: String, name: String) -> Result<PathBuf, String> {
    let dir = save_dir(&app);
    let rel = library::within(&dir, &path)?;
    library::rename(&dir, &store, &rel, &name).map(|r| library::at(&dir, &r))
}

/// Moves files into an album, or back to the main folder when `album` is empty.
#[tauri::command]
fn move_to(app: AppHandle, store: State<Store>, paths: Vec<String>, album: String) -> Result<Vec<PathBuf>, String> {
    let dir = save_dir(&app);
    let moved = library::move_to(&dir, &store, &rels(&app, &paths)?, &album)?;
    Ok(moved.iter().map(|r| library::at(&dir, r)).collect())
}

#[tauri::command]
fn create_album(app: AppHandle, name: String) -> Result<String, String> {
    library::create_album(&save_dir(&app), &name)
}

#[tauri::command]
fn rename_album(app: AppHandle, store: State<Store>, old: String, new: String) -> Result<String, String> {
    library::rename_album(&save_dir(&app), &store, &old, &new)
}

#[tauri::command]
fn delete_album(app: AppHandle, store: State<Store>, name: String) -> Result<(), String> {
    library::delete_album(&save_dir(&app), &store, &name)
}

/// Sends files to the Recycle Bin.
#[tauri::command]
async fn trash(app: AppHandle, paths: Vec<String>) -> Result<(), String> {
    let files = paths.iter().map(|p| inside(&app, p)).collect::<Result<Vec<_>, _>>()?;
    if !files.iter().all(|f| f.is_file()) {
        return Err("gone".into());
    }
    tauri::async_runtime::spawn_blocking(move || library::trash(&files)).await.map_err(|e| e.to_string())?
}

/// Undo for `trash`. The files are gone, so their paths are checked by their parts.
#[tauri::command]
async fn restore(app: AppHandle, paths: Vec<String>) -> Result<Vec<PathBuf>, String> {
    let dir = save_dir(&app);
    let files = paths.iter().map(|p| library::under(&dir, p).map(|rel| library::at(&dir, &rel))).collect::<Result<Vec<_>, _>>()?;
    let back = tauri::async_runtime::spawn_blocking(move || library::restore(&files)).await.map_err(|e| e.to_string())?;
    if back.is_empty() { Err("restore".into()) } else { Ok(back) }
}

/// Saves an edited photo beside its original. The body is the image, the `path` header the
/// original's path as a JSON string, and `ext` png, jpg or webp.
#[tauri::command]
fn save_edit(app: AppHandle, request: tauri::ipc::Request<'_>) -> Result<PathBuf, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Err("body".into()) };
    let header = |k: &str| request.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
    let path: String = serde_json::from_str(header("path")).map_err(|_| "path".to_string())?;
    let out = library::write_copy(&inside(&app, &path)?, header("ext"), bytes)?;
    fresh(&app, std::slice::from_ref(&out), None);
    Ok(out)
}

/// The video tools: "trim", "gif" and "mp4" (of a GIF), through FFmpeg.
#[tauri::command]
async fn convert(app: AppHandle, path: String, op: String, from: f64, to: f64) -> Result<PathBuf, String> {
    let src = inside(&app, &path)?;
    let out = tauri::async_runtime::spawn_blocking(move || library::convert(&src, &op, from, to)).await.map_err(|e| e.to_string())??;
    fresh(&app, std::slice::from_ref(&out), None);
    Ok(out)
}

/// Where a file came from, when known.
#[tauri::command]
fn source(app: AppHandle, store: State<Store>, path: String) -> Result<Option<String>, String> {
    let dir = save_dir(&app);
    let rel = library::within(&dir, &path)?;
    Ok(library::source(&dir, &store, &rel))
}

/// Puts files on the clipboard, to paste in File Explorer or a chat.
#[tauri::command]
fn copy_files(app: AppHandle, paths: Vec<String>) -> Result<(), String> {
    let files = paths.iter().map(|p| inside(&app, p)).collect::<Result<Vec<_>, _>>()?;
    arboard::Clipboard::new().and_then(|mut c| c.set().file_list(&files)).map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct Account {
    id: &'static str,
    name: &'static str,
    signed: bool,
}

fn account(app: &AppHandle, site: &accounts::Site) -> Account {
    Account { id: site.id, name: site.name, signed: accounts::signed_in(app, site) }
}

#[tauri::command]
fn accounts(app: AppHandle) -> Vec<Account> {
    accounts::SITES.iter().map(|s| account(&app, s)).collect()
}

/// The site a link would need a sign-in for, when LodiSave can sign in there.
#[tauri::command]
fn account_for(app: AppHandle, url: String) -> Option<Account> {
    accounts::site_of(&url).map(|s| account(&app, s))
}

/// Async, so it runs off the main thread: building a window there would wait on itself.
#[tauri::command]
async fn sign_in(app: AppHandle, site: String, lang: String) -> Result<(), String> {
    accounts::sign_in(&app, &site, &lang)
}

#[tauri::command]
async fn sign_out(app: AppHandle, site: String) -> Result<(), String> {
    accounts::sign_out(&app, &site)
}

/// Gaming mode Auto or Off, from the panel's settings.
/// Opens the gallery window, or brings it forward. Commands that call this are async: a window
/// made in a sync command deadlocks on Windows.
fn show_gallery(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("gallery") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let _ = WebviewWindowBuilder::new(app, "gallery", WebviewUrl::App("gallery.html".into()))
        .title("LodiSave Gallery")
        .inner_size(1240.0, 820.0)
        .min_inner_size(820.0, 520.0)
        // The page draws its own title bar and window buttons.
        .decorations(false)
        .shadow(true)
        .build();
}

#[tauri::command]
async fn open_gallery(app: AppHandle) {
    close_panel(&app);
    show_gallery(&app);
}

#[derive(Serialize)]
struct GalleryList {
    roots: Vec<PathBuf>,
    items: Vec<gallery::Entry>,
    folders: Vec<gallery::Folder>,
    saves: PathBuf,
    backed: Vec<String>,
    ffmpeg: bool,
    /// Files only on Google Drive, as tiles like the rest.
    cloud: Vec<CloudEntry>,
}

/// A file only on Google Drive, with the gallery's own fields. Its path is made up, so nothing that
/// takes a real file can reach it; `cloud` is its id on Drive. One sent from this PC keeps the folder,
/// favorite, blur and tags it had here.
#[derive(Serialize)]
struct CloudEntry {
    path: String,
    name: String,
    dir: PathBuf,
    kind: &'static str,
    bytes: u64,
    modified: u64,
    fav: bool,
    blur: bool,
    tags: Vec<String>,
    cloud: String,
}

fn cloud_entries(app: &AppHandle) -> Vec<CloudEntry> {
    let g = app.state::<Gallery>();
    app.state::<Drive>()
        .only_in_cloud()
        .into_iter()
        .filter_map(|(c, from)| {
            let kind = library::kind(&c.name).or(match c.mime.split('/').next() {
                Some("image") => Some("image"),
                Some("video") => Some("video"),
                Some("audio") => Some("audio"),
                _ => None,
            })?;
            let meta = from.as_ref().map(|p| g.store.get(&gallery::key(p))).unwrap_or_default();
            let dir = from.as_ref().and_then(|p| p.parent()).map(Path::to_path_buf).unwrap_or_default();
            // As in the gallery, a blurred folder blurs what was in it.
            let blur = meta.blur || dir.ancestors().any(|d| !d.as_os_str().is_empty() && g.store.get(&gallery::key(d)).blur);
            Some(CloudEntry { path: format!(r"drive:\{}\{}", c.id, c.name), name: c.name, dir, kind, bytes: c.bytes, modified: c.modified, fav: meta.fav, blur, tags: meta.tags, cloud: c.id })
        })
        .collect()
}

#[tauri::command]
async fn gallery(app: AppHandle) -> Result<GalleryList, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let g = app.state::<Gallery>();
        let (items, folders) = g.list();
        let cloud = cloud_entries(&app);
        want_searched(&app, &items, &cloud);
        GalleryList { roots: g.roots(), items, folders, saves: save_dir(&app), backed: app.state::<Drive>().backed(), ffmpeg: library::ffmpeg(), cloud }
    })
    .await
    .map_err(|e| e.to_string())
}

/// Tells search what the gallery shows, so it works out the pictures and videos not done yet, once
/// the model is here.
fn want_searched(app: &AppHandle, items: &[gallery::Entry], cloud: &[CloudEntry]) {
    let search = *app.state::<&'static search::Search>();
    let pictures = |kind: &str| matches!(kind, "image" | "gif" | "video");
    let mut want: Vec<_> = items
        .iter()
        .filter(|e| pictures(e.kind))
        .map(|e| (e.path.to_string_lossy().into_owned(), (e.bytes, e.modified), search::Source::File(e.path.clone())))
        .collect();
    want.extend(cloud.iter().filter(|c| pictures(c.kind)).map(|c| (c.path.clone(), (c.bytes, c.modified), search::Source::Cloud(c.cloud.clone()))));
    search.want(want);
    if search.ready() {
        start_search(app);
    }
}

fn start_search(app: &AppHandle) {
    let handle = app.clone();
    app.state::<&'static search::Search>().start(move |id| {
        let r = handle.state::<Drive>().serve(id, Some(448), None);
        (r.status() == 200).then(|| r.into_body())
    });
}

#[tauri::command]
fn search_state(search: State<&'static search::Search>) -> search::Status {
    search.status()
}

/// Turns on finding pictures by what's in them: gets the model, about 150 MB, then works out the
/// gallery's pictures in the background.
#[tauri::command]
fn search_setup(app: AppHandle) {
    start_search(&app);
}

/// The gallery's pictures that look like `query`, best first.
#[tauri::command]
async fn search_find(app: AppHandle, query: String) -> Result<Vec<(String, f32)>, String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<&'static search::Search>().find(&query)).await.map_err(|e| e.to_string())?
}

/// Adds a folder to the gallery: `path`, or one picked in the Windows folder picker when it is
/// None. Ok(None) when the picker was closed.
#[tauri::command]
async fn gallery_add(app: AppHandle, path: Option<String>) -> Result<Option<PathBuf>, String> {
    let owner = app.get_webview_window("gallery").and_then(|w| w.hwnd().ok()).map_or(0, |h| h.0 as isize);
    let picked = tauri::async_runtime::spawn_blocking(move || match path {
        Some(p) => Some(PathBuf::from(p)),
        None => {
            let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
            host::pick_folder(owner, "Add a folder to the LodiSave gallery", Path::new(""))
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(picked) = picked else { return Ok(None) };
    let root = app.state::<Gallery>().add(&picked)?;
    let _ = app.asset_protocol_scope().allow_directory(&root, true);
    Ok(Some(root))
}

/// Takes a folder out of the gallery. Its files stay where they are.
#[tauri::command]
fn gallery_remove(app: AppHandle, path: String) {
    // ponytail: the window can still load this folder's files until LodiSave restarts, since the
    // asset scope can only add or forbid, and forbidding would block the folder if it is added again.
    app.state::<Gallery>().remove(&path);
}

#[tauri::command]
fn g_mark(gallery: State<Gallery>, paths: Vec<String>, what: String, on: bool) -> Result<(), String> {
    gallery.mark(&paths, &what, on)
}

#[tauri::command]
fn g_tag(gallery: State<Gallery>, paths: Vec<String>, add: Vec<String>, drop: Vec<String>) -> Result<(), String> {
    gallery.tag(&paths, &add, &drop)
}

#[tauri::command]
fn g_rename(gallery: State<Gallery>, path: String, name: String) -> Result<PathBuf, String> {
    gallery.rename(&path, &name)
}

#[tauri::command]
async fn g_place(app: AppHandle, paths: Vec<String>, dest: String, copy: bool) -> Result<Vec<PathBuf>, String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<Gallery>().place(&paths, &dest, copy)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn g_mkdir(gallery: State<Gallery>, parent: String, name: String) -> Result<PathBuf, String> {
    gallery.mkdir(&parent, &name)
}

#[tauri::command]
async fn g_trash(app: AppHandle, paths: Vec<String>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<Gallery>().trash(&paths)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn g_restore(app: AppHandle, paths: Vec<String>) -> Result<Vec<PathBuf>, String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<Gallery>().restore(&paths)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn g_duplicates(app: AppHandle, paths: Vec<String>) -> Result<Vec<Vec<PathBuf>>, String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<Gallery>().duplicates(&paths)).await.map_err(|e| e.to_string())
}

/// A raw-body command's header, sent as a JSON string so any file name survives.
fn header(request: &tauri::ipc::Request<'_>, k: &str) -> Result<String, String> {
    serde_json::from_str(request.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("")).map_err(|_| k.to_string())
}

/// Writes the locked copy the window encrypted. The body is the copy, the `path` header the original.
#[tauri::command]
fn g_lock_write(gallery: State<Gallery>, request: tauri::ipc::Request<'_>) -> Result<PathBuf, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Err("body".into()) };
    gallery.write_locked(&header(&request, "path")?, bytes)
}

/// Puts a repaired video in place of the file. The body is the repaired file, the `path` header the
/// file it replaces.
#[tauri::command]
async fn g_replace(app: AppHandle, request: tauri::ipc::Request<'_>) -> Result<(), String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Err("body".into()) };
    let (path, bytes) = (header(&request, "path")?, bytes.clone());
    tauri::async_runtime::spawn_blocking(move || app.state::<Gallery>().replace(&path, &bytes)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn g_move_dir(app: AppHandle, path: String, dest: String) -> Result<PathBuf, String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<Gallery>().move_dir(&path, &dest)).await.map_err(|e| e.to_string())?
}

/// Rewrites a locked file in place under a new password. The body is the file, the `path` header
/// the locked file.
#[tauri::command]
fn g_relock(gallery: State<Gallery>, request: tauri::ipc::Request<'_>) -> Result<(), String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Err("body".into()) };
    gallery.relock(&header(&request, "path")?, bytes)
}

#[tauri::command]
fn recovery_status(recovery: State<Recovery>) -> bool {
    recovery.is_set()
}

#[tauri::command]
fn recovery_begin(recovery: State<Recovery>) -> Result<recovery::Setup, String> {
    recovery.begin()
}

#[tauri::command]
fn recovery_finish(recovery: State<Recovery>, code: String, public: Vec<u8>, private: Vec<u8>) -> Result<(), String> {
    recovery.finish(&code, &public, &private)
}

#[tauri::command]
fn recovery_public(recovery: State<Recovery>) -> Option<Vec<u8>> {
    recovery.public()
}

#[tauri::command]
fn recovery_unlock(recovery: State<Recovery>, code: String) -> Result<Vec<u8>, String> {
    recovery.unlock(&code)
}

#[tauri::command]
fn recovery_off(recovery: State<Recovery>, code: String) -> Result<(), String> {
    recovery.turn_off(&code)
}

#[tauri::command]
fn g_lock_drop(gallery: State<Gallery>, original: String, copy: String) -> Result<(), String> {
    gallery.drop_original(&original, &copy)
}

/// Writes a file the window unlocked for good. The body is the file, the `path` header the locked
/// copy and `name` the file's own name.
#[tauri::command]
fn g_unlock_write(gallery: State<Gallery>, request: tauri::ipc::Request<'_>) -> Result<PathBuf, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Err("body".into()) };
    gallery.write_unlocked(&header(&request, "path")?, &header(&request, "name")?, bytes)
}

#[derive(Serialize)]
struct Permissions {
    protection: &'static str,
    saves: bool,
    pictures: bool,
}

/// Controlled folder access, and whether Windows lets LodiSave write where it saves and into
/// Pictures, a folder it always protects.
#[tauri::command]
async fn permissions(app: AppHandle) -> Result<Permissions, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let pictures = app.path().picture_dir().is_ok_and(|p| p.is_dir() && writable(&p).is_ok());
        Permissions { protection: defender::state(), saves: writable(&save_dir(&app)).is_ok(), pictures }
    })
    .await
    .map_err(|e| e.to_string())
}

/// Asks Windows, through its admin prompt, to let LodiSave write to protected folders.
#[tauri::command]
async fn allow_protected() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(defender::allow).await.map_err(|e| e.to_string())?
}

/// Shares files through Windows' Share window, once the gallery's Share sheet was confirmed. Locked
/// files never go: they'd arrive scrambled.
#[tauri::command]
async fn g_share(app: AppHandle, paths: Vec<String>) -> Result<(), String> {
    let files = paths.iter().map(|p| inside(&app, p)).collect::<Result<Vec<_>, _>>()?;
    if files.is_empty() || files.iter().any(|f| gallery::locked(f)) {
        return Err("gone".into());
    }
    let hwnd = app.get_webview_window("gallery").and_then(|w| w.hwnd().ok()).map_or(0, |h| h.0 as isize);
    let title = match &files[..] {
        [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        many => format!("{} files", many.len()),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let paths = files.iter().map(|f| HSTRING::from(f.as_os_str())).collect();
    app.run_on_main_thread(move || drop(tx.send(share::show(hwnd, paths, HSTRING::from(title)).map_err(|e| e.message()))))
        .map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || rx.recv().unwrap_or_else(|_| Err("blocked".into()))).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn update_check(app: AppHandle) -> Result<serde_json::Value, String> {
    let current = app.package_info().version.to_string();
    tauri::async_runtime::spawn_blocking(move || update::check(&current)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn update_install(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || update::install(&app)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn g_wallpaper(app: AppHandle, path: String) -> Result<(), String> {
    gallery::wallpaper(&inside(&app, &path)?)
}

/// What the backup may cover: every file the gallery and the library list.
fn candidates(app: &AppHandle) -> Vec<drive::Candidate> {
    let (saves, _) = library::list(&save_dir(app), &app.state::<Store>());
    let (shown, _) = app.state::<Gallery>().list();
    let as_json = saves.iter().filter_map(|i| serde_json::to_value(i).ok()).chain(shown.iter().filter_map(|i| serde_json::to_value(i).ok()));
    as_json
        .filter_map(|v| {
            let kind = if v["kind"].as_str()? == "audio" { "audio" } else { "media" };
            Some(drive::Candidate { path: PathBuf::from(v["path"].as_str()?), kind, modified_ms: v["modified"].as_u64().unwrap_or(0) })
        })
        .collect()
}

fn back_up(app: &AppHandle) -> Result<usize, String> {
    let list = candidates(app);
    app.state::<Drive>().run(app, &list)
}

#[tauri::command]
fn drive_status(drive: State<Drive>) -> drive::Status {
    drive.status()
}

#[tauri::command]
async fn drive_connect(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<Drive>().connect(&app)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn drive_disconnect(app: AppHandle) {
    std::thread::spawn(move || app.state::<Drive>().disconnect());
}

#[tauri::command]
fn drive_rules(drive: State<Drive>, rules: drive::Rules) {
    drive.set_rules(rules);
}

/// Backs up what is waiting and what the rule covers, after adding `paths` to what is waiting.
#[tauri::command]
async fn drive_backup(app: AppHandle, paths: Vec<String>) -> Result<usize, String> {
    let files = paths.iter().map(|p| inside(&app, p)).collect::<Result<Vec<_>, _>>()?;
    app.state::<Drive>().queue(files);
    tauri::async_runtime::spawn_blocking(move || back_up(&app)).await.map_err(|e| e.to_string())?
}

/// Asks Drive again what LodiSave has there. Returns how many files.
#[tauri::command]
async fn drive_cloud(app: AppHandle) -> Result<usize, String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<Drive>().refresh_cloud()).await.map_err(|e| e.to_string())?
}

/// Brings files only on Drive back to this PC: to the folder each was backed up from, when it's still
/// there and in the gallery or the save folder, else to the save folder. Returns how many came back.
#[tauri::command]
async fn drive_get(app: AppHandle, ids: Vec<String>) -> Result<usize, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let drive = app.state::<Drive>();
        let gallery = app.state::<Gallery>();
        let home = save_dir(&app);
        let same = |a: &Path, b: &Path| a.as_os_str().eq_ignore_ascii_case(b.as_os_str());
        let shown = |d: &Path| {
            d.is_dir() && (same(d, &home) || library::within(&home, &d.to_string_lossy()).is_ok() || gallery.check(&d.to_string_lossy()).is_ok() || gallery.roots().iter().any(|r| same(r, d)))
        };
        let only = drive.only_in_cloud();
        let (mut got, mut last) = (0, Err("gone".to_string()));
        for id in &ids {
            let Some((c, from)) = only.iter().find(|(c, _)| &c.id == id) else { continue };
            let dir = from.as_ref().and_then(|p| p.parent()).filter(|d| shown(d)).map(Path::to_path_buf).unwrap_or_else(|| home.clone());
            let _ = std::fs::create_dir_all(&dir);
            last = drive.download(id, &dir.join(&c.name)).map(drop);
            got += usize::from(last.is_ok());
        }
        if got == 0 { last.map(|_| 0) } else { Ok(got) }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn set_gaming(auto: bool) {
    game::set_auto(auto);
}

#[tauri::command]
fn open_path(app: AppHandle, path: String) -> Result<(), String> {
    let p = inside(&app, &path)?;
    app.opener().open_path(p.to_string_lossy(), None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
fn reveal(app: AppHandle, path: String) -> Result<(), String> {
    let p = inside(&app, &path)?;
    app.opener().reveal_item_in_dir(p).map_err(|e| e.to_string())
}

#[tauri::command]
fn open_folder(app: AppHandle) -> Result<(), String> {
    app.opener().open_path(save_dir(&app).to_string_lossy(), None::<&str>).map_err(|e| e.to_string())
}

/// Virus & threat protection, where Ransomware protection lets the user allow LodiSave.
#[tauri::command]
fn open_security(app: AppHandle) -> Result<(), String> {
    app.opener().open_url("windowsdefender://threat/", None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
fn open_repo(app: AppHandle) -> Result<(), String> {
    app.opener().open_url(REPO, None::<&str>).map_err(|e| e.to_string())
}

/// A registry string, or None.
fn reg_text(root: HKEY, key: &str, name: Option<&str>) -> Option<String> {
    let (key, name) = (HSTRING::from(key), name.map(HSTRING::from));
    let name = name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
    let mut buf = [0u16; 1024];
    let mut size = std::mem::size_of_val(&buf) as u32;
    let ok = unsafe { RegGetValueW(root, &key, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) };
    ok.is_ok().then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
}

/// Browsers that load unpacked extensions: name, exe, default-browser ProgId prefix, Extensions page.
const BROWSERS: [(&str, &str, &str, &str); 3] = [
    ("Chrome", "chrome.exe", "ChromeHTML", "chrome://extensions"),
    ("Edge", "msedge.exe", "MSEdgeHTM", "edge://extensions"),
    ("Brave", "brave.exe", "BraveHTML", "brave://extensions"),
];

/// The default browser when it is one of BROWSERS, else the first one installed.
fn extension_browser() -> Option<(&'static str, &'static str, PathBuf)> {
    let find = |exe: &str| {
        let key = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
        [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
            .into_iter()
            .find_map(|root| reg_text(root, &key, None))
            .map(|p| PathBuf::from(p.trim_matches('"')))
            .filter(|p| p.is_file())
    };
    let choice = r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice";
    let default = reg_text(HKEY_CURRENT_USER, choice, Some("ProgId")).unwrap_or_default();
    let mut order = BROWSERS;
    order.sort_by_key(|b| !default.starts_with(b.2));
    order.into_iter().find_map(|(name, exe, _, page)| Some((name, page, find(exe)?)))
}

/// While set, the panel is the extension checklist and stays up when the browser takes focus.
static SETUP: AtomicBool = AtomicBool::new(false);

/// Browsers only let programs install extensions from their stores, and they ignore their own
/// pages (chrome://extensions) when another program passes one. So this opens a new browser
/// window with the Extensions address on the clipboard, and keeps the panel up as a checklist
/// that copies the folder for Load unpacked.
fn setup_extension(app: &AppHandle) -> Result<(), String> {
    let dir = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("extension");
    if !dir.is_dir() {
        return app.opener().open_url(format!("{REPO}/releases/latest"), None::<&str>).map_err(|e| e.to_string());
    }
    let Some((name, page, exe)) = extension_browser() else {
        return app.opener().open_path(dir.to_string_lossy(), None::<&str>).map_err(|e| e.to_string());
    };
    copy_text(page.into())?;
    std::process::Command::new(exe).arg("--new-window").spawn().map_err(|e| e.to_string())?;
    hide_panel(app);
    let app = app.clone();
    let payload = serde_json::json!({ "name": name, "page": page, "dir": dir });
    std::thread::spawn(move || {
        // After the browser takes focus, so the panel shows over it without taking focus back.
        std::thread::sleep(std::time::Duration::from_millis(1200));
        SETUP.store(true, Ordering::SeqCst);
        show_panel(&app, None, true);
        let _ = app.emit("extension://opened", payload);
    });
    Ok(())
}

#[tauri::command]
fn open_extension(app: AppHandle) -> Result<(), String> {
    setup_extension(&app)
}

#[tauri::command]
fn end_setup() {
    SETUP.store(false, Ordering::SeqCst);
}

#[tauri::command]
fn copy_text(text: String) -> Result<(), String> {
    arboard::Clipboard::new().and_then(|mut c| c.set_text(text)).map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct Info {
    version: String,
    autostart: bool,
    shortcut: bool,
    gaming: bool,
}

#[tauri::command]
fn info(app: AppHandle) -> Info {
    Info {
        version: app.package_info().version.to_string(),
        autostart: app.autolaunch().is_enabled().unwrap_or(false),
        shortcut: app.global_shortcut().is_registered(SHORTCUT),
        gaming: game::on(),
    }
}

#[tauri::command]
fn set_autostart(app: AppHandle, on: bool) -> Result<(), String> {
    let launch = app.autolaunch();
    if on { launch.enable() } else { launch.disable() }.map_err(|e| e.to_string())
}

#[tauri::command]
fn hide(app: AppHandle) {
    close_panel(&app);
}

fn create_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open LodiSave", true, None::<&str>)?;
    let gallery = MenuItem::with_id(app, "gallery", "Gallery", true, None::<&str>)?;
    let capture = MenuItem::with_id(app, "capture", "Capture area", true, Some("Ctrl+Alt+L"))?;
    let quit = MenuItem::with_id(app, "quit", "Quit LodiSave", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &gallery, &capture, &PredefinedMenuItem::separator(app)?, &quit])?;
    TrayIconBuilder::with_id("main")
        .icon(tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?)
        .tooltip("LodiSave")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_panel(app, None, false),
            "gallery" => show_gallery(app),
            "capture" => start_capture(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, rect, .. } = event {
                let pos = rect.position.to_physical::<i32>(1.0);
                let size = rect.size.to_physical::<i32>(1.0);
                toggle_panel(tray.app_handle(), (pos.x + size.width / 2, pos.y));
            }
        })
        .build(app)?;
    Ok(())
}

fn on_launch(app: &AppHandle, args: &[String]) {
    // The installer asks a running copy to quit before it replaces or removes the files.
    if args.iter().any(|a| a == "--quit") {
        app.exit(0);
    } else if args.iter().any(|a| a == "--extension") {
        let _ = setup_extension(app);
    } else if !args.iter().any(|a| a == "--background") {
        // Starting LodiSave from the taskbar, Start or a shortcut opens the gallery; the tray icon
        // opens the panel. Built off this thread, as a window made here can deadlock.
        let app = app.clone();
        tauri::async_runtime::spawn(async move { show_gallery(&app) });
    }
}

fn main() {
    // A browser starting LodiSave for the extension gets the host alone, without the tray app.
    let args: Vec<String> = std::env::args().collect();
    if host::launched(&args) {
        return host::run(&args);
    }
    update::tidy();
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| on_launch(app, &args)))
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--background"])))
        .plugin(tauri_plugin_opener::init())
        // Gallery thumbnails, for files inside the added folders only.
        .register_asynchronous_uri_scheme_protocol("thumb", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let path = thumb::path_of(request.uri().path());
            let px = request.uri().query().and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("s="))).and_then(|s| s.parse().ok()).unwrap_or(256).clamp(64, 1024);
            thumb::queue(move || {
                let got = app.state::<Gallery>().check(&path).ok().and_then(|p| thumb::png(&p, px));
                let res = match got {
                    Some(png) => tauri::http::Response::builder().header("Content-Type", "image/png").header("Cache-Control", "max-age=31536000, immutable").body(png),
                    None => tauri::http::Response::builder().status(404).body(Vec::new()),
                };
                responder.respond(res.unwrap());
            });
        })
        // Thumbnails and files of what's only on Google Drive, for files LodiSave listed there only.
        .register_asynchronous_uri_scheme_protocol("cloud", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let id = request.uri().path().trim_start_matches('/').to_string();
            let px = request.uri().query().and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("s="))).and_then(|s| s.parse::<u32>().ok()).map(|s| s.clamp(64, 1024));
            let range = request.headers().get("range").and_then(|v| v.to_str().ok()).map(str::to_string);
            std::thread::spawn(move || responder.respond(app.state::<Drive>().serve(&id, px, range.as_deref())));
        })
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        start_capture(app);
                    }
                })
                .build(),
        )
        .setup(|app| {
            // Reaching setup means no other copy was running, so there is nothing to quit.
            let args: Vec<String> = std::env::args().collect();
            if args.iter().any(|a| a == "--quit") {
                std::process::exit(0);
            }
            let handle = app.handle().clone();
            create_tray(&handle)?;
            let store = Store::open(handle.path().app_local_data_dir()?.join("library.json"));
            store.prune(&save_dir(&handle));
            app.manage(store);
            let data = handle.path().app_local_data_dir()?;
            let gallery = Gallery::open(&data);
            for root in gallery.roots() {
                let _ = app.asset_protocol_scope().allow_directory(&root, true);
            }
            app.manage(gallery);
            app.manage(Drive::open(&data));
            app.manage(Recovery::open(&data));
            // Lives as long as LodiSave, for its thread.
            app.manage(&*Box::leak(Box::new(search::Search::open(&data))));
            // The daily backup, while a rule or freeing space is on, once a game is over.
            let backup = handle.clone();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(600));
                    if !game::on() && backup.state::<Drive>().due() {
                        let _ = back_up(&backup);
                    }
                }
            });
            accounts::sweep(&handle);
            // Each start, so a moved or portable copy is the one browsers start.
            let _ = host::register(&handle.path().app_local_data_dir()?);
            // For LODISAVE_DIR. The config's scope covers Downloads\LodiSave already.
            let _ = app.asset_protocol_scope().allow_directory(save_dir(&handle), true);
            let panel = WebviewWindowBuilder::new(app, "panel", WebviewUrl::App("index.html".into()))
                .title("LodiSave")
                .inner_size(W, H)
                .resizable(false)
                .decorations(false)
                .transparent(true)
                .shadow(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .visible(false)
                .build()?;
            let blur = handle.clone();
            panel.on_window_event(move |e| {
                if let WindowEvent::Focused(false) = e && !SETUP.load(Ordering::SeqCst) {
                    HIDDEN_AT.store(now_ms(), Ordering::SeqCst);
                    close_panel(&blur);
                }
            });
            // Another app may own the shortcut. The panel then shows no shortcut hint.
            let _ = handle.global_shortcut().register(SHORTCUT);
            let gamer = handle.clone();
            game::watch(move |on| {
                if let Some(tray) = gamer.tray_by_id("main") {
                    let _ = tray.set_tooltip(Some(if on { "LodiSave · Gaming mode" } else { "LodiSave" }));
                }
                let _ = gamer.emit("gaming://changed", on);
                if !on && NOTICE.swap(false, Ordering::SeqCst) {
                    show_panel(&gamer, None, true);
                }
            });
            let update = handle.clone();
            std::thread::spawn(move || {
                // The weekly update waits out a game, once the first gaming check has had a look.
                std::thread::sleep(Duration::from_secs(5));
                while game::on() {
                    std::thread::sleep(Duration::from_secs(30));
                }
                links::update_ytdlp(&update);
            });
            on_launch(&handle, &args);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            clipboard,
            save_link,
            save_clipboard_image,
            capture,
            library,
            mark,
            rename,
            move_to,
            create_album,
            rename_album,
            delete_album,
            trash,
            restore,
            save_edit,
            convert,
            source,
            copy_files,
            accounts,
            account_for,
            sign_in,
            sign_out,
            set_gaming,
            open_gallery,
            gallery,
            gallery_add,
            gallery_remove,
            g_mark,
            g_tag,
            g_rename,
            g_place,
            g_mkdir,
            g_trash,
            g_restore,
            g_duplicates, face_count,
            g_wallpaper,
            g_share,
            g_lock_write,
            g_lock_drop,
            g_relock,
            g_replace,
            g_move_dir,
            recovery_status,
            recovery_begin,
            recovery_finish,
            recovery_public,
            recovery_unlock,
            recovery_off,
            g_unlock_write,
            permissions,
            allow_protected,
            drive_status,
            drive_connect,
            drive_disconnect,
            drive_rules,
            drive_backup,
            drive_cloud,
            update_check,
            update_install,
            drive_get,
            search_state,
            search_setup,
            search_find,
            open_path,
            reveal,
            open_folder,
            open_security,
            open_repo,
            open_extension,
            end_setup,
            copy_text,
            info,
            set_autostart,
            hide,
        ])
        .build(tauri::generate_context!())
        .expect("LodiSave failed to start")
        .run(|_app, event| {
            // LodiSave lives in the tray: hiding the panel must not quit it.
            if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
                if code.is_none() {
                    api.prevent_exit();
                }
            }
        });
}
