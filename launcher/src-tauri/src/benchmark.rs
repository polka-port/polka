//! Run the published VIrage package and keep its results in the launcher folder.

use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::{
    config::{self, Config, GAME_EXE},
    settings::{self, DEFAULT, SETTINGS, Values},
};

const VERSION: &str = "1.0.0";

// VIrage 1.0.0 (headless), GPL-3.0-or-later, https://github.com/VIrage-bench/VIrage, built from commit ac46df24. It is part of
// this program and is written out beside the launcher's data when a benchmark starts, with its licence and where its source is.
const BUILT_IN: &str = "virage-1.0.0";
const FILES: &[(&str, &[u8])] = &[
    ("VIrage.asi", include_bytes!("../virage/VIrage.asi")),
    ("VIrage.ini", include_bytes!("../virage/VIrage.ini")),
    ("LICENSE", include_bytes!("../virage/LICENSE")),
    ("SOURCE.txt", include_bytes!("../virage/SOURCE.txt")),
    ("THIRD_PARTY_LICENSES.txt", include_bytes!("../virage/THIRD_PARTY_LICENSES.txt")),
    ("tracks/virage-reference.toml", include_bytes!("../virage/tracks/virage-reference.toml")),
    ("tracks/atlantic.toml", include_bytes!("../virage/tracks/atlantic.toml")),
    ("tracks/atlantic-day-night.toml", include_bytes!("../virage/tracks/atlantic-day-night.toml")),
    ("tracks/zones/abismo-key-road.toml", include_bytes!("../virage/tracks/zones/abismo-key-road.toml")),
    ("tracks/zones/vice-city-downtown-1.toml", include_bytes!("../virage/tracks/zones/vice-city-downtown-1.toml")),
    ("tracks/zones/atlantic-coast.toml", include_bytes!("../virage/tracks/zones/atlantic-coast.toml")),
    ("tracks/zones/port-gellhorn-road.toml", include_bytes!("../virage/tracks/zones/port-gellhorn-road.toml")),
    ("tracks/zones/jason-house.toml", include_bytes!("../virage/tracks/zones/jason-house.toml")),
    ("tracks/zones/fast-drive.toml", include_bytes!("../virage/tracks/zones/fast-drive.toml")),
    ("tracks/zones/emerald-spring.toml", include_bytes!("../virage/tracks/zones/emerald-spring.toml")),
];

/// Writes the built-in VIrage out (only the files that are missing or differ) and returns its folder: the game's mods folder for a run.
fn unpack(base: &Path) -> Result<PathBuf> {
    let dir = base.join("benchmark-tools").join(BUILT_IN);
    for (name, bytes) in FILES {
        let path = dir.join(name);
        if fs::read(&path).is_ok_and(|have| have == *bytes) {
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("Making {}", parent.display()))?;
        }
        fs::write(&path, bytes).with_context(|| format!("Writing {}", path.display()))?;
    }
    Ok(dir)
}

/// VIrage's own results of the run as the report the history reads; whether the run was valid. A plain track leaves one
/// `run_01.json` in the run's folder; a track of several passes leaves one in a `pass_NN_<name>` folder for each pass.
fn adopt(dir: &Path) -> Option<bool> {
    use serde_json::{Value, json};
    let number = |from: &Value, key: &str| from.get(key).and_then(Value::as_f64);
    let summary = |from: &Value| {
        Some(json!({ "fps_mean": number(from, "avg_fps")?, "frametime_p95_ms": number(from, "p95_ms")?, "frametime_p99_ms": number(from, "p99_ms")? }))
    };
    let mut folders: Vec<PathBuf> = directories(dir)
        .into_iter()
        .filter(|path| path.file_name().and_then(OsStr::to_str).is_some_and(|name| name.starts_with("pass_")))
        .collect();
    folders.sort();
    let report = if folders.is_empty() {
        let run: Value = read_json(&dir.join("run_01.json"))?;
        let valid = run.get("valid").and_then(Value::as_bool).unwrap_or(false);
        json!({
            "status": if valid { "complete" } else { "failed" },
            "reason": run.get("invalid_reason").and_then(Value::as_str),
            "track": run.pointer("/route/sha256").and_then(Value::as_str).map(|sha256| json!({ "sha256": sha256 })),
            "summary": summary(&run),
            "passes": [],
        })
    } else {
        let runs: Vec<Option<Value>> = folders.iter().map(|folder| read_json(&folder.join("run_01.json"))).collect();
        let done: Vec<&Value> = runs.iter().flatten().collect();
        if done.is_empty() {
            return None;
        }
        let valid = done.len() == runs.len() && done.iter().all(|run| run.get("valid").and_then(Value::as_bool).unwrap_or(false));
        let reason = if done.len() < runs.len() {
            Some(format!("The game closed after {} of at least {} passes.", done.len(), runs.len()))
        } else {
            done.iter().find_map(|run| run.get("invalid_reason").and_then(Value::as_str)).map(str::to_owned)
        };
        // The whole track: all frames over all the time; its p95 and p99 are the passes' own, weighted by their frames.
        let frames: f64 = done.iter().filter_map(|run| number(run, "frames")).sum();
        let seconds: f64 = done.iter().filter_map(|run| number(run, "duration_s")).sum();
        let weighted = |key: &str| done.iter().filter_map(|run| Some(number(run, key)? * number(run, "frames")?)).sum::<f64>() / frames.max(1.0);
        let whole = (frames > 0.0 && seconds > 0.0)
            .then(|| json!({ "fps_mean": frames / seconds, "frametime_p95_ms": weighted("p95_ms"), "frametime_p99_ms": weighted("p99_ms") }));
        let passes: Vec<Value> = done
            .iter()
            .map(|run| json!({ "name": run.pointer("/route/name").and_then(Value::as_str).unwrap_or("pass"), "summary": summary(run) }))
            .collect();
        // (What tells one track from another: the passes' routes, in order.)
        let routes: Vec<&str> = done.iter().filter_map(|run| run.pointer("/route/sha256").and_then(Value::as_str)).collect();
        json!({
            "status": if valid { "complete" } else { "failed" },
            "reason": reason,
            "track": (routes.len() == done.len()).then(|| json!({ "sha256": routes.join("+") })),
            "summary": whole,
            "passes": passes,
        })
    };
    let valid = report["status"] == "complete";
    let folder = dir.join("virage");
    let written = fs::create_dir_all(&folder)
        .map_err(anyhow::Error::from)
        .and_then(|()| Ok(serde_json::to_vec_pretty(&report)?))
        .and_then(|json| settings::atomic_write(&folder.join("run.json"), &json));
    if let Err(error) = written {
        eprintln!("benchmark: adopt: the report of {} could not be written: {error:#}", dir.display());
        return None;
    }
    Some(valid)
}
#[allow(dead_code)]
const PACKAGE: &str = "virage-v0.7.3.post1-win-x64";
// Built from audited VIrage v0.7.3 source (commit 051e97ea + shutdown/warmup fixes)
// and pinned to the GTA Hub release that ships this package.
#[allow(dead_code)]
const SHA256: &str = "6cf62eefc08fa4f4b754e2d645f490c2cffeb32c93f35244c0749e9d197d1423";

#[allow(dead_code)]
const PACKAGE_URL: &str =
    "https://git.gtahub.st/skuza/vodka/releases/download/v0.9.0/virage-v0.7.3.post1-win-x64.zip";

#[allow(dead_code)]
fn package_redirect(url: &str) -> bool {
    let Some((id, file)) = url.strip_prefix("https://lucia.st/git/skuza/vodka/v0.9.0/")
        .and_then(|path| path.split_once('/')) else {
        return false;
    };
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && file == format!("{PACKAGE}.zip")
}

#[test]
fn benchmark_package_only_accepts_its_gtahub_attachment() {
    let target = format!("https://lucia.st/git/skuza/vodka/v0.9.0/18745/{PACKAGE}.zip");
    assert!(package_redirect(&target));
    assert!(!package_redirect(&target.replace("lucia.st", "example.org")));
    assert!(!package_redirect(&target.replace("v0.9.0", "v0.9.1")));
    assert!(!package_redirect(&target.replace(PACKAGE, "other")));
}
const DISTURBED: &str = "Benchmark was disturbed by background load or window focus loss.";
#[allow(dead_code)]
const DOWNLOAD_LIMIT: u64 = 256 * 1024 * 1024;
pub const TRACKS: &[&str] = &[
    "virage-reference",
    "atlantic",
    "atlantic-day-night",
    "abismo-key-road",
    "vice-city-downtown-1",
    "atlantic-coast",
    "port-gellhorn-road",
    "jason-house",
    "fast-drive",
    "emerald-spring",
];
/// Settings shown with each run, read from the run's settings and environment.
const SNAPSHOT: &[&str] = &[
    "resolution",
    "upscaler",
    "upscaler_mode",
    "texture_detail",
    "frame_generation",
    "frame_rate",
    "pace",
    "sync_interval",
    "depth_of_field",
    "reflex",
    "frame_generator",
    "ray_reconstruction",
    "hdr",
];

#[derive(Default)]
pub struct Control {
    pub active: AtomicBool,
    cancel: Mutex<CancellationToken>,
}

impl Control {
    pub fn reset(&self) -> CancellationToken {
        let token = CancellationToken::new();
        *self.cancel.lock().unwrap_or_else(|e| e.into_inner()) = token.clone();
        token
    }

    pub fn stop(&self) {
        self.cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel();
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    track: String,
    repeats: u8,
    warmup: bool,
    uncapped: bool,
    variants: Vec<Variant>,
    /// Settings every run of the series is given (a preset); what a variant names still wins.
    #[serde(default)]
    overrides: Values,
    /// Windows' desktop is put at 3840x2160 for the series (the driver's supersampling: DSR or VSR) and put back after it.
    #[serde(default)]
    supersampled: bool,
}

/// The desktop at 3840x2160 for as long as this lives. A change of this kind is Windows' temporary one: it is undone here, and by
/// Windows itself should the launcher end first.
#[cfg(windows)]
struct Desktop4k {
    changed: bool,
}

#[cfg(windows)]
impl Desktop4k {
    fn set() -> Result<Self> {
        use windows::Win32::Graphics::Gdi::{
            CDS_FULLSCREEN, ChangeDisplaySettingsW, DEVMODEW, DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
            ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE, EnumDisplaySettingsW,
        };
        let empty = || DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        let mut now = empty();
        // SAFETY: a mode of the right size to fill, of the main screen.
        ensure!(
            unsafe { EnumDisplaySettingsW(windows::core::PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut now) }.as_bool(),
            "Windows did not say the desktop's size"
        );
        if (now.dmPelsWidth, now.dmPelsHeight) == (3840, 2160) {
            return Ok(Self { changed: false });
        }
        let mut best: Option<DEVMODEW> = None;
        for index in 0.. {
            let mut mode = empty();
            // SAFETY: as above.
            if !unsafe { EnumDisplaySettingsW(windows::core::PCWSTR::null(), ENUM_DISPLAY_SETTINGS_MODE(index), &mut mode) }.as_bool() {
                break;
            }
            if (mode.dmPelsWidth, mode.dmPelsHeight) == (3840, 2160)
                && best.is_none_or(|best| mode.dmDisplayFrequency > best.dmDisplayFrequency)
            {
                best = Some(mode);
            }
        }
        let mut mode = best.context(
            "Windows offers no 3840×2160 for this screen. Turn on the driver's supersampling first. NVIDIA: NVIDIA App → Graphics → Global settings → DSR - Factors, tick 2.25x DL on a 1440p screen (4.00x on a 1080p one). AMD: AMD Software → Gaming → Display → Virtual Super Resolution. Or turn the PortWatch preset off.",
        )?;
        mode.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
        // SAFETY: a mode Windows itself listed.
        let said = unsafe { ChangeDisplaySettingsW(Some(&mode), CDS_FULLSCREEN) };
        ensure!(said == DISP_CHANGE_SUCCESSFUL, "Windows refused to put the desktop at 3840×2160 (code {})", said.0);
        // (Windows and the driver take a moment to settle on the new size.)
        thread::sleep(Duration::from_secs(3));
        Ok(Self { changed: true })
    }
}

#[cfg(windows)]
impl Drop for Desktop4k {
    fn drop(&mut self) {
        use windows::Win32::Graphics::Gdi::{CDS_TYPE, ChangeDisplaySettingsW, DISP_CHANGE_SUCCESSFUL};
        if self.changed {
            // SAFETY: no mode: the desktop's own, as the registry has it.
            let said = unsafe { ChangeDisplaySettingsW(None, CDS_TYPE(0)) };
            if said != DISP_CHANGE_SUCCESSFUL {
                eprintln!("benchmark: Desktop4k::drop: Windows did not put the desktop's size back (code {})", said.0);
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Variant {
    resolution: String,
    profile: String,
    upscaler: String,
    upscaler_mode: String,
    texture_detail: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    batch: String,
    variant: usize,
    repeat: u8,
    warmup: bool,
    warmed: bool,
    started: u64,
    duration: Option<u64>,
    track: String,
    status: String,
    message: Option<String>,
    settings: Values,
    vodka: String,
    virage: String,
    adapter: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Summary {
    fps_mean: f64,
    frametime_p95_ms: f64,
    frametime_p99_ms: f64,
}

#[derive(Deserialize, Serialize)]
struct Pass {
    name: String,
    summary: Option<Summary>,
}

#[derive(Deserialize)]
struct Track {
    sha256: String,
}

#[derive(Deserialize)]
struct Outcome {
    status: String,
    reason: Option<String>,
}

#[derive(Deserialize)]
struct Report {
    track: Option<Track>,
    summary: Option<Summary>,
    #[serde(default)]
    passes: Vec<Pass>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    id: String,
    #[serde(flatten)]
    meta: Metadata,
    track_hash: Option<String>,
    summary: Option<Summary>,
    passes: Vec<Pass>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    active: bool,
    cache_ready: bool,
    virage_installed: bool,
    downloading: bool,
    virage_version: &'static str,
    runs: Vec<Entry>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn directories(path: &Path) -> Vec<PathBuf> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|ty| ty.is_dir()))
        .map(|entry| entry.path())
        .collect()
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn write_metadata(dir: &Path, meta: &Metadata) -> Result<()> {
    let mut json = serde_json::to_vec_pretty(meta)?;
    json.push(b'\n');
    settings::atomic_write(&dir.join("vodka.json"), &json)
}

fn report<T: serde::de::DeserializeOwned>(dir: &Path) -> Option<T> {
    directories(dir)
        .into_iter()
        .find_map(|path| read_json(&path.join("run.json")))
}

// Translation keys and driver blob names use a two-digit hex shard.
// This only detects existing work, not coverage for any particular settings.
fn cache_ready(root: &Path) -> bool {
    fn hex(name: &OsStr, len: usize) -> bool {
        name.to_str()
            .is_some_and(|s| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit()))
    }

    if !root.is_absolute() {
        return false;
    }
    // The native port keeps what it compiled as `finished-<id>.bin` files in `pipelines/pc`, not in the shards below.
    if let Ok(files) = fs::read_dir(root.join("pipelines/pc"))
        && files.flatten().any(|entry| {
            entry.file_name().to_str().is_some_and(|name| name.starts_with("finished-") && name.ends_with(".bin"))
                && entry.metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
        })
    {
        return true;
    }
    for (folder, len) in [("shaders", 64), ("pipelines/blobs", 32)] {
        for shard in directories(&root.join(folder)) {
            if !shard.file_name().is_some_and(|name| hex(name, 2)) {
                continue;
            }
            let Ok(files) = fs::read_dir(shard) else {
                continue;
            };
            if files.flatten().any(|entry| {
                hex(&entry.file_name(), len - 2)
                    && entry.metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
            }) {
                return true;
            }
        }
    }
    false
}

pub fn overview(base: &Path, control: &Control, cache_dir: &Path) -> Overview {
    let active = control.active.load(Ordering::Acquire);
    let mut runs: Vec<_> = directories(&base.join("benchmarks"))
        .into_iter()
        .filter_map(|path| {
            let mut meta: Metadata = read_json(&path.join("vodka.json"))?;
            let saved = report::<Report>(&path);
            if !active && meta.status == "running" {
                meta.status = "interrupted".to_owned();
            }
            let id = path.file_name()?.to_str()?.to_owned();
            let (track_hash, summary, passes) = saved.map_or((None, None, Vec::new()), |report| {
                (
                    report.track.map(|track| track.sha256),
                    report.summary,
                    report.passes,
                )
            });
            Some(Entry {
                id,
                meta,
                track_hash,
                summary,
                passes,
            })
        })
        .collect();
    runs.sort_by(|a, b| (&b.meta.started, &b.id).cmp(&(&a.meta.started, &a.id)));
    let virage_installed = true;
    Overview {
        active,
        // Active runs poll history. Avoid scanning the cache during measurements.
        cache_ready: !active && cache_ready(cache_dir),
        virage_installed,
        downloading: active && !virage_installed,
        virage_version: VERSION,
        runs,
    }
}

/// The two pictures of a run: VIrage's whole report page as a PNG and its shareable sheet as an SVG.
#[derive(Serialize)]
pub struct Pictures {
    report: Option<Vec<u8>>,
    sheet: Option<String>,
}

/// Edge, which every Windows 11 has: it draws VIrage's report page without a window.
fn edge() -> Option<PathBuf> {
    ["ProgramFiles(x86)", "ProgramFiles"]
        .iter()
        .filter_map(|name| std::env::var_os(name))
        .map(|folder| PathBuf::from(folder).join("Microsoft/Edge/Application/msedge.exe"))
        .find(|path| path.is_file())
}

/// `<svg id="bf-graphic" …>…</svg>` out of the page as Edge has it after the page's own program ran: the sheet, as a file of its own.
fn sheet_of(page: &str) -> Option<String> {
    let start = page.find("<svg id=\"bf-graphic\"")?;
    let (mut at, mut depth) = (start, 0usize);
    loop {
        let open = page[at..].find("<svg").map(|i| at + i);
        let close = page[at..].find("</svg>").map(|i| at + i)?;
        match open {
            Some(open) if open < close => {
                depth += 1;
                at = open + 4;
            }
            _ => {
                depth -= 1;
                at = close + 6;
                if depth == 0 {
                    break;
                }
            }
        }
    }
    let svg = &page[start..at];
    Some(if svg[..svg.find('>')?].contains("xmlns=") { svg.to_owned() } else { svg.replacen("<svg ", "<svg xmlns=\"http://www.w3.org/2000/svg\" ", 1) })
}

/// The pictures of the run `id`, made from VIrage's `report.html` the first time they are asked for and kept beside it.
pub fn pictures(base: &Path, id: &str) -> Result<Pictures> {
    let dir = run_directory(base, id)?;
    let mut folders = vec![dir.clone()];
    let mut passes = directories(&dir);
    passes.sort();
    folders.extend(passes);
    let Some(folder) = folders.into_iter().find(|folder| folder.join("report.html").is_file()) else {
        return Ok(Pictures { report: None, sheet: None });
    };
    let (png, svg) = (folder.join("report.png"), folder.join("datasheet.svg"));
    if !png.is_file() || !svg.is_file() {
        let edge = edge().context("Microsoft Edge was not found: it draws the pictures of VIrage's report")?;
        let page = format!("file:///{}", folder.join("report.html").to_string_lossy().replace('\\', "/").replace(' ', "%20"));
        let profile = base.join("benchmark-tools").join("edge-profile");
        let run = |more: &[&std::ffi::OsStr]| {
            let mut command = Command::new(&edge);
            command.args(["--headless=new", "--disable-gpu", "--hide-scrollbars", "--no-first-run"]).arg(format!("--user-data-dir={}", profile.display()));
            command.args(more).arg(&page).stdin(Stdio::null()).stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x0800_0000);
            }
            command.output().context("Starting Microsoft Edge for the report's pictures")
        };
        let shot = format!("--screenshot={}", png.display());
        run(&[OsStr::new("--window-size=1400,2600"), OsStr::new(&shot)])?;
        let dom = run(&[OsStr::new("--dump-dom")])?;
        if let Some(sheet) = sheet_of(&String::from_utf8_lossy(&dom.stdout)) {
            fs::write(&svg, sheet).with_context(|| format!("Writing {}", svg.display()))?;
        }
    }
    Ok(Pictures { report: fs::read(&png).ok(), sheet: fs::read_to_string(&svg).ok() })
}

pub fn run_directory(base: &Path, id: &str) -> Result<PathBuf> {
    let mut parts = Path::new(id).components();
    ensure!(
        matches!(parts.next(), Some(std::path::Component::Normal(name)) if name == id)
            && parts.next().is_none()
            && !id.contains(['/', '\\', ':'])
            && !id.ends_with([' ', '.']),
        "Invalid benchmark run ID"
    );
    let history = base.join("benchmarks");
    let dir = history.join(id);
    for path in [&history, &dir] {
        ensure!(
            crate::mods::metadata(path)?.is_some_and(|m| m.is_dir()),
            "Missing benchmark run"
        );
    }
    ensure!(
        crate::mods::metadata(&dir.join("vodka.json"))?.is_some_and(|m| m.is_file()),
        "Missing benchmark metadata"
    );
    Ok(dir)
}

pub fn delete_run(base: &Path, id: &str, control: &Control) -> Result<()> {
    ensure!(
        !control.active.load(Ordering::Acquire),
        "A benchmark is already running"
    );
    fs::remove_dir_all(run_directory(base, id)?)?;
    Ok(())
}

#[allow(dead_code)]
fn complete(dir: &Path) -> bool {
    dir.join("virage.exe").is_file()
        && dir.join("tools/virage.dll").is_file()
        && dir.join("manifest.json").is_file()
}

#[allow(dead_code)]
fn install(base: &Path, cancel: &CancellationToken) -> Result<Option<PathBuf>> {
    let tools = base.join("benchmark-tools");
    let installed = tools.join(PACKAGE);
    if complete(&installed) {
        return Ok(Some(installed));
    }
    ensure!(
        !installed.exists(),
        "The VIrage installation is incomplete. Remove {} and try again.",
        installed.display()
    );
    if cancel.is_cancelled() {
        return Ok(None);
    }
    fs::create_dir_all(&tools)?;
    let staging = tempfile::tempdir_in(&tools)?;
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if matches!(attempt.previous(), [original] if original.as_str() == PACKAGE_URL)
                && package_redirect(attempt.url().as_str())
            {
                attempt.follow()
            } else {
                attempt.error("Unexpected VIrage package redirect")
            }
        }))
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(900))
        .user_agent(format!(
            "Polka-Launcher/{}",
            crate::updater::CURRENT_VERSION
        ))
        .build()?;
    if cancel.is_cancelled() {
        return Ok(None);
    }
    let Some(archive) = download(client.get(PACKAGE_URL), cancel, &tools)? else {
        return Ok(None);
    };
    zip::ZipArchive::new(archive)?.extract(staging.path())?;
    let unpacked = staging.path().join(PACKAGE);
    ensure!(complete(&unpacked), "The VIrage archive is incomplete");
    if cancel.is_cancelled() {
        return Ok(None);
    }
    fs::rename(unpacked, &installed)?;
    Ok(Some(installed))
}

#[allow(dead_code)]
fn download(
    request: reqwest::RequestBuilder,
    cancel: &CancellationToken,
    tools: &Path,
) -> Result<Option<File>> {
    // As in runtime installation, dropping the transfer interrupts both a
    // stalled send and a stalled body read, and discards the partial file.
    let transfer = async {
        let mut response = request.send().await?.error_for_status()?;
        let mut archive = tempfile::tempfile_in(tools)?;
        let mut hash = Sha256::new();
        let mut bytes = 0u64;
        while let Some(chunk) = response.chunk().await? {
            if cancel.is_cancelled() {
                return Ok(None);
            }
            bytes += chunk.len() as u64;
            ensure!(bytes <= DOWNLOAD_LIMIT, "The VIrage archive is too large");
            hash.update(&chunk);
            archive.write_all(&chunk)?;
        }
        let actual = format!("{:x}", hash.finalize());
        ensure!(
            actual.eq_ignore_ascii_case(SHA256),
            "SHA-256 mismatch for {PACKAGE}. Expected {SHA256}, received {actual}"
        );
        archive.seek(SeekFrom::Start(0))?;
        Ok::<_, anyhow::Error>(Some(archive))
    };
    let result = tauri::async_runtime::block_on(cancel.run_until_cancelled(transfer));
    if cancel.is_cancelled() {
        return Ok(None);
    }
    result.unwrap_or(Ok(None)).context("Downloading VIrage")
}

/// The run's configuration and the title settings it changes.
fn variant_config(
    base: &Config,
    variant: Option<&Variant>,
    uncapped: bool,
) -> Result<(Config, Values)> {
    let mut config = base.clone();
    // Measure rendered frames only: generated frames would inflate the result.
    let mut changes = Values::from([("frame_generation".to_owned(), "off".to_owned())]);
    changes.insert("depth_of_field".into(), "off".into());
    if uncapped {
        changes.insert("sync_interval".into(), DEFAULT.into());
        config.launch.vsync = false;
        changes.insert("pace".into(), "off".into());
        changes.insert("frame_rate".into(), "unlimited".into());
    }
    if let Some(variant) = variant {
        if variant.resolution != "current" {
            config.launch.resolution = variant.resolution.clone();
        }
        match variant.profile.as_str() {
            "current" => (),
            "series-s" | "series-x" => config.launch.console = variant.profile.clone(),
            _ => anyhow::bail!("Unknown benchmark profile"),
        }
        for (key, value) in [
            ("upscaler", &variant.upscaler),
            ("upscaler_mode", &variant.upscaler_mode),
            ("texture_detail", &variant.texture_detail),
        ] {
            if value != "current" {
                changes.insert(key.to_owned(), value.clone());
            }
        }
    }
    config.validate()?;
    Ok((config, changes))
}

/// What the core reads from a setting's launch variable.
fn launch_value(key: &str, value: &str) -> String {
    match key {
        // A numeric cap, 1 to 1000.
        "frame_rate" if value == "unlimited" => "1000".into(),
        // The render scale, not the mode's name.
        "upscaler_mode" => SETTINGS
            .iter()
            .find(|setting| setting.key == key)
            .and_then(|setting| setting.choices.iter().find(|choice| choice.text == value))
            .map_or_else(|| value.to_owned(), |choice| choice.value.to_string()),
        _ => value.to_owned(),
    }
}

fn env_value<'a>(command: &'a Command, name: &str) -> Option<&'a str> {
    command
        .get_envs()
        .find(|(var, _)| var.eq_ignore_ascii_case(name))
        .and_then(|(_, value)| value)
        .and_then(OsStr::to_str)
}

/// Copy Play's environment onto the runner, apply the run's settings through
/// their launch variables and return what the run measures.
fn settings_for_run(
    runner: &mut Command,
    play: &Command,
    config: &Config,
    values: &Values,
    overrides: &Values,
) -> Values {
    for (name, value) in play.get_envs() {
        if let Some(value) = value {
            runner.env(name, value);
        } else {
            runner.env_remove(name);
        }
    }
    // Play can request XeSS generation separately from the common multiplier.
    runner.env("LARP_XESS_FG", "0");
    let mut snapshot = Values::from([("profile".into(), config.launch.console.clone())]);
    snapshot.insert(
        "vsync".into(),
        if config.launch.vsync { "on" } else { "off" }.into(),
    );
    for &key in SNAPSHOT {
        let variable = settings::core_env(key);
        let name = variable.as_deref();
        let mut effective = name
            .and_then(|name| env_value(play, name))
            .or_else(|| values.get(key).map(String::as_str))
            .unwrap_or(DEFAULT)
            .to_owned();
        if let Some(value) = overrides.get(key) {
            effective.clone_from(value);
            if let Some(name) = name {
                runner.env_remove(name);
                if value != DEFAULT {
                    runner.env(name, launch_value(key, value));
                }
            }
        }
        snapshot.insert(key.to_owned(), effective);
    }
    snapshot.insert("dlss_preset".into(), config.launch.dlss_preset.clone());
    snapshot.insert("rr_preset".into(), config.launch.rr_preset.clone());
    snapshot
}

/// Play's core arguments between `--execute` and the title's own arguments.
#[allow(dead_code)]
fn port_args(play: &Command) -> Vec<String> {
    play.get_args()
        .filter_map(OsStr::to_str)
        .skip_while(|arg| *arg != "--execute")
        .skip(1)
        .take_while(|arg| *arg != "--")
        .map(|arg| format!("--arg={arg}"))
        .collect()
}

#[cfg(windows)]
fn supervise(mut command: Command, cancel: &CancellationToken) -> Result<()> {
    use std::{
        mem::size_of_val,
        os::windows::{
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
            process::CommandExt,
        },
    };
    use windows::Win32::{
        Foundation::HANDLE,
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            },
            Threading::{
                CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
            },
        },
    };
    // Keep the whole process tree together: the runner, the core and the game.
    let handle = unsafe { CreateJobObjectW(None, windows::core::PCWSTR::null()) }?;
    let job = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    unsafe {
        SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )?;
    }
    // The packaged runner starts a second process: assign the first before it can.
    command.creation_flags(CREATE_NO_WINDOW.0 | CREATE_SUSPENDED.0);
    let mut child = command.spawn().context("Starting VIrage")?;
    if let Err(error) = unsafe { AssignProcessToJobObject(handle, HANDLE(child.as_raw_handle())) } {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error).context("Supervising the VIrage process tree");
    }
    let threads = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }?;
    let _threads = unsafe { OwnedHandle::from_raw_handle(threads.0) };
    let mut entry = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    unsafe { Thread32First(threads, &mut entry) }?;
    while entry.th32OwnerProcessID != child.id() {
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        unsafe { Thread32Next(threads, &mut entry) }.context("Finding VIrage's initial thread")?;
    }
    let initial = unsafe { OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID) }?;
    let _initial = unsafe { OwnedHandle::from_raw_handle(initial.0) };
    let resumed = unsafe { ResumeThread(initial) };
    ensure!(
        resumed != u32::MAX,
        "Resuming VIrage: {}",
        std::io::Error::last_os_error()
    );
    loop {
        if cancel.is_cancelled() {
            drop(job);
            child.wait()?;
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "VIrage failed ({status})");
            return Ok(());
        }
        thread::sleep(Duration::from_millis(150));
    }
}

#[cfg(windows)]
fn execute_run(
    runner: Command,
    cancel: &CancellationToken,
    dir: &Path,
    meta: &mut Metadata,
) -> Result<()> {
    write_metadata(dir, meta)?;
    let result = supervise(runner, cancel);
    // (The game's exit code is not VIrage's verdict: a valid result stands whatever the game returned on closing.)
    let result = match adopt(dir) {
        Some(true) => Ok(()),
        _ => result,
    };
    // Preflight failures can have a reason without complete track or pass data.
    let saved = report::<Outcome>(dir);
    meta.duration = Some(now().saturating_sub(meta.started));
    if cancel.is_cancelled() {
        meta.status = "cancelled".into();
    } else if let Err(error) = &result {
        meta.status = if saved.as_ref().is_some_and(|r| r.status == "contaminated") {
            "contaminated"
        } else {
            "failed"
        }
        .into();
        let reason = saved.as_ref().and_then(|r| r.reason.as_deref());
        meta.message = match reason.map(str::trim).filter(|s| !s.is_empty()) {
            Some(reason) => Some(format!("{reason} ({error:#})")),
            None if meta.status == "contaminated" => None,
            None if saved.is_none() => Some(format!(
                "{error:#}. Open the run folder to inspect runner-errors.log."
            )),
            None => Some(format!("{error:#}")),
        };
    } else if let Some(report) = saved {
        meta.status = match report.status.as_str() {
            "complete" | "contaminated" | "cancelled" => report.status,
            _ => "failed".into(),
        };
        meta.message = report.reason.filter(|s| !s.trim().is_empty());
    } else {
        meta.status = "failed".into();
        meta.message = Some(
            "VIrage produced no report. Open the run folder to inspect runner-errors.log.".into(),
        );
    }
    if meta.status == "contaminated" && meta.message.is_none() {
        meta.message = Some(DISTURBED.into());
    }
    write_metadata(dir, meta)?;
    if meta.status == "cancelled" {
        return Ok(());
    }
    if result.is_err() || meta.status == "failed" {
        anyhow::bail!("{}", meta.message.as_deref().unwrap_or("VIrage run failed"));
    }
    Ok(())
}

#[cfg(windows)]
pub fn run(
    base: &Path,
    config: &Config,
    request: &Request,
    cancel: &CancellationToken,
) -> Result<()> {
    ensure!(
        TRACKS.contains(&request.track.as_str()),
        "Unknown VIrage track"
    );
    ensure!(
        matches!(request.repeats, 1 | 3 | 5) && request.variants.len() <= 3,
        "Invalid benchmark series"
    );
    config.validate()?;
    let variants: Vec<_> = std::iter::once(None)
        .chain(request.variants.iter().map(Some))
        .map(|variant| variant_config(config, variant, request.uncapped))
        .collect::<Result<_>>()?;
    ensure!(
        request
            .overrides
            .keys()
            .all(|key| matches!(key.as_str(), "upscaler" | "upscaler_mode" | "ray_reconstruction")),
        "Unknown benchmark preset setting"
    );
    let variants: Vec<(Config, Values)> = variants;
    let variants: Vec<_> = variants
        .into_iter()
        .map(|(config, mut changes)| {
            for (key, value) in &request.overrides {
                changes.entry(key.clone()).or_insert_with(|| value.clone());
            }
            (config, changes)
        })
        .collect();
    // Ordinary Win32 paths: a verbatim prefix would reach the game's virtual drive.
    let core = std::path::absolute(&config.paths.larp_exe)?;
    let game = std::path::absolute(config.paths.game_dir.join(GAME_EXE))?;
    let data = config::data_dir(&config.paths.data_dir)?;
    let title_settings = settings::read_optional(&settings::path(&data))?;
    let package = unpack(base)?;
    let _desktop = if request.supersampled { Some(Desktop4k::set()?) } else { None };
    // (As VIrage takes it: relative to the folder of VIrage.asi.)
    let route = if matches!(
        request.track.as_str(),
        "virage-reference" | "atlantic" | "atlantic-day-night"
    ) {
        format!("tracks/{}.toml", request.track)
    } else {
        format!("tracks/zones/{}.toml", request.track)
    };
    let track = package.join(&route);
    ensure!(
        track.is_file(),
        "VIrage track is missing: {}",
        track.display()
    );
    let adapter = crate::hardware::detect().gpu;
    let history = base.join("benchmarks");
    fs::create_dir_all(&history)?;
    if cancel.is_cancelled() {
        return Ok(());
    }
    let developer_options = settings::read_optional(&settings::path(&data).with_file_name("overrides.ini"))?;
    let saves = crate::save_import::BenchmarkSaves::snapshot(&data)?;
    let scratch = tempfile::tempdir_in(base)?;
    let batch = scratch
        .path()
        .file_name()
        .context("Invalid benchmark series directory")?
        .to_string_lossy()
        .into_owned();
    for (variant, (config, overrides)) in variants.into_iter().enumerate() {
        if cancel.is_cancelled() {
            break;
        }
        let play = crate::process::benchmark_command(config.clone())?;
        // A fixed folder: LARP_MODS_DIR is part of the pipeline warm manifest's
        // identity, so a new path for every run would make the core rebuild
        // every pipeline at startup instead of reusing the previous run's list.
        let mods = package.clone();
        let mut warmed = false;
        for repeat in u8::from(!request.warmup)..=request.repeats {
            if cancel.is_cancelled() {
                break;
            }
            // Replay from the same save even after cancellation or an autosave.
            // Keep this directory until execute_run has reaped the child.
            let profile = tempfile::tempdir_in(scratch.path())?;
            let root = std::path::absolute(profile.path())?;
            let settings_file = settings::path(&root);
            // Environment overrides alone cannot reset a saved sync_interval
            // or a model to Auto. Change only this run's temporary profile.
            let isolated = settings::rewrite(&title_settings, &overrides)?;
            settings::atomic_write(&settings_file, isolated.as_bytes())?;
            if !developer_options.is_empty() {
                settings::atomic_write(&settings_file.with_file_name("overrides.ini"), developer_options.as_bytes())?;
            }
            saves.seed(&root)?;
            let values = settings::load(&root)?;
            let dir = tempfile::Builder::new()
                .prefix("run-")
                .tempdir_in(&history)?
                .keep();
            // The game itself, started as Play starts it, with VIrage as its only mod: it flies the track once and closes the game.
            let mut runner = Command::new(play.get_program());
            runner.args(play.get_args());
            if let Some(folder) = play.get_current_dir() {
                runner.current_dir(folder);
            }
            let snapshot = settings_for_run(&mut runner, &play, &config, &values, &overrides);
            isolate_data(&mut runner, &root);
            isolate_mods(&mut runner, &mods);
            runner
                .stdin(Stdio::null())
                .stdout(File::create(dir.join("runner.log"))?)
                .stderr(File::create(dir.join("runner-errors.log"))?)
                .env_remove("BENCHMARK_BOOT_FALLBACK")
                .env_remove("VIRAGE_SCOUT")
                .env("DARNER_MODS_DIR", &mods)
                .env("VIRAGE_AUTO", "1")
                .env("VIRAGE_EXIT", "1")
                .env("VIRAGE_ROUTE", &route)
                .env("VIRAGE_RUNS", "1")
                .env("VIRAGE_WARMUP_RUNS", "0")
                .env("VIRAGE_LABEL", "polka")
                .env("VIRAGE_SERIES_DIR", &dir)
                .env("BENCHMARK_RUN_DIR", &dir);
            let mut meta = Metadata {
                batch: batch.clone(),
                variant,
                repeat,
                warmup: repeat == 0,
                warmed,
                started: now(),
                duration: None,
                track: request.track.clone(),
                status: "running".into(),
                message: None,
                settings: snapshot,
                vodka: crate::updater::CURRENT_VERSION.to_owned(),
                virage: VERSION.to_owned(),
                adapter: adapter.clone(),
            };
            execute_run(runner, cancel, &dir, &mut meta)?;
            if meta.warmup {
                warmed = meta.status == "complete";
            }
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn run(_: &Path, _: &Config, _: &Request, _: &CancellationToken) -> Result<()> {
    anyhow::bail!("VIrage requires Windows");
}

/// Apply this after Play's environment. The core translates LARP_* names
/// into DARNER_* names. Both spellings must point to the same scratch data.
fn isolate_data(runner: &mut Command, profile: &Path) {
    runner
        .env("LARP_DATA_DIR", profile)
        .env("DARNER_DATA_DIR", profile)
        .env("LARP_ACHIEVEMENTS", "off")
        .env("DARNER_ACHIEVEMENTS", "off");
}

// Load VIrage's DLL without inheriting the player's executable-side mods.
fn isolate_mods(runner: &mut Command, mods: &Path) {
    runner
        .env("LARP_MODS_DIR", mods)
        .env("LARP_MODS_DIR_ONLY", "1")
        .env_remove("LARP_NO_MODS");
}

/// VIrage refuses a mods folder that still holds its DLL. The core can keep
/// it open for a moment after the previous run's game exits, so wait for it.
#[allow(dead_code)]
fn clear_leftover_mod(mods: &Path) -> Result<()> {
    let dll = mods.join("virage.dll");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        match fs::remove_file(&dll) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) if std::time::Instant::now() >= deadline => {
                anyhow::bail!("Cannot remove {}: {e}", dll.display())
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(500)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn benchmark_never_inherits_player_data_paths_or_unlocks() {
        let mut command = Command::new("polka-core.exe");
        for key in ["LARP_DATA_DIR", "DARNER_DATA_DIR"] {
            command.env(key, "player");
        }
        isolate_data(&mut command, Path::new("test profile"));
        for key in ["LARP_DATA_DIR", "DARNER_DATA_DIR"] {
            assert_eq!(env_value(&command, key), Some("test profile"));
        }
        for key in ["LARP_ACHIEVEMENTS", "DARNER_ACHIEVEMENTS"] {
            assert_eq!(env_value(&command, key), Some("off"));
        }
    }

    #[test]
    fn runner_loads_only_the_benchmark_mods() {
        let mut runner = Command::new("virage.exe");
        runner
            .env("LARP_NO_MODS", "1")
            .env("LARP_MODS_DIR", "player");
        isolate_mods(&mut runner, Path::new("benchmark-mods"));
        assert_eq!(env_value(&runner, "LARP_MODS_DIR"), Some("benchmark-mods"));
        assert_eq!(env_value(&runner, "LARP_MODS_DIR_ONLY"), Some("1"));
        assert!(
            runner
                .get_envs()
                .any(|(key, value)| key == "LARP_NO_MODS" && value.is_none())
        );
    }

    #[test]
    fn cache_needs_nonempty_compiled_entries() {
        for (folder, len) in [("shaders", 62), ("pipelines/blobs", 30)] {
            let base = tempfile::tempdir().unwrap();
            let root = base.path().join("cache");
            assert!(!cache_ready(&root));
            let shard = root.join(folder).join("af");
            fs::create_dir_all(&shard).unwrap();
            assert!(!cache_ready(&root));
            fs::write(shard.join("pending.tmp"), "partial").unwrap();
            let entry = shard.join("b".repeat(len));
            fs::write(&entry, []).unwrap();
            assert!(!cache_ready(&root));
            fs::write(entry, "compiled").unwrap();
            assert!(cache_ready(&root));
        }
    }

    #[cfg(windows)]
    #[test]
    fn runner_exit_one_is_reported() {
        let control = Control::default();
        let mut command = Command::new("cmd.exe");
        command.args(["/C", "exit", "1"]);
        let error = supervise(command, &control.reset())
            .unwrap_err()
            .to_string();
        assert!(error.contains("1"), "{error}");
    }

    #[cfg(windows)]
    #[test]
    fn failed_warmup_stops_series_and_records_exit_code() {
        let base = tempfile::tempdir().unwrap();
        let history = base.path().join("benchmarks");
        fs::create_dir(&history).unwrap();
        let control = Control::default();
        let result = (|| -> Result<()> {
            for repeat in 0..=1 {
                let dir = history.join(format!("run-{repeat}"));
                fs::create_dir(&dir)?;
                let mut meta = Metadata {
                    batch: "test".into(),
                    variant: 0,
                    repeat,
                    warmup: repeat == 0,
                    warmed: false,
                    started: now(),
                    duration: None,
                    track: "jason-house".into(),
                    status: "running".into(),
                    message: None,
                    settings: Values::new(),
                    vodka: "test".into(),
                    virage: VERSION.into(),
                    adapter: None,
                };
                let mut runner = Command::new("cmd.exe");
                runner.args(["/C", "exit", "1"]);
                execute_run(runner, &control.reset(), &dir, &mut meta)?;
            }
            Ok(())
        })();
        assert!(result.unwrap_err().to_string().contains("1"));
        let history = overview(base.path(), &control, base.path());
        assert_eq!(history.runs.len(), 1);
        let warmup = &history.runs[0].meta;
        assert!(warmup.warmup);
        assert_eq!(warmup.status, "failed");
        assert!(warmup.message.as_deref().unwrap().contains("1"));
        assert!(
            warmup
                .message
                .as_deref()
                .unwrap()
                .contains("runner-errors.log")
        );
        assert!(report::<Outcome>(&base.path().join("benchmarks/run-0")).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn contaminated_exit_stops_the_series_and_keeps_the_reason() {
        let error = contaminated_exit(r#""Background CPU load too high""#, 19);
        assert!(error.contains("Background CPU load too high"), "{error}");
        assert!(error.contains("19"), "{error}");
    }

    #[cfg(windows)]
    #[test]
    fn contaminated_exit_three_explains_a_missing_reason() {
        assert_eq!(contaminated_exit("null", 3), DISTURBED);
        assert_eq!(contaminated_exit(r#""   ""#, 3), DISTURBED);
    }

    #[cfg(windows)]
    fn contaminated_exit(reason: &str, code: u8) -> String {
        let base = tempfile::tempdir().unwrap();
        let history = base.path().join("benchmarks");
        fs::create_dir(&history).unwrap();
        let control = Control::default();
        let result = (|| -> Result<()> {
            for repeat in 1..=3 {
                let dir = history.join(format!("run-{repeat}"));
                fs::create_dir(&dir)?;
                fs::write(
                    dir.join("runner.cmd"),
                    format!(
                        "@echo off\r\nmkdir result\r\necho {{\"status\":\"contaminated\",\"reason\":{reason}}} >result\\run.json\r\nexit /b {code}\r\n"
                    ),
                )?;
                let mut runner = Command::new("cmd.exe");
                runner.current_dir(&dir).args(["/D", "/C", r".\runner.cmd"]);
                let mut meta = Metadata {
                    batch: "test".into(),
                    variant: 0,
                    repeat,
                    warmup: false,
                    warmed: false,
                    started: now(),
                    duration: None,
                    track: "jason-house".into(),
                    status: "running".into(),
                    message: None,
                    settings: Values::new(),
                    vodka: "test".into(),
                    virage: VERSION.into(),
                    adapter: None,
                };
                execute_run(runner, &control.reset(), &dir, &mut meta)?;
            }
            Ok(())
        })();
        let error = result.unwrap_err().to_string();
        let history = overview(base.path(), &control, base.path());
        assert_eq!(history.runs.len(), 1);
        assert_eq!(history.runs[0].meta.status, "contaminated");
        assert_eq!(
            history.runs[0].meta.message.as_deref(),
            Some(error.as_str())
        );
        error
    }

    #[test]
    fn only_existing_run_directories_can_be_managed() {
        let base = tempfile::tempdir().unwrap();
        let control = Control::default();
        let run = base.path().join("benchmarks/run-1");
        fs::create_dir_all(&run).unwrap();
        for other in [base.path().join("foo"), base.path().join("benchmarks/a/b")] {
            fs::create_dir_all(&other).unwrap();
            fs::write(other.join("vodka.json"), "{}").unwrap();
        }
        for drive in 'A'..='Z' {
            assert!(run_directory(base.path(), &format!(r"{drive}:\x")).is_err());
        }
        for id in ["../foo", "..", "a/b", "", "run-1"] {
            assert!(run_directory(base.path(), id).is_err());
            assert!(delete_run(base.path(), id, &control).is_err());
        }
        fs::write(run.join("vodka.json"), "{}").unwrap();
        for id in [
            "run-1/",
            "run-1/.",
            "run-1.",
            "run-1 ",
            r"run-1\",
            "run-1:stream",
        ] {
            assert!(run_directory(base.path(), id).is_err());
        }
        assert_eq!(run_directory(base.path(), "run-1").unwrap(), run);
        control.active.store(true, Ordering::Release);
        assert!(delete_run(base.path(), "run-1", &control).is_err());
        assert!(run.is_dir());
        control.active.store(false, Ordering::Release);
        delete_run(base.path(), "run-1", &control).unwrap();
        assert!(!run.exists());
    }

    #[test]
    fn installed_package_skips_download() {
        let base = tempfile::tempdir().unwrap();
        let package = base.path().join("benchmark-tools").join(PACKAGE);
        fs::create_dir_all(package.join("tools")).unwrap();
        for file in ["virage.exe", "tools/virage.dll", "manifest.json"] {
            fs::write(package.join(file), []).unwrap();
        }
        let control = Control::default();
        control.active.store(true, Ordering::Release);
        let status = overview(base.path(), &control, base.path());
        assert!(status.virage_installed && !status.downloading);
        assert_eq!(
            install(base.path(), &control.reset()).unwrap(),
            Some(package)
        );
    }

    #[test]
    fn stop_interrupts_stalled_headers_and_partial_downloads() {
        use std::{io::Read, net::TcpListener, sync::mpsc};
        for partial in [false, true] {
            let base = tempfile::tempdir().unwrap();
            let control = Control::default();
            let cancel = control.reset();
            let server = TcpListener::bind("127.0.0.1:0").unwrap();
            let request = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap()
                .get(format!("http://{}", server.local_addr().unwrap()));
            let (tx, rx) = mpsc::channel();
            thread::scope(|scope| {
                scope.spawn(|| {
                    tx.send(download(request, &cancel, base.path())).unwrap();
                });
                let (mut socket, _) = server.accept().unwrap();
                let mut buf = [0; 1024];
                assert!(socket.read(&mut buf).unwrap() > 0);
                if partial {
                    socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 42\r\n\r\nx")
                        .unwrap();
                }
                control.stop();
                assert!(
                    rx.recv_timeout(Duration::from_secs(2))
                        .unwrap()
                        .unwrap()
                        .is_none()
                );
            });
            assert_eq!(fs::read_dir(base.path()).unwrap().count(), 0);
            assert!(install(base.path(), &cancel).unwrap().is_none());
        }
    }

    #[cfg(windows)]
    #[test]
    fn explicit_cancellation_is_recorded_separately() {
        let dir = tempfile::tempdir().unwrap();
        let control = Control::default();
        let cancel = control.reset();
        control.stop();
        let mut meta = Metadata {
            batch: "test".into(),
            variant: 0,
            repeat: 0,
            warmup: true,
            warmed: false,
            started: now(),
            duration: None,
            track: "jason-house".into(),
            status: "running".into(),
            message: None,
            settings: Values::new(),
            vodka: "test".into(),
            virage: VERSION.into(),
            adapter: None,
        };
        let mut runner = Command::new("cmd.exe");
        runner.args(["/C", "exit", "1"]);
        execute_run(runner, &cancel, dir.path(), &mut meta).unwrap();
        let saved: Metadata = read_json(&dir.path().join("vodka.json")).unwrap();
        assert_eq!(saved.status, "cancelled");
        assert!(saved.message.is_none());
    }

    #[test]
    fn uncapped_runs_use_the_numeric_cap_and_never_generate_frames() {
        let mut base = Config::default();
        base.launch.vsync = true;
        let values = Values::from([("pace".into(), "auto".into()), ("sync_interval".into(), "2".into())]);
        let (config, overrides) = variant_config(&base, None, true).unwrap();
        assert!(!config.launch.vsync);
        let mut runner = Command::new("virage.exe");
        let snapshot = settings_for_run(
            &mut runner,
            Command::new("polka-core.exe").env("LARP_XESS_FG", "3"),
            &config,
            &values,
            &overrides,
        );
        assert_eq!(env_value(&runner, "LARP_XESS_FG"), Some("0"));
        assert_eq!(snapshot["vsync"], "off");
        assert_eq!(snapshot["pace"], "off");
        assert_eq!(snapshot["sync_interval"], DEFAULT);
        assert_eq!(env_value(&runner, "LARP_DEPTH_OF_FIELD"), Some("off"));
        let original = "sync_interval=2\nframe_rate=30\npace=auto\ndepth_of_field=on\n";
        let run = settings::parse(&settings::rewrite(original, &overrides).unwrap());
        assert_eq!(run["pace"], "off");
        assert_eq!(run["frame_rate"], "unlimited");
        assert_eq!(run["depth_of_field"], "off");
        assert!(!run.contains_key("sync_interval"));
        assert_eq!(env_value(&runner, "LARP_PACE"), Some("off"));
        assert_eq!(snapshot["frame_rate"], "unlimited");
        assert_eq!(snapshot["frame_generation"], "off");
        assert_eq!(env_value(&runner, "LARP_FRAME_RATE"), Some("1000"));
        assert_eq!(env_value(&runner, "LARP_FRAME_GENERATION"), Some("off"));

        let (config, overrides) = variant_config(&base, None, false).unwrap();
        assert!(config.launch.vsync);
        let mut runner = Command::new("virage.exe");
        let snapshot = settings_for_run(
            &mut runner,
            &Command::new("polka-core.exe"),
            &config,
            &values,
            &overrides,
        );
        assert_eq!(snapshot["vsync"], "on");
        assert_eq!(snapshot["pace"], "auto");
        assert_eq!(snapshot["sync_interval"], "2");
        assert_eq!(env_value(&runner, "LARP_PACE"), None);
        assert_eq!(env_value(&runner, "LARP_FRAME_RATE"), None);
    }

    #[test]
    fn the_core_arguments_reach_virage_without_the_title_arguments() {
        let mut play = Command::new("polka-core.exe");
        play.args([
            "run",
            "game.exe",
            "--execute",
            "--console",
            "series-x",
            "--",
            "-skipToIIS",
        ]);
        assert_eq!(port_args(&play), ["--arg=--console", "--arg=series-x"]);
    }

    #[test]
    fn the_upscaler_mode_reaches_the_core_as_its_render_scale() {
        assert_eq!(launch_value("upscaler_mode", "performance"), "0.5");
        assert_eq!(launch_value("upscaler", "dlss"), "dlss");
    }

    #[test]
    fn a_variant_changes_only_what_it_names() {
        let variant = Variant {
            resolution: "current".into(),
            profile: "series-x".into(),
            upscaler: "dlss".into(),
            upscaler_mode: "current".into(),
            texture_detail: "current".into(),
        };
        let (config, overrides) =
            variant_config(&Config::default(), Some(&variant), false).unwrap();
        assert_eq!(config.launch.console, "series-x");
        assert_eq!(overrides.get("upscaler").map(String::as_str), Some("dlss"));
        assert!(!overrides.contains_key("upscaler_mode"));
        assert!(!overrides.contains_key("frame_rate"));
    }
}
