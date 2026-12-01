//! Finding and installing new versions.
//!
//! The latest release comes from GitHub. How it is installed depends on how
//! the app was installed ([`crate::platform::InstallKind`]): the Flatpak goes
//! through Flatpak's update portal (the UI's job), the Windows installer and
//! zip are downloaded, checked against the release's `.sha256` files (which
//! catches a damaged or incomplete download) and run ([`download`],
//! [`portable`]), the next start says whether that worked ([`pending`]), and
//! a package manager's update command is shown for packages ([`terminal`]).

pub mod download;
pub mod pending;
pub mod portable;
pub mod terminal;

use serde::Deserialize;

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// The release asset of the Windows installer.
pub const INSTALLER_ASSET: &str = "DrukhalManager-setup-x64.exe";
/// The release asset of the portable Windows bundle.
pub const PORTABLE_ASSET: &str = "DrukhalManager-windows-x64.zip";
/// The project's README, which explains building from source.
pub const BUILD_URL: &str = "https://github.com/Dukko/DrukhalManager#building";
pub const RELEASES_URL: &str = "https://github.com/Dukko/DrukhalManager/releases";
const LATEST_API: &str = "https://api.github.com/repos/Dukko/DrukhalManager/releases/latest";
/// Recent releases, prereleases included, newest first.
const RELEASES_API: &str = "https://api.github.com/repos/Dukko/DrukhalManager/releases?per_page=20";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Without the leading `v`, e.g. `0.1.2`.
    pub version: String,
    /// Markdown, as written on GitHub.
    pub notes: String,
    pub url: String,
    /// A test version, e.g. `0.4.0-beta.1`. The Flatpak repository only
    /// carries stable releases, so these are installed from their bundle.
    pub prerelease: bool,
    pub assets: Vec<Asset>,
}

impl Release {
    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name == name)
    }
}

/// A file attached to a release.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Asset {
    pub name: String,
    #[serde(rename = "browser_download_url")]
    pub url: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Deserialize)]
struct GithubRelease {
    #[serde(default)]
    assets: Vec<Asset>,
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
}

impl From<GithubRelease> for Release {
    fn from(r: GithubRelease) -> Self {
        let version = r.tag_name.trim_start_matches('v').to_owned();
        Release {
            prerelease: r.prerelease || version.contains('-'),
            version,
            notes: r.body.unwrap_or_default().trim().to_owned(),
            url: r.html_url,
            assets: r.assets,
        }
    }
}

/// The latest published release, or with `prereleases` the latest of any
/// kind. Blocks; call off the main thread.
pub fn latest(prereleases: bool) -> Result<Release, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(20)))
        .build()
        .into();
    let mut response = agent
        .get(if prereleases { RELEASES_API } else { LATEST_API })
        .header("accept", "application/vnd.github+json")
        .header("user-agent", &format!("DrukhalManager/{CURRENT}"))
        .call()
        .map_err(|e| tf!("Could not reach GitHub: {error}", error = e))?;
    let unexpected = |e: ureq::Error| tf!("Unexpected reply from GitHub: {error}", error = e);
    if !prereleases {
        return Ok(response.body_mut().read_json::<GithubRelease>().map_err(unexpected)?.into());
    }
    let releases: Vec<GithubRelease> = response.body_mut().read_json().map_err(unexpected)?;
    newest(releases.into_iter().filter(|r| !r.draft).map(Release::from)).ok_or_else(|| t!("No releases are published yet"))
}

/// The release with the highest version.
fn newest(releases: impl Iterator<Item = Release>) -> Option<Release> {
    releases.reduce(|best, r| if is_newer(&r.version, &best.version) { r } else { best })
}

/// Whether `candidate` is a later version than `current`, comparing the
/// dot-separated numbers (`0.10.0` > `0.9.3`). A prerelease such as
/// `0.4.0-beta.2` comes before its release and after `0.4.0-beta.1`, as in
/// semantic versioning. Anything unparsable is not newer.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    fn numbers(v: &str) -> Option<Vec<u64>> {
        v.split('.').map(|p| p.parse().ok()).collect()
    }
    /// Its numbers, and its prerelease part if any.
    fn parse(v: &str) -> Option<(Vec<u64>, Option<&str>)> {
        let v = v.trim_start_matches('v');
        let (core, pre) = match v.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (v, None),
        };
        Some((numbers(core)?, pre))
    }
    /// Numeric parts compare as numbers, and sort before words.
    fn pre_key(pre: &str) -> Vec<(u8, u64, &str)> {
        pre.split('.').map(|p| p.parse().map_or((1, 0, p), |n| (0, n, ""))).collect()
    }
    let (Some((a, a_pre)), Some((b, b_pre))) = (parse(candidate), parse(current)) else {
        return false;
    };
    let len = a.len().max(b.len());
    let pad = |v: Vec<u64>| v.into_iter().chain(std::iter::repeat(0)).take(len).collect::<Vec<_>>();
    match pad(a).cmp(&pad(b)) {
        std::cmp::Ordering::Equal => match (a_pre, b_pre) {
            (None, Some(_)) => true,
            (Some(x), Some(y)) => pre_key(x) > pre_key(y),
            _ => false,
        },
        order => order == std::cmp::Ordering::Greater,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("0.1.2", "0.1.1"));
        assert!(is_newer("v0.10.0", "0.9.3"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("0.1.1", "0.1.1"));
        assert!(!is_newer("0.1.1.0", "0.1.1"));
        assert!(!is_newer("0.1.0", "0.1.1"));
        assert!(!is_newer("nightly", "0.1.1"));
        assert!(is_newer("0.4.0-beta.1", "0.3.10"));
        assert!(is_newer("0.4.0", "0.4.0-beta.1"), "the release follows its betas");
        assert!(!is_newer("0.4.0-beta.1", "0.4.0"));
        assert!(is_newer("0.4.0-beta.2", "0.4.0-beta.1"));
        assert!(is_newer("0.4.0-beta.10", "0.4.0-beta.9"));
        assert!(is_newer("0.4.0-rc.1", "0.4.0-beta.3"));
        assert!(!is_newer("0.4.0-beta.1", "0.4.0-beta.1"));
    }

    #[test]
    fn reads_the_assets_of_a_github_release() {
        let json = r#"{"tag_name":"v3.1.0","html_url":"https://github.com/Dukko/DrukhalManager/releases/tag/v3.1.0","body":null,
            "assets":[{"name":"DrukhalManager-setup-x64.exe","browser_download_url":"https://github.com/Dukko/DrukhalManager/releases/download/v3.1.0/DrukhalManager-setup-x64.exe","size":1234,"id":7}]}"#;
        let release: Release = serde_json::from_str::<GithubRelease>(json).unwrap().into();
        assert_eq!(release.version, "3.1.0");
        let asset = release.asset(INSTALLER_ASSET).unwrap();
        assert_eq!(
            (asset.size, asset.url.as_str()),
            (
                1234,
                "https://github.com/Dukko/DrukhalManager/releases/download/v3.1.0/DrukhalManager-setup-x64.exe"
            )
        );
        assert!(release.asset(PORTABLE_ASSET).is_none());
    }

    #[test]
    fn picks_the_newest_release() {
        let r = |v: &str| Release {
            version: v.into(),
            notes: String::new(),
            url: String::new(),
            prerelease: v.contains('-'),
            assets: Vec::new(),
        };
        assert_eq!(
            newest(["0.4.0-beta.1", "0.3.10", "0.4.0-beta.2", "0.3.9"].map(r).into_iter()).unwrap().version,
            "0.4.0-beta.2"
        );
        assert_eq!(newest(["0.4.0-beta.2", "0.4.0"].map(r).into_iter()).unwrap().version, "0.4.0");
        assert!(newest(std::iter::empty()).is_none());
    }
}
