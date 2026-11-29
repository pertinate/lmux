//! Finding newer releases on GitHub and installing them over this one.
//!
//! Downloads come over HTTPS from this project's releases and are checked
//! against the release's `SHA256SUMS`, which catches corruption. They are not
//! signed, so trust rests on who can publish releases.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};

const REPOSITORY: &str = "pertinate/lmux";
const CHECKSUMS: &str = "SHA256SUMS";
/// Far larger than any package; stops a runaway download.
const MAX_DOWNLOAD: u64 = 300 << 20;
const PROGRAMS: [&str; 3] = ["lmux-app.exe", "lmux.exe", "lmuxd.exe"];

/// How this platform's package is named in a release.
const PACKAGE_SUFFIX: Option<&str> = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("-x86_64.AppImage")
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("-macos-arm64.zip")
} else if cfg!(all(windows, target_arch = "x86_64")) {
    Some("-windows-x86_64.zip")
} else {
    None
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    /// Its page, for reading the notes or downloading by hand.
    pub page: String,
    /// `None` when there is nothing built for this platform.
    pub package: Option<Package>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    name: String,
    url: String,
    checksums_url: String,
}

/// The files an update would replace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installation {
    AppImage(PathBuf),
    MacApp(PathBuf),
    Windows(PathBuf),
}

/// The version a release tag names, or `text` itself if it is not a tag.
fn untagged(text: &str) -> &str {
    text.strip_prefix("release-")
        .or_else(|| text.strip_prefix('v'))
        .unwrap_or(text)
}

/// `1.2.3`, bare or as a release tag.
fn parse_version(text: &str) -> Option<[u64; 3]> {
    let mut parts = untagged(text).split('.');
    let mut next = || parts.next()?.parse().ok();
    let version = [next()?, next()?, next()?];
    parts.next().is_none().then_some(version)
}

fn is_newer(candidate: &str, current: &str) -> bool {
    matches!(
        (parse_version(candidate), parse_version(current)),
        (Some(a), Some(b)) if a > b
    )
}

/// Reads GitHub's description of a release.
fn parse_release(json: &str, suffix: Option<&str>) -> Result<Release> {
    let value: serde_json::Value = serde_json::from_str(json)?;
    let tag = value["tag_name"].as_str().context("release has no tag")?;
    if parse_version(tag).is_none() {
        bail!("unrecognised release version {tag:?}");
    }
    // Only ever download from this project's releases.
    let prefix = format!("https://github.com/{REPOSITORY}/releases/download/");
    let assets: Vec<(&str, &str)> = value["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| Some((a["name"].as_str()?, a["browser_download_url"].as_str()?)))
        .filter(|(_, url)| url.starts_with(&prefix))
        .collect();
    let package = suffix.and_then(|suffix| {
        let (name, url) = assets.iter().find(|(name, _)| name.ends_with(suffix))?;
        let (_, checksums_url) = assets.iter().find(|(name, _)| *name == CHECKSUMS)?;
        Some(Package {
            name: name.to_string(),
            url: url.to_string(),
            checksums_url: checksums_url.to_string(),
        })
    });
    Ok(Release {
        version: untagged(tag).to_string(),
        page: format!("https://github.com/{REPOSITORY}/releases/tag/{tag}"),
        package,
    })
}

fn fetch(url: &str) -> Result<Vec<u8>, ureq::Error> {
    ureq::get(url)
        .header("User-Agent", "lmux")
        .call()?
        .body_mut()
        .with_config()
        .limit(MAX_DOWNLOAD)
        .read_to_vec()
}

/// The latest published release, if it is newer than `current`.
pub fn check(current: &str) -> Result<Option<Release>> {
    let url = format!("https://api.github.com/repos/{REPOSITORY}/releases/latest");
    let body = match fetch(&url) {
        Ok(body) => body,
        // Nothing has been published yet.
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        Err(err) => return Err(err).context("asking GitHub for the latest release"),
    };
    let release = parse_release(std::str::from_utf8(&body)?, PACKAGE_SUFFIX)?;
    Ok(is_newer(&release.version, current).then_some(release))
}

/// How this copy was installed, if it is a kind that can replace itself.
pub fn installation() -> Option<Installation> {
    let exe = std::env::current_exe().ok()?;
    if cfg!(target_os = "linux") {
        // Both are set by the AppImage runtime; the directory check rules out
        // having merely inherited them from some other AppImage.
        let image = PathBuf::from(std::env::var_os("APPIMAGE")?);
        let mounted = PathBuf::from(std::env::var_os("APPDIR")?);
        (exe.starts_with(mounted) && image.is_file()).then_some(Installation::AppImage(image))
    } else if cfg!(target_os = "macos") {
        mac_bundle(&exe).map(Installation::MacApp)
    } else {
        let dir = exe.parent()?;
        PROGRAMS
            .iter()
            .all(|name| dir.join(name).is_file())
            .then(|| Installation::Windows(dir.into()))
    }
}

/// The `.app` directory containing `exe`.
fn mac_bundle(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    (macos.ends_with("MacOS") && contents.ends_with("Contents") && app.extension()? == "app")
        .then(|| app.into())
}

/// The hash listed for `name` in `sha256sum` output.
fn checksum_for<'a>(listing: &'a str, name: &str) -> Option<&'a str> {
    listing.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        (file.trim_start().trim_start_matches('*') == name).then_some(hash)
    })
}

fn verify(data: &[u8], listing: &str, name: &str) -> Result<()> {
    let expected = checksum_for(listing, name)
        .ok_or_else(|| anyhow!("the release lists no checksum for {name}"))?;
    let actual: String = Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if !actual.eq_ignore_ascii_case(expected) {
        bail!("{name} does not match its checksum");
    }
    Ok(())
}

/// Downloads a release and puts it in place of this installation. Running
/// programs, including the daemon, are unaffected.
pub fn apply(package: &Package, installation: &Installation) -> Result<()> {
    let listing = fetch(&package.checksums_url).context("downloading the checksums")?;
    let data = fetch(&package.url).context("downloading the update")?;
    verify(&data, std::str::from_utf8(&listing)?, &package.name)?;
    install(&data, installation)
}

fn install(data: &[u8], installation: &Installation) -> Result<()> {
    match installation {
        Installation::AppImage(image) => replace_executable(image, data),
        Installation::MacApp(app) => {
            let parent = app.parent().context("the app has no parent directory")?;
            let stage = Stage::new(parent)?;
            let unpacked = stage.unpack(data, "/usr/bin/ditto", &["-x", "-k"])?;
            let new = unpacked.join("lmux.app");
            if !new.join("Contents/MacOS/lmux-app").is_file() {
                bail!("the download is not an lmux app");
            }
            let old = stage.0.join("old.app");
            std::fs::rename(app, &old).context("moving the current app aside")?;
            if let Err(err) = std::fs::rename(&new, app) {
                // Put things back as they were.
                std::fs::rename(&old, app).context("restoring the current app")?;
                return Err(err).context("moving the new app into place");
            }
            Ok(())
        }
        Installation::Windows(dir) => {
            let stage = Stage::new(dir)?;
            let tar = std::env::var_os("SystemRoot")
                .map(|root| PathBuf::from(root).join("System32/tar.exe"))
                .context("SystemRoot is not set")?;
            let unpacked = stage.unpack(data, tar, &["-xf"])?;
            replace_programs(&unpacked, dir, &PROGRAMS)
        }
    }
}

/// Swaps in a new executable atomically; a running copy keeps the old file.
fn replace_executable(path: &Path, data: &[u8]) -> Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".update");
    let temporary = PathBuf::from(temporary);
    let write = || -> std::io::Result<()> {
        std::fs::write(&temporary, data)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&temporary, path)
    };
    write()
        .inspect_err(|_| drop(std::fs::remove_file(&temporary)))
        .with_context(|| format!("replacing {}", path.display()))
}

/// Replaces programs that may be running. Windows allows renaming those, though
/// not overwriting or deleting them, so old copies are left for [`clean_up`].
fn replace_programs(from: &Path, into: &Path, names: &[&str]) -> Result<()> {
    if let Some(missing) = names.iter().find(|n| !from.join(n).is_file()) {
        bail!("the download lacks {missing}");
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let aside = |name: &str| into.join(format!("{name}.old-{stamp}"));
    let mut done = Vec::new();
    for &name in names {
        let target = into.join(name);
        let result = std::fs::rename(&target, aside(name)).and_then(|()| {
            std::fs::rename(from.join(name), &target)
                .inspect_err(|_| drop(std::fs::rename(aside(name), &target)))
        });
        if let Err(err) = result {
            // A mixture of versions would be worse than the old one.
            for name in done {
                std::fs::rename(aside(name), into.join(name))
                    .context("restoring the previous version")?;
            }
            return Err(err).with_context(|| format!("replacing {name}"));
        }
        done.push(name);
    }
    Ok(())
}

/// Deletes programs left behind by earlier updates, where no longer in use.
pub fn clean_up() {
    let Some(Installation::Windows(dir)) = installation() else {
        return;
    };
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().contains(".exe.old-") {
            // Fails while an old daemon still runs; a later start retries.
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// A scratch directory beside the installation, so files can be renamed into
/// place, removed when dropped.
struct Stage(PathBuf);

impl Stage {
    fn new(parent: &Path) -> Result<Self> {
        let dir = parent.join(format!(".lmux-update-{}", std::process::id()));
        std::fs::create_dir(&dir)
            .with_context(|| format!("cannot write to {}", parent.display()))?;
        Ok(Self(dir))
    }

    /// Writes the archive and extracts it with a system tool.
    fn unpack(&self, data: &[u8], tool: impl AsRef<Path>, args: &[&str]) -> Result<PathBuf> {
        let archive = self.0.join("package.zip");
        let out = self.0.join("unpacked");
        std::fs::write(&archive, data)?;
        std::fs::create_dir(&out)?;
        let mut command = Command::new(tool.as_ref());
        command.args(args).arg(&archive);
        // ditto takes the destination directly, tar after `-C`.
        if cfg!(windows) {
            command.arg("-C");
        }
        let status = command
            .arg(&out)
            .status()
            .context("extracting the update")?;
        if !status.success() {
            bail!("extracting the update failed: {status}");
        }
        Ok(out)
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        // On Windows the replaced programs have already moved elsewhere.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Starts the newly installed app.
pub fn relaunch(installation: &Installation) -> Result<()> {
    let mut command = match installation {
        Installation::AppImage(image) => Command::new(image),
        Installation::MacApp(app) => {
            let mut open = Command::new("/usr/bin/open");
            open.arg("-n").arg(app);
            open
        }
        Installation::Windows(dir) => Command::new(dir.join(PROGRAMS[0])),
    };
    // These describe the old AppImage's mount.
    for name in ["APPDIR", "APPIMAGE", "ARGV0", "OWD"] {
        command.env_remove(name);
    }
    command.spawn().context("starting the new version")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lmux-update-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn compares_versions_numerically() {
        assert!(is_newer("v0.1.10", "0.1.9"));
        assert!(is_newer("release-0.1.3", "0.1.2"));
        assert!(is_newer("0.2.0", "0.1.99"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.1.1"));
        assert!(!is_newer("nightly", "0.1.0"));
        assert!(!is_newer("0.2", "0.1.0"));
    }

    #[test]
    fn picks_this_platforms_package_from_our_own_releases() {
        let base = "https://github.com/pertinate/lmux/releases/download/release-0.1.7";
        let json = format!(
            r#"{{"tag_name":"release-0.1.7","assets":[
                {{"name":"evil-x86_64.AppImage","browser_download_url":"https://example.com/x"}},
                {{"name":"lmux-0.1.7-x86_64.AppImage","browser_download_url":"{base}/a"}},
                {{"name":"SHA256SUMS","browser_download_url":"{base}/s"}}]}}"#
        );
        let release = parse_release(&json, Some("-x86_64.AppImage")).unwrap();
        assert_eq!(release.version, "0.1.7");
        let package = release.package.unwrap();
        assert_eq!(package.name, "lmux-0.1.7-x86_64.AppImage");
        assert_eq!(package.url, format!("{base}/a"));
        let other = parse_release(&json, Some("-macos-arm64.zip")).unwrap();
        assert_eq!(other.package, None);
        // Without checksums nothing is offered for installation.
        let unchecked = json.replace("SHA256SUMS", "NOTES");
        let release = parse_release(&unchecked, Some("-x86_64.AppImage")).unwrap();
        assert_eq!(release.package, None);
    }

    #[test]
    fn rejects_downloads_that_do_not_match() {
        // sha256 of "hello"
        let listing = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824  a.zip\n";
        assert!(verify(b"hello", listing, "a.zip").is_ok());
        assert!(verify(b"tampered", listing, "a.zip").is_err());
        assert!(verify(b"hello", listing, "b.zip").is_err());
    }

    #[test]
    fn replaces_an_appimage() {
        let dir = scratch("image");
        let image = dir.join("lmux.AppImage");
        std::fs::write(&image, "old").unwrap();
        install(b"new", &Installation::AppImage(image.clone())).unwrap();
        assert_eq!(std::fs::read(&image).unwrap(), b"new");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&image).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replaces_programs_all_or_nothing() {
        let dir = scratch("programs");
        let (from, into) = (dir.join("new"), dir.join("installed"));
        for (root, text) in [(&from, "new"), (&into, "old")] {
            std::fs::create_dir_all(root).unwrap();
            std::fs::write(root.join("a"), text).unwrap();
            std::fs::write(root.join("b"), text).unwrap();
        }
        // The second program cannot be replaced: it is not installed.
        std::fs::remove_file(into.join("b")).unwrap();
        assert!(replace_programs(&from, &into, &["a", "b"]).is_err());
        assert_eq!(std::fs::read(into.join("a")).unwrap(), b"old");

        std::fs::write(into.join("b"), "old").unwrap();
        std::fs::write(from.join("a"), "new").unwrap();
        replace_programs(&from, &into, &["a", "b"]).unwrap();
        assert_eq!(std::fs::read(into.join("a")).unwrap(), b"new");
        assert_eq!(std::fs::read(into.join("b")).unwrap(), b"new");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recognises_mac_bundles() {
        let exe = Path::new("/Applications/lmux.app/Contents/MacOS/lmux-app");
        assert_eq!(mac_bundle(exe), Some("/Applications/lmux.app".into()));
        assert_eq!(mac_bundle(Path::new("/usr/local/bin/lmux-app")), None);
    }

    /// Talks to GitHub, so it only runs when asked for.
    #[test]
    #[ignore = "needs the network"]
    fn reaches_github() {
        check("0.0.0").unwrap();
    }
}
