//! Polka's own releases, on GitHub: which there are, and fetching one.
//!
//! A release is never laid over the running build. Its ZIP is downloaded, checked against the SHA-256 digest GitHub publishes for the
//! file, and unpacked into a new folder beside this one (`Polka-v1.2.3`), which is then shown. The build in use stays as it is.
use super::*;

const API: &str = "https://api.github.com/repos/polka-port/polka/releases?per_page=60";
const PAGE: &str = "https://github.com/polka-port/polka/releases";
/// Where GitHub sends the download of a release file.
const FILE_HOSTS: &[&str] = &["release-assets.githubusercontent.com", "objects.githubusercontent.com"];
/// The most a release may unpack to.
const MAX_UNPACKED: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    name: Option<String>,
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    browser_download_url: String,
    digest: Option<String>,
}

/// A release that can be fetched: what the launcher shows, and the digest its ZIP must have.
struct Found {
    info: UpdateInfo,
    version: SemVer,
    sha256: Option<String>,
}

/// `v1.2.3-native` (the releases' tags) or `v1.2.3` (what the launcher's list hands back): the version, when it is a plain one.
fn version_of(tag: &str) -> Option<(SemVer, String)> {
    let text = tag.strip_prefix('v')?;
    let text = text.strip_suffix("-native").unwrap_or(text);
    let version = parse_semver(text)?;
    (text == format!("{}.{}.{}", version.major, version.minor, version.patch)).then(|| (version, text.to_owned()))
}

fn client(timeout: Duration) -> Result<Client> {
    Client::builder()
        .https_only(true)
        .referer(false)
        .redirect(Policy::custom(|attempt| {
            // Only a release file's download is sent on, and only to GitHub's file hosts.
            let from_page = attempt.previous().first().is_some_and(|first| first.as_str().starts_with(&format!("{PAGE}/download/")));
            let to_files = attempt.url().scheme() == "https" && attempt.url().host_str().is_some_and(|host| FILE_HOSTS.contains(&host));
            if from_page && to_files && attempt.previous().len() <= 3 {
                attempt.follow()
            } else {
                attempt.error("Refusing an unexpected redirect of a Polka release")
            }
        }))
        .connect_timeout(Duration::from_secs(15))
        .timeout(timeout)
        .user_agent(format!("Polka-Launcher/{CURRENT_VERSION}"))
        .build()
        .context("Creating the HTTP client for Polka's releases")
}

/// The stable releases with their ZIP, newest first.
fn found() -> Result<Vec<Found>> {
    let response = client(Duration::from_secs(20))?
        .get(API)
        .header("Accept", "application/vnd.github+json")
        .send()
        .context("Asking github.com for Polka's releases")?;
    ensure!(response.status().is_success(), "github.com returned HTTP {}", response.status());
    let mut text = String::new();
    response.take(8 * 1024 * 1024 + 1).read_to_string(&mut text).context("Reading Polka's releases")?;
    ensure!(text.len() <= 8 * 1024 * 1024, "The list of releases is too long");
    let releases: Vec<Release> = serde_json::from_str(&text).context("Reading the list of Polka's releases")?;
    let mut all: Vec<Found> = releases
        .into_iter()
        .filter(|release| !release.draft && !release.prerelease)
        .filter_map(|release| {
            let (version, text) = version_of(&release.tag_name)?;
            let name = format!("Polka-v{text}.zip");
            let zip = release.assets.iter().find(|asset| asset.name == name)?;
            let url = format!("{PAGE}/download/{}/{name}", release.tag_name);
            (zip.browser_download_url == url && (1..=MAX_RELEASE_ZIP).contains(&zip.size)).then(|| Found {
                sha256: zip
                    .digest
                    .as_deref()
                    .and_then(|digest| digest.strip_prefix("sha256:"))
                    .filter(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                    .map(str::to_ascii_lowercase),
                info: UpdateInfo {
                    current_version: CURRENT_VERSION.to_owned(),
                    update_available: is_newer(CURRENT_VERSION, &text),
                    latest_version: text,
                    release_name: release.name.filter(|name| !name.trim().is_empty()).unwrap_or_else(|| release.tag_name.clone()),
                    release_url: format!("{PAGE}/tag/{}", release.tag_name),
                    notes: release.body.unwrap_or_default(),
                    asset_url: Some(url),
                    asset_size: Some(zip.size),
                    checksums_url: None,
                    source: "github.com".to_owned(),
                },
                version,
            })
        })
        .collect();
    all.sort_by(|a, b| b.version.cmp(&a.version));
    all.dedup_by(|a, b| a.version == b.version);
    Ok(all)
}

/// The newest release; when there is none yet, this build as it is.
pub(super) fn latest() -> Result<UpdateInfo> {
    Ok(found()?.into_iter().next().map_or_else(
        || UpdateInfo {
            current_version: CURRENT_VERSION.to_owned(),
            latest_version: CURRENT_VERSION.to_owned(),
            update_available: false,
            release_name: String::new(),
            release_url: PAGE.to_owned(),
            notes: String::new(),
            asset_url: None,
            asset_size: None,
            checksums_url: None,
            source: "github.com".to_owned(),
        },
        |release| release.info,
    ))
}

/// Every other release than this build's, newest first.
pub fn previous_releases() -> Result<Vec<UpdateInfo>> {
    Ok(found()?.into_iter().map(|release| release.info).filter(|info| info.latest_version != CURRENT_VERSION).collect())
}

/// A file of the ZIP as a path below the new folder: plain names only, nothing that leads out of it.
fn entry(raw: &str) -> Option<PathBuf> {
    let name = raw.replace('\\', "/");
    if name.is_empty() || name.ends_with('/') || name.contains(':') {
        return None;
    }
    let mut clean = PathBuf::new();
    for part in Path::new(&name).components() {
        match part {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => (),
            _ => return None,
        }
    }
    (!clean.as_os_str().is_empty()).then_some(clean)
}

/// Downloads the release `tag` (the newest when none is named) into a new folder beside this build's and shows it.
pub(super) fn fetch(app: &AppHandle, tag: Option<&str>) -> Result<UpdateInfo> {
    let all = found()?;
    let release = match tag {
        Some(tag) => {
            let (version, _) = version_of(tag).context("Choose one of Polka's releases, such as v1.1.8")?;
            all.into_iter().find(|release| release.version == version).with_context(|| format!("Polka has no release {tag}"))?
        }
        None => all.into_iter().next().context("Polka has no release yet")?,
    };
    let version = release.info.latest_version.clone();
    let expected = release
        .sha256
        .with_context(|| format!("github.com gives no SHA-256 for Polka v{version}, so the download cannot be checked. Take it from {PAGE} by hand."))?;
    let url = release.info.asset_url.clone().context("The release has no ZIP")?;
    let size = release.info.asset_size;

    let here = std::env::current_exe().context("Finding this launcher")?;
    let folder = here.parent().and_then(Path::parent).context("This launcher's folder has no folder above it")?;
    let target = folder.join(format!("Polka-v{version}"));
    ensure!(!target.exists(), "{} is already there. Open it, or move it away to download again.", target.display());

    emit_progress(app, "downloading", format!("Downloading Polka v{version}…"), 0, size);
    let mut response = client(Duration::from_secs(900))?.get(&url).send().with_context(|| format!("Downloading Polka v{version}"))?;
    ensure!(response.status().is_success(), "The download returned HTTP {}", response.status());
    let mut file = tempfile::Builder::new().prefix(".polka-download-").tempfile_in(folder).context("Making room for the download")?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    let (mut done, mut told) = (0u64, Instant::now());
    loop {
        let read = response.read(&mut buffer).context("Reading the download")?;
        if read == 0 {
            break;
        }
        done += read as u64;
        ensure!(done <= MAX_RELEASE_ZIP, "The download is larger than a Polka release can be");
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read]).context("Writing the download")?;
        if told.elapsed() >= Duration::from_millis(120) {
            told = Instant::now();
            emit_progress(app, "downloading", format!("Downloading Polka v{version}…"), done, size);
        }
    }
    let got: String = hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    ensure!(got == expected, "The download of Polka v{version} does not match its SHA-256 on github.com. Nothing was unpacked.");

    emit_progress(app, "installing", format!("Unpacking Polka v{version}…"), done, size);
    let mut archive = ZipArchive::new(file.reopen().context("Opening the download")?).context("Opening the downloaded ZIP")?;
    // Unpacked beside the target first, so a half-unpacked folder never carries the release's name.
    let staging = tempfile::Builder::new().prefix(".polka-unpack-").tempdir_in(folder).context("Making the new folder")?;
    let mut room = MAX_UNPACKED;
    for index in 0..archive.len() {
        let mut member = archive.by_index(index).context("Reading the ZIP")?;
        if member.is_dir() {
            continue;
        }
        let path = entry(member.name()).with_context(|| format!("The ZIP holds a name that is not allowed: {}", member.name()))?;
        ensure!(member.size() <= room, "The release unpacks to more than is allowed");
        let to = staging.path().join(&path);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).with_context(|| format!("Making {}", parent.display()))?;
        }
        let mut out = File::create(&to).with_context(|| format!("Writing {}", path.display()))?;
        let copied = std::io::copy(&mut member.by_ref().take(room + 1), &mut out).with_context(|| format!("Unpacking {}", path.display()))?;
        ensure!(copied <= room, "The release unpacks to more than is allowed");
        room -= copied;
    }
    // (A ZIP whose files all lie in one folder: that folder becomes the new one.)
    let inner: Vec<PathBuf> = fs::read_dir(staging.path())
        .context("Reading what was unpacked")?
        .filter_map(|found| found.ok().map(|found| found.path()))
        .collect();
    let unpacked = staging.keep();
    let from = match inner.as_slice() {
        [only] if only.is_dir() => only.clone(),
        _ => unpacked.clone(),
    };
    fs::rename(&from, &target).with_context(|| format!("Naming the new folder {}", target.display()))?;
    if from != unpacked
        && let Err(error) = fs::remove_dir(&unpacked)
    {
        eprintln!("updater: the empty folder {} could not be removed: {error}", unpacked.display());
    }
    if let Err(error) = std::process::Command::new("explorer").arg(&target).spawn() {
        eprintln!("updater: {} could not be shown: {error}", target.display());
    }
    Ok(release.info)
}

#[cfg(test)]
mod release_tests {
    use super::*;

    #[test]
    fn native_release_tags_and_assets_use_the_same_version() {
        let tag = format!("v{CURRENT_VERSION}-native");
        let (_, version) = version_of(&tag).expect("stable release");
        assert_eq!(version, CURRENT_VERSION);
        assert!(version_of("v1.2.0-beta").is_none());
        assert!(version_of("nightly").is_none());
    }

    #[test]
    fn release_paths_stay_in_the_download() {
        for path in ["Polka/Polka.exe", "Polka/bin/polka_native.dll", "Polka/bin/make-pack.exe"] {
            assert_eq!(entry(path).as_deref(), Some(Path::new(path)));
        }
        for path in ["../replace.exe", "Polka/../replace.exe", "/tmp/wrong", r"C:\escape", r"..\escape", "Polka/a:stream", ""] {
            assert_eq!(entry(path), None, "{path}");
        }
    }
}
