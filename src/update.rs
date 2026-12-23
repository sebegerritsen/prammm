//! Prammm updates itself: it looks for a newer release on GitHub, downloads it, checks that it
//! really comes from us, and hands it to the tray, which installs it between calls.
//!
//! An update installs without asking, so what was downloaded is checked first, and again just
//! before it is installed:
//! - Mac: Apple's signature of the disk image and of the app in it must be our Developer ID.
//! - Windows: the installer isn't signed the Windows way. The release has a signature next to
//!   it (`<installer>.sig`, made by the build workflow) that must fit `UPDATE_KEYS`.
//!
//! The version is part of what is signed, so an old release can't pass for a new one.

use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::Sender;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local};
use log::{info, warn};
use rsa::pkcs8::DecodePublicKey;
use rsa::{Pkcs1v15Sign, PublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::{paths, tr};

const RELEASES_URL: &str = "https://api.github.com/repos/sebegerritsen/prammm/releases?per_page=10";
/// The build workflow plays a whole update with a pretend release (scripts/test-update.sh), and
/// sets this and other things for it. Only in a build with the feature `update-test`, which is
/// never released: in any other build this is always None.
fn test_setting(name: &str) -> Option<String> {
    if cfg!(feature = "update-test") { std::env::var(name).ok() } else { None }
}

/// Where the user can get a release by hand.
const DOWNLOAD_PAGE: &str = "github.com/sebegerritsen/prammm/releases";

/// The public keys that Windows installers may be signed with: the key of our Developer ID
/// certificate, which the build has already. To change it, first release a version that lists
/// the new key too and is signed with the old one; copies without the new key can't update.
#[cfg_attr(target_os = "macos", allow(dead_code))] // Windows only, but tested on both.
const UPDATE_KEYS: &[&str] = &[include_str!("../installer/update-key.pem")];

/// What Apple's signature must say: a Developer ID certificate of our team.
#[cfg(target_os = "macos")]
const REQUIREMENT: &str = "=anchor apple generic \
    and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
    and certificate leaf[field.1.2.840.113635.100.6.1.13] exists \
    and certificate leaf[subject.OU] = \"7KC2K9972A\"";

/// After the start, so the start itself and a call in progress come first.
const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(4 * 3600);
/// After an error, or when a release has no installers yet (the build adds them later).
const CHECK_AGAIN: Duration = Duration::from_secs(3600);
/// An installer is about 30 MB; far more than that is not one of ours.
const MAX_SIZE: u64 = 1 << 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u64; 3]);

impl Version {
    /// "0.1.4" or "v0.1.4". None for anything else, such as "0.2.0-beta".
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.strip_prefix('v').unwrap_or(text).split('.').map(|p| p.parse().ok());
        let version = Self([parts.next()??, parts.next()??, parts.next()??]);
        parts.next().is_none().then_some(version)
    }

    pub fn current() -> Self {
        let pretend = test_setting("PRAMMM_TEST_VERSION");
        Self::parse(pretend.as_deref().unwrap_or(env!("CARGO_PKG_VERSION"))).expect("the version in Cargo.toml")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0[0], self.0[1], self.0[2])
    }
}

/// A release as GitHub's API describes it.
#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Debug, Clone, Deserialize)]
struct Asset {
    name: String,
    state: String,
    size: u64,
    browser_download_url: String,
}

/// A newer version that has its installer.
#[derive(Debug)]
struct Available {
    version: Version,
    installer: Asset,
    /// Windows: the signature file.
    signature: Option<Asset>,
}

#[derive(Debug, PartialEq)]
enum Search {
    UpToDate,
    /// A newer release without its installer, or not all of it.
    NotReady(Version),
    Found(Available),
}

impl PartialEq for Available {
    fn eq(&self, other: &Self) -> bool {
        self.version == other.version
    }
}

/// The newest release after `current` that can be installed.
fn search(releases: &[Release], current: Version, windows: bool) -> Search {
    let mut newer: Vec<(Version, &Release)> = releases
        .iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| Some((Version::parse(&r.tag_name)?, r)))
        .filter(|(version, _)| *version > current)
        .collect();
    newer.sort_by_key(|(version, _)| std::cmp::Reverse(*version));
    let Some((newest, _)) = newer.first() else {
        return Search::UpToDate;
    };
    for (version, release) in &newer {
        let asset = |name: &str| release.assets.iter().find(|a| a.name == name && a.state == "uploaded").cloned();
        let name = if windows { format!("Prammm-Setup-{version}.exe") } else { format!("Prammm-{version}.dmg") };
        let signature = asset(&format!("{name}.sig"));
        if let Some(installer) = asset(&name)
            && (signature.is_some() || !windows)
        {
            return Search::Found(Available { version: *version, installer, signature });
        }
    }
    Search::NotReady(*newest)
}

/// The lines that are signed for a Windows installer. build.yml writes the same ones.
#[cfg_attr(target_os = "macos", allow(dead_code))] // Windows only, but tested on both.
fn signed_text(version: Version, installer: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    let mut file = File::open(installer)?;
    let mut buffer = vec![0; 1 << 16];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    let hash: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("prammm-update\nwindows\n{version}\n{hash}\n"))
}

/// Checks the signature (RSA, PKCS #1 v1.5 with SHA-256, in hex) with each of the keys.
#[cfg_attr(target_os = "macos", allow(dead_code))] // Windows only, but tested on both.
fn check_signature(text: &str, signature: &str, keys: &[&str]) -> Result<()> {
    let signature = signature.trim();
    ensure!(signature.is_ascii() && signature.len().is_multiple_of(2), "the signature is not hex");
    let signature: Vec<u8> = (0..signature.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&signature[i..i + 2], 16))
        .collect::<Result<_, _>>()
        .context("the signature is not hex")?;
    let hash = Sha256::digest(text.as_bytes());
    for key in keys {
        let key = PublicKey::from_public_key_pem(key).context("a key in UPDATE_KEYS is not valid")?;
        if key.verify(Pkcs1v15Sign::new::<Sha256>(), &hash, &signature).is_ok() {
            return Ok(());
        }
    }
    bail!("the signature is not ours")
}

/// A downloaded and checked update, waiting for a quiet moment.
#[derive(Debug)]
pub struct Ready {
    pub version: Version,
    installer: PathBuf,
    /// Windows: the text of the signature file.
    signature: String,
}

impl Ready {
    /// Is the download from us, and the version it says it is?
    fn check(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            // The app inside is checked when it is installed.
            let _ = &self.signature;
            mac::check_signature(&self.installer)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let text = signed_text(self.version, &self.installer)?;
            match test_setting("PRAMMM_TEST_KEY") {
                Some(key) => check_signature(&text, &self.signature, &[&key]),
                None => check_signature(&text, &self.signature, UPDATE_KEYS),
            }
        }
    }

    /// Installs the update over this copy of Prammm. The caller stops the service first, and
    /// starts Prammm again after it, whether this worked or not.
    pub fn install(&self) -> Result<()> {
        let mut state = State::load().filter(|s| s.version == self.version.to_string()).unwrap_or_default();
        state.version = self.version.to_string();
        state.attempts += 1;
        state.last = Local::now();
        // Written first: if this goes wrong halfway, the next start knows about it.
        state.save()?;
        self.check()?;
        info!("update: installing {}", self.version);
        self.replace()
    }

    #[cfg(target_os = "macos")]
    fn replace(&self) -> Result<()> {
        let bundle = app_bundle().context("not running from an app")?;
        mac::install(&self.installer, self.version, &bundle)
    }

    /// Runs the installer without windows. /update=1 (see prammm.iss) leaves the models and
    /// Claude's settings alone, and doesn't start Prammm: we do.
    #[cfg(not(target_os = "macos"))]
    fn replace(&self) -> Result<()> {
        let log = dir().join("install.log");
        let mut setup = Command::new(&self.installer)
            .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/update=1"])
            .arg(format!("/LOG={}", log.display()))
            .spawn()
            .context("cannot start the installer")?;
        let started = std::time::Instant::now();
        loop {
            if let Some(status) = setup.try_wait()? {
                ensure!(status.success(), "the installer stopped with {status}; see {}", log.display());
                return Ok(());
            }
            // Prammm records nothing while this runs, so don't wait for ever.
            ensure!(started.elapsed() < Duration::from_secs(600), "the installer did not finish");
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

/// Starts the tray that is installed now. This one must have let go of its lock.
pub fn restart_tray() -> Result<()> {
    #[cfg(target_os = "macos")]
    if let Some(bundle) = app_bundle() {
        // -n: this process may still count as the running app.
        return run(Command::new("/usr/bin/open").args(["-n", "-g"]).arg(bundle));
    }
    Command::new(crate::platform::sibling_exe("prammm-tray")).spawn()?;
    Ok(())
}

/// Looks for updates for as long as the tray runs, and sends the first one that is ready.
pub fn watch(ready: Sender<Ready>) {
    if test_setting("PRAMMM_TEST_RELEASES").is_none() {
        std::thread::sleep(FIRST_CHECK);
    }
    clean_up();
    if test_setting("PRAMMM_TEST_RELEASES").is_none()
        && let Err(e) = can_update()
    {
        info!("update: this copy of Prammm does not update itself: {e:#}");
        return;
    }
    loop {
        let wait = if Config::load_or_create().is_ok_and(|c| c.auto_update) {
            match look("download") {
                Ok(Some(update)) => {
                    info!("update: {} is ready to install", update.version);
                    let _ = ready.send(update);
                    return;
                }
                Ok(None) => CHECK_EVERY,
                Err(e) => {
                    warn!("update: {e:#}");
                    CHECK_AGAIN
                }
            }
        } else {
            CHECK_AGAIN
        };
        std::thread::sleep(wait);
    }
}

/// Looks for a newer version, downloads it into this folder in `updates`, and checks it.
pub fn look(folder: &str) -> Result<Option<Ready>> {
    let agent = agent();
    let releases: Vec<Release> = serde_json::from_str(
        &agent
            .get(test_setting("PRAMMM_TEST_RELEASES").as_deref().unwrap_or(RELEASES_URL))
            .header("Accept", "application/vnd.github+json")
            .call()
            .context("cannot look for a new version")?
            .body_mut()
            .read_to_string()?,
    )?;
    let available = match search(&releases, Version::current(), cfg!(windows)) {
        Search::UpToDate => return Ok(None),
        Search::NotReady(version) => bail!("{version} has no installer yet"),
        Search::Found(available) => available,
    };
    let version = available.version;
    if let Some(state) = State::load()
        && state.version == version.to_string()
        && !state.may_try_again(Local::now())
    {
        info!("update: installing {version} failed before; it is tried again later");
        return Ok(None);
    }

    let folder = dir().join(folder);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder)?;
    let signature = match &available.signature {
        Some(asset) if cfg!(windows) => agent
            .get(&asset.browser_download_url)
            .call()
            .context("cannot download the signature")?
            .body_mut()
            .with_config()
            .limit(10_000)
            .read_to_string()?,
        _ => String::new(),
    };
    let size = available.installer.size;
    ensure!(size <= MAX_SIZE, "the installer of {version} is too big ({size} bytes)");
    let installer = folder.join(&available.installer.name);
    let mut response = agent
        .get(&available.installer.browser_download_url)
        .call()
        .with_context(|| format!("cannot download {version}"))?;
    let written = std::io::copy(
        &mut response.body_mut().with_config().limit(MAX_SIZE).reader(),
        &mut File::create(&installer)?,
    )
    .with_context(|| format!("cannot download {version}"))?;
    ensure!(written == size, "the download of {version} is incomplete ({written} of {size} bytes)");

    let ready = Ready { version, installer, signature };
    if let Err(e) = ready.check() {
        let _ = fs::remove_dir_all(&folder);
        return Err(e.context(format!("the download of {version} was refused")));
    }
    Ok(Some(ready))
}

/// HTTPS through the system's own TLS, so the certificates (and proxies) this computer trusts work.
fn agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .https_only(test_setting("PRAMMM_TEST_RELEASES").is_none())
        .user_agent(concat!("prammm/", env!("CARGO_PKG_VERSION")))
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_global(Some(Duration::from_secs(30 * 60)))
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
}

/// Can this copy be replaced by a release? Not one that was built here or runs from the disk image.
pub fn can_update() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let bundle = app_bundle().context("it does not run from an app")?;
        let path = bundle.to_string_lossy();
        ensure!(
            !path.starts_with("/Volumes/") && !path.contains("/AppTranslocation/"),
            "it is not in the Applications folder"
        );
        mac::check_signature(&bundle)
    }
    #[cfg(not(target_os = "macos"))]
    {
        // The installer's uninstaller lies next to the programs.
        let uninstaller = crate::platform::sibling_exe("unins000");
        ensure!(uninstaller.is_file(), "it was not installed by the installer");
        Ok(())
    }
}

/// `/Applications/Prammm.app` when this program runs from an app bundle.
#[cfg(target_os = "macos")]
pub fn app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let bundle = exe.parent()?.parent()?.parent()?;
    (bundle.extension()? == "app").then(|| bundle.to_path_buf())
}

/// The download, the installer's log and `state.json`.
fn dir() -> PathBuf {
    paths::local_dir().join("updates")
}

/// The programs that the last update moved aside because they were still running (Windows).
fn clean_up() {
    #[cfg(windows)]
    if let Some(folder) = std::env::current_exe().ok().as_deref().and_then(Path::parent)
        && let Ok(entries) = fs::read_dir(folder)
    {
        for path in entries.flatten().map(|e| e.path()) {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if name.starts_with("prammm") && name.contains(".exe.old") {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

/// The last update that was installed, or that should have been.
#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    version: String,
    attempts: u32,
    last: DateTime<Local>,
    /// The user knows that it failed.
    #[serde(default)]
    told: bool,
}

impl State {
    fn path() -> PathBuf {
        dir().join("state.json")
    }

    fn load() -> Option<Self> {
        serde_json::from_str(&fs::read_to_string(Self::path()).ok()?).ok()
    }

    fn save(&self) -> Result<()> {
        fs::create_dir_all(dir())?;
        fs::write(Self::path(), serde_json::to_string(self)?)?;
        Ok(())
    }

    /// A day after the first failure, two days after the second, and so on.
    fn may_try_again(&self, now: DateTime<Local>) -> bool {
        now - self.last >= chrono::Duration::days(self.attempts.into())
    }
}

/// What to tell the user at the start, after an update: that it worked, or once that it didn't.
pub fn message_after_start() -> Option<String> {
    let mut state = State::load()?;
    let version = Version::parse(&state.version)?;
    let current = Version::current();
    if version <= current {
        info!("update: now {current}");
        let _ = fs::remove_dir_all(dir());
        return (version == current)
            .then(|| tr!("Prammm was updated to version {version}.", "Prammm is bijgewerkt naar versie {version}."));
    }
    warn!("update: {version} was not installed (attempt {})", state.attempts);
    if state.told {
        return None;
    }
    state.told = true;
    let _ = state.save();
    Some(tr!(
        "Prammm could not update itself to version {version}. Get it from {DOWNLOAD_PAGE}.",
        "Prammm kon zichzelf niet bijwerken naar versie {version}. Haal die op via {DOWNLOAD_PAGE}."
    ))
}

/// Runs a system tool; the error has what it said.
#[cfg(target_os = "macos")]
fn run(command: &mut Command) -> Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command.output().with_context(|| format!("cannot run {program}"))?;
    ensure!(
        output.status.success(),
        "{program}: {} ({})",
        String::from_utf8_lossy(&output.stderr).trim(),
        output.status
    );
    Ok(())
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;

    /// Signed by us, and unchanged since. For a disk image or an app.
    pub fn check_signature(path: &Path) -> Result<()> {
        run(Command::new("/usr/bin/codesign").args(["--verify", "--deep", "--strict", "-R", REQUIREMENT]).arg(path))
            .context("not signed by Prammm's developer")
    }

    fn app_version(app: &Path) -> Result<String> {
        let output = Command::new("/usr/bin/plutil")
            .args(["-extract", "CFBundleShortVersionString", "raw", "-o", "-"])
            .arg(app.join("Contents").join("Info.plist"))
            .output()?;
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// A disk image that is open, closed on drop.
    struct Mounted(PathBuf);

    impl Drop for Mounted {
        fn drop(&mut self) {
            if let Err(e) = run(Command::new("/usr/bin/hdiutil").args(["detach", "-force", "-quiet"]).arg(&self.0)) {
                warn!("update: cannot close the disk image: {e:#}");
            }
        }
    }

    /// Puts the app from the disk image in the place of `bundle`. The new app is copied next to
    /// it and checked there, so the swap is two renames, and undone when the second one fails.
    /// Programs that still run from the old app (the window, Claude's connection) keep running.
    pub fn install(image: &Path, version: Version, bundle: &Path) -> Result<()> {
        let staging = bundle.parent().context("the app has no folder")?.join(".Prammm-update");
        if staging.exists() {
            fs::remove_dir_all(&staging).context("cannot remove the last update")?;
        }
        fs::create_dir(&staging).context("cannot write next to the app")?;
        let result = swap(image, version, bundle, &staging);
        // Holds the old app now. Never remove it when it could not be put back.
        if bundle.exists() {
            let _ = fs::remove_dir_all(&staging);
        }
        result
    }

    fn swap(image: &Path, version: Version, bundle: &Path, staging: &Path) -> Result<()> {
        let new = staging.join("Prammm.app");
        {
            let mount = image.with_extension("mount");
            fs::create_dir_all(&mount)?;
            run(Command::new("/usr/bin/hdiutil")
                .args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-quiet", "-mountpoint"])
                .arg(&mount)
                .arg(image))?;
            let mounted = Mounted(mount);
            run(Command::new("/usr/bin/ditto").arg(mounted.0.join("Prammm.app")).arg(&new))?;
        }
        check_signature(&new)?;
        let found = app_version(&new)?;
        ensure!(found == version.to_string(), "the disk image holds version {found:?}, not {version}");
        let old = staging.join("Old.app");
        fs::rename(bundle, &old).context("cannot move the old app")?;
        if let Err(e) = fs::rename(&new, bundle) {
            fs::rename(&old, bundle).context("cannot put the old app back")?;
            return Err(e).context("cannot move the new app into place");
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Replaces a pretend app with a real release: PRAMMM_TEST_DMG is the disk image of
        /// PRAMMM_TEST_DMG_VERSION. The build workflow runs this.
        #[test]
        #[ignore = "needs a signed release"]
        fn installs_a_release() {
            let image = PathBuf::from(std::env::var("PRAMMM_TEST_DMG").unwrap());
            let version = Version::parse(&std::env::var("PRAMMM_TEST_DMG_VERSION").unwrap()).unwrap();
            let root = std::env::temp_dir().join(format!("prammm-update-{}", std::process::id()));
            let bundle = root.join("Prammm.app");
            fs::create_dir_all(bundle.join("Contents")).unwrap();
            fs::write(bundle.join("Contents").join("old"), b"").unwrap();
            // Not signed by us.
            assert!(check_signature(&bundle).is_err());

            check_signature(&image).unwrap();
            // Another version than the release said: refused, and the old app stays.
            let wrong = Version([99, 0, 0]);
            assert!(install(&image, wrong, &bundle).unwrap_err().to_string().contains("99.0.0"));
            assert!(bundle.join("Contents").join("old").exists());

            install(&image, version, &bundle).unwrap();
            assert!(!bundle.join("Contents").join("old").exists());
            assert_eq!(app_version(&bundle).unwrap(), version.to_string());
            check_signature(&bundle).unwrap();
            assert!(!root.join(".Prammm-update").exists());

            // One changed file, and it is not ours any more.
            fs::write(bundle.join("Contents").join("Resources").join("LICENSE"), b"x").unwrap();
            assert!(check_signature(&bundle).is_err());
            fs::remove_dir_all(&root).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, assets: &[&str]) -> Release {
        Release {
            tag_name: tag.into(),
            draft: false,
            prerelease: false,
            assets: assets
                .iter()
                .map(|name| Asset {
                    name: name.to_string(),
                    state: "uploaded".into(),
                    size: 1,
                    browser_download_url: String::new(),
                })
                .collect(),
        }
    }

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn versions() {
        assert!(version("v0.1.10") > version("0.1.9"));
        assert!(version("1.0.0") > version("0.9.9"));
        assert_eq!(version("v0.1.4").to_string(), "0.1.4");
        for bad in ["", "v1.2", "1.2.3.4", "0.2.0-beta", "latest"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        Version::current();
    }

    #[test]
    fn finds_the_newest_release_with_an_installer() {
        let found = |releases: &[Release], windows| match search(releases, version("0.1.4"), windows) {
            Search::Found(a) => format!("{} {}", a.version, a.installer.name),
            Search::NotReady(v) => format!("{v} not ready"),
            Search::UpToDate => "up to date".into(),
        };
        let old = release("v0.1.4", &["Prammm-0.1.4.dmg", "Prammm-Setup-0.1.4.exe", "Prammm-Setup-0.1.4.exe.sig"]);
        assert_eq!(found(&[old], true), "up to date");
        assert_eq!(found(&[], true), "up to date");

        // Published, but the build is still running.
        assert_eq!(found(&[release("v0.1.5", &[])], false), "0.1.5 not ready");
        // The Windows installer waits for its signature.
        let unsigned = release("v0.1.5", &["Prammm-Setup-0.1.5.exe", "Prammm-0.1.5.dmg"]);
        assert_eq!(found(std::slice::from_ref(&unsigned), true), "0.1.5 not ready");
        assert_eq!(found(&[unsigned], false), "0.1.5 Prammm-0.1.5.dmg");

        // The newest has no Mac version: take the one before it.
        let releases = [
            release("v0.1.5", &["Prammm-0.1.5.dmg"]),
            release("v0.1.10", &["Prammm-Setup-0.1.10.exe", "Prammm-Setup-0.1.10.exe.sig"]),
        ];
        assert_eq!(found(&releases, false), "0.1.5 Prammm-0.1.5.dmg");
        assert_eq!(found(&releases, true), "0.1.10 Prammm-Setup-0.1.10.exe");

        let mut draft = release("v0.2.0", &["Prammm-0.2.0.dmg"]);
        draft.draft = true;
        let mut beta = release("v0.2.1", &["Prammm-0.2.1.dmg"]);
        beta.prerelease = true;
        assert_eq!(found(&[draft, beta], false), "up to date");

        let mut uploading = release("v0.1.5", &["Prammm-0.1.5.dmg"]);
        uploading.assets[0].state = "starter".into();
        assert_eq!(found(&[uploading], false), "0.1.5 not ready");
    }

    // A throwaway key, and its signature of the text for a file with "installer" in it as 0.1.5,
    // made with the openssl commands in build.yml.
    const TEST_KEY: &str = "-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAnyoeCQ0a4ufPyt7LFbof
MFzVTPZHYabqgobS/mtgRyylEfzIxhLFGNJrAjcltArcN/+c2Y3zqwHn8sieu2ac
Xxb6ybljKu98cv3Y1wsOmm8UlERgHSxRiF4BC7g8E0oMwvNu3qU1ADVRboSwroE1
bGUp05DO9DTj2e14FL2+k2wNgPsU1iXP9Sdo+9uXobVdAOB5ES7OvUcBF2PMYe+N
L2J+QlFB3bcYkvopKrMnYVSW2vmJ8QZehowb0l00f9gVgwWsvrulMCujMo7L5qCh
8cSqBULEAMKAjs4/ELLFNbpHVRl0OJa8qlGsb3aW3s2i2RtljVTMEdG75tAwQuaC
QQIDAQAB
-----END PUBLIC KEY-----";
    const TEST_SIGNATURE: &str = "\
        399d2764a4f288ee85b1861be6d599bc25b4e8c69db1df00360d10281f820174923890413445b27539a5c48b\
        3cecca092853c5bc1ca5e352bbd8d2dc42633d5f99305e26040cff1eb8a1d10a6259c2e122ef09826c999553\
        1ad91fbb668784b77e8ae9081a5597fffe8ec8c69478071b7d9206ee5aec02b8978fddda9f7dc384f376b9e1\
        3c368c9839345b1efc378aef90da4bf76ca533ba5142bc7af66ccfb4b0260988293ba6604c4d5e366023bbb8\
        c92d27831acaf433aea2c07bb8987ceb3ceaa54b8738c188383042906d38f417a842e88db02eb68c0a71f5db\
        72b16680dcb9d536a66b7286b4ee4818d81a2e1ee29519041a2e4ef545e7ea3053e0b1a6";

    #[test]
    fn only_our_signature_of_this_file_and_version_passes() {
        let file = std::env::temp_dir().join(format!("prammm-signed-{}", std::process::id()));
        fs::write(&file, b"installer").unwrap();
        let text = signed_text(version("0.1.5"), &file).unwrap();
        check_signature(&text, TEST_SIGNATURE, &[TEST_KEY]).unwrap();
        check_signature(&text, &format!("{TEST_SIGNATURE}\n"), &[UPDATE_KEYS[0], TEST_KEY]).unwrap();

        // Another key, another version, a changed file, a broken signature.
        assert!(check_signature(&text, TEST_SIGNATURE, UPDATE_KEYS).is_err());
        let other = signed_text(version("0.1.6"), &file).unwrap();
        assert!(check_signature(&other, TEST_SIGNATURE, &[TEST_KEY]).is_err());
        fs::write(&file, b"installes").unwrap();
        let changed = signed_text(version("0.1.5"), &file).unwrap();
        assert!(check_signature(&changed, TEST_SIGNATURE, &[TEST_KEY]).is_err());
        for bad in ["", "00", "0", "zz", "é"] {
            assert!(check_signature(&text, bad, &[TEST_KEY]).is_err(), "{bad}");
        }
        fs::remove_file(&file).unwrap();
    }

    #[test]
    fn waits_longer_after_each_failure() {
        let now = Local::now();
        let state = |attempts, hours| State {
            attempts,
            last: now - chrono::Duration::hours(hours),
            ..State::default()
        };
        assert!(!state(1, 23).may_try_again(now));
        assert!(state(1, 25).may_try_again(now));
        assert!(!state(3, 71).may_try_again(now));
    }
}
