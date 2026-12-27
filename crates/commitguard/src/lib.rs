pub mod audit;
pub mod auth;
pub mod bulk;
mod checks;
pub mod cli;
pub mod core;
pub mod fix;
pub mod gitlab;
pub mod hooks;
pub mod install;
mod managed;
pub mod policy;
pub mod provenance;
pub mod provider;
pub mod rules;
pub mod util;
pub mod wrapper;
pub use commitlint_rust;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
pub type Result<T> = std::result::Result<T, String>;
pub(crate) const CLI: &str = if cfg!(windows) {
    "commitguard.exe"
} else {
    "commitguard"
};
pub(crate) const LEGACY_CLI: &str = if cfg!(windows) {
    "gh-commit-guard.exe"
} else {
    "gh-commit-guard"
};
/// Per-user directory holding the guard and its setup backups.
pub(crate) fn data_dir(home: &Path) -> PathBuf {
    home.join(".local/share/commitguard")
}
pub(crate) fn guard_root(home: &Path) -> PathBuf {
    data_dir(home).join("guard")
}
/// Guard location used up to v0.5.0; read for upgrades, never written.
pub(crate) fn legacy_guard_root(home: &Path) -> PathBuf {
    home.join(".local/share/gh-commit-identity/guard")
}
/// Whether `root` has a guard configuration entry. Only a confirmed absence is
/// `false`: a dangling symlink or directory counts as present, so reading it
/// fails, and any other metadata error is reported.
pub(crate) fn has_config(root: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(root.join("config.json")) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err("cannot inspect guard configuration".into()),
    }
}
/// The root holding the installed configuration, shared by setup and `fix`. The
/// legacy location applies only while the current one is confirmed absent.
pub(crate) fn installed_guard_root(home: &Path) -> Result<Option<PathBuf>> {
    for root in [guard_root(home), legacy_guard_root(home)] {
        if has_config(&root)? {
            return Ok(Some(root));
        }
    }
    Ok(None)
}
/// The only guard configuration layout this version reads and writes.
pub(crate) const SCHEMA_VERSION: u32 = 1;
fn schema_version() -> u32 {
    SCHEMA_VERSION
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "schema_version")]
    pub schema_version: u32,
    pub git: PathBuf,
    pub gh: PathBuf,
    pub root: PathBuf,
    #[serde(default)]
    pub previous_hooks: Option<PathBuf>,
    #[serde(default)]
    pub repo_hooks: BTreeMap<String, String>,
    #[serde(default)]
    pub verify_programs: BTreeMap<String, String>,
}
impl Config {
    pub fn hooks(&self) -> PathBuf {
        self.root.join("hooks")
    }
    pub fn cli(&self) -> PathBuf {
        self.root.join("bin").join(CLI)
    }
    /// The compatibility alias installed beside the canonical executable.
    pub fn legacy_cli(&self) -> PathBuf {
        self.root.join("bin").join(LEGACY_CLI)
    }
    pub fn read(path: &Path) -> Result<Self> {
        let bytes =
            std::fs::read(path).map_err(|_| "cannot read guard configuration".to_string())?;
        let cfg: Self = serde_json::from_slice(&bytes)
            .map_err(|_| "invalid guard configuration".to_string())?;
        if cfg.schema_version != SCHEMA_VERSION {
            return Err("unsupported guard configuration version".into());
        }
        if !cfg.git.is_absolute() || !cfg.gh.is_absolute() || !cfg.root.is_absolute() {
            return Err("guard configuration paths must be absolute".into());
        }
        Ok(cfg)
    }
    /// Refuses a configuration found in `directory` that describes another root.
    pub(crate) fn require_root(&self, directory: &Path) -> Result<()> {
        let resolve = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.into());
        if resolve(&self.root) != resolve(directory) {
            return Err("installed fix configuration root mismatch".into());
        }
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub login: String,
    pub email: String,
}
