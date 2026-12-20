//! The terminal updater trusts one repository's immutable official releases, never a branch or
//! a provider-supplied URL. Checking is read-only; a separate version-specific command stages.
use reqwest::{Client, Url};
use semver::Version;
use serde::Deserialize;
use std::io::Write;
use std::time::Duration;

#[cfg(any(windows, test))]
mod package;
#[cfg(windows)]
mod windows;

const API: &str = "https://api.github.com/repos/augult/Sage/releases/latest";
const DOWNLOADS: &str = "https://github.com/augult/Sage/releases";
const MAX_METADATA: u64 = 512 * 1024;

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    #[serde(default)]
    immutable: bool,
    author: Author,
    #[cfg(any(windows, test))]
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct Author {
    login: String,
}

#[cfg(any(windows, test))]
#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    state: String,
    size: u64,
    browser_download_url: String,
    digest: Option<String>,
}

fn stable(s: &str) -> Result<Version, String> {
    let v = Version::parse(s).map_err(|_| "not a stable release version".to_string())?;
    if v.pre.is_empty() && v.build.is_empty() && v.to_string() == s {
        Ok(v)
    } else {
        Err("not a stable release version".into())
    }
}

impl Release {
    fn version(&self) -> Result<Version, String> {
        if self.draft
            || self.prerelease
            || !self.immutable
            || self.author.login != "github-actions[bot]"
        {
            return Err("the latest release is not an immutable Sage Actions release".into());
        }
        let version = self
            .tag_name
            .strip_prefix('v')
            .ok_or("invalid release tag")?;
        stable(version)
    }
}

async fn get(url: Url, limit: u64, mut output: impl Write, cdn: bool) -> Result<u64, String> {
    let client = Client::builder()
        .user_agent(concat!("Sage/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(60))
        .connect_timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "could not initialize HTTPS")?;
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|_| "could not reach GitHub")?;
    if response.status().is_redirection() && cdn {
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|text| Url::parse(text).ok())
            .filter(trusted_cdn)
            .ok_or("GitHub redirected the asset outside its allowed release CDN")?;
        response = client
            .get(location)
            .send()
            .await
            .map_err(|_| "could not download GitHub asset")?;
    }
    if !response.status().is_success() {
        return Err(format!(
            "GitHub returned HTTP {}",
            response.status().as_u16()
        ));
    }
    if response.content_length().is_some_and(|size| size > limit) {
        return Err("GitHub response exceeds the download size limit".into());
    }
    let mut size = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "GitHub download was interrupted")?
    {
        size += chunk.len() as u64;
        if size > limit {
            return Err("GitHub response exceeds the download size limit".into());
        }
        output
            .write_all(&chunk)
            .map_err(|e| format!("could not save download: {e}"))?;
    }
    Ok(size)
}

fn trusted_cdn(url: &Url) -> bool {
    url.scheme() == "https"
        && matches!(
            url.host_str(),
            Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
        )
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && (url.path().starts_with("/github-production-release-asset/")
            || url
                .path()
                .starts_with("/github-production-release-asset-2e65be/"))
}

async fn latest() -> Result<Release, String> {
    let mut bytes = Vec::new();
    get(
        Url::parse(API).expect("fixed official release API"),
        MAX_METADATA,
        &mut bytes,
        false,
    )
    .await?;
    serde_json::from_slice(&bytes).map_err(|_| "GitHub returned invalid release data".into())
}

#[derive(Debug, PartialEq, Eq)]
enum Command<'a> {
    Check,
    Install(&'a str),
    Cancel,
}

fn command(arg: &str) -> Result<Command<'_>, String> {
    let mut words = arg.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (None, None, None) => Ok(Command::Check),
        (Some("install"), Some(tag), None) => Ok(Command::Install(tag)),
        (Some("cancel"), None, None) => Ok(Command::Cancel),
        _ => Err("Use /update, /update install v<version>, or /update cancel.".into()),
    }
}

#[cfg(any(windows, test))]
fn approved_tag(preview: Option<&str>, typed: &str) -> Result<(), String> {
    if preview == Some(typed) {
        Ok(())
    } else {
        Err("Use /update first, then type the exact install command it shows.".into())
    }
}

#[derive(Default)]
pub(super) struct Updater {
    #[cfg(windows)]
    reviewed: Option<(package::Candidate, std::path::PathBuf)>,
    #[cfg(windows)]
    staged: Option<windows::Staged>,
}

impl Updater {
    pub fn run(&mut self, arg: &str) -> Result<String, String> {
        match command(arg)? {
            Command::Check => self.check(),
            Command::Install(tag) => self.stage(tag),
            Command::Cancel => Ok(self.cancel()),
        }
    }

    fn check(&mut self) -> Result<String, String> {
        #[cfg(windows)]
        {
            if let Some(staged) = &self.staged {
                return Ok(format!(
                    "{} is staged. Quit Sage normally to apply it, or use /update cancel.",
                    staged.tag()
                ));
            }
            self.reviewed = None;
        }
        let this = stable(env!("CARGO_PKG_VERSION"))?;
        let release =
            tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(latest()))?;
        let next = release.version()?;
        if next <= this {
            return Ok(format!(
                "Sage {this}. Latest official release: {next}. No update available."
            ));
        }
        let manual = format!(
            "Sage {this} → {next}. Install from {DOWNLOADS}/tag/v{next} using your usual method. Nothing changed."
        );
        #[cfg(windows)]
        if let Ok(target) = windows::portable_current_exe() {
            let update = package::Candidate::from_release(release, this.clone())?;
            let tag = update.tag.clone();
            self.reviewed = Some((update, target));
            return Ok(format!(
                "Portable Sage {this} → {tag}. Type /update install {tag} to stage the official build for next launch. GitHub checksums are verified; the binary is not code-signed. Keeps a rollback copy and your settings."
            ));
        }
        Ok(manual)
    }

    fn stage(&mut self, tag: &str) -> Result<String, String> {
        #[cfg(windows)]
        {
            if self.staged.is_some() {
                return Err(
                    "An update is already staged. To discard it, use /update cancel.".into(),
                );
            }
            approved_tag(self.reviewed.as_ref().map(|(r, _)| r.tag.as_str()), tag)?;
            let (candidate, target) = self.reviewed.take().expect("reviewed tag");
            let staged = tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(windows::stage(&candidate, &target))
            })?;
            let label = format!(
                "{tag} verified and staged. Quit Sage normally to apply it, then reopen. /update cancel discards it."
            );
            self.staged = Some(staged);
            Ok(label)
        }
        #[cfg(not(windows))]
        {
            let _ = tag;
            Err(format!(
                "Automatic updates are for recognized Windows portable installs. Official downloads: {DOWNLOADS}."
            ))
        }
    }

    fn cancel(&mut self) -> String {
        #[cfg(windows)]
        {
            self.reviewed = None;
            self.staged = None;
        }
        "Update cancelled. The installed binary was not changed.".into()
    }

    pub fn on_normal_exit(&mut self) -> Result<Option<String>, String> {
        #[cfg(windows)]
        if let Some(staged) = self.staged.take() {
            return staged.launch().map(Some);
        }
        Ok(None)
    }
}

#[cfg(windows)]
pub(super) fn helper(pid: &str, plan_hash: &str) -> Result<(), String> {
    windows::helper(pid, plan_hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_confirmation_is_explicit() {
        assert_eq!(command("").unwrap(), Command::Check);
        assert_eq!(
            command("install v0.4.10").unwrap(),
            Command::Install("v0.4.10")
        );
        assert_eq!(command("cancel").unwrap(), Command::Cancel);
        assert!(command("install").is_err());
        assert!(command("yes").is_err());
        assert!(approved_tag(None, "v0.4.10").is_err());
        assert!(approved_tag(Some("v0.4.10"), "v0.4.9").is_err());
        assert!(approved_tag(Some("v0.4.10"), "v0.4.10").is_ok());
    }

    #[test]
    fn stable_versions_compare_numerically_without_accepting_prereleases() {
        assert!(stable("0.4.10").unwrap() > stable("0.4.9").unwrap());
        for v in [
            "0.4",
            "0.4.07",
            "0.4.7-dev",
            "0.4.7+other",
            "0.4.7/../nightly",
        ] {
            assert!(stable(v).is_err(), "{v}");
        }
    }

    #[test]
    fn redirect_trust_is_narrow() {
        assert!(trusted_cdn(&Url::parse("https://release-assets.githubusercontent.com/github-production-release-asset/1453083529/file?signed=1").unwrap()));
        for url in [
            "http://release-assets.githubusercontent.com/github-production-release-asset/1",
            "https://release-assets.githubusercontent.com.example/github-production-release-asset/1",
            "https://release-assets.githubusercontent.com:8443/github-production-release-asset/1",
            "https://attacker@release-assets.githubusercontent.com/github-production-release-asset/1",
            "https://objects.githubusercontent.com/not-a-release/file",
        ] {
            assert!(!trusted_cdn(&Url::parse(url).unwrap()), "{url}");
        }
    }
}
