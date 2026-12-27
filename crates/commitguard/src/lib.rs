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
/// Branches that refuse direct pushes unless the configuration or a scope says otherwise.
pub fn default_protected_branches() -> Vec<String> {
    vec!["master".into(), "main".into(), "develop".into()]
}
/// Entries are short branch names or globs (`*`, `?`); reject refs/ paths and characters unsafe in a Git ref.
/// Errors name the entry by its index only, so a misplaced secret is never echoed.
pub fn validate_protected_branches(branches: &[String]) -> Result<()> {
    for (index, branch) in branches.iter().enumerate() {
        let reason = if branch.is_empty() {
            "must not be empty"
        } else if branch
            .chars()
            .any(|c| c.is_whitespace() || c.is_ascii_control())
        {
            "must not contain whitespace or control characters"
        } else if branch.starts_with("refs/") {
            "must be a short branch name without refs/"
        } else if branch.starts_with('/') || branch.ends_with('/') {
            "must not start or end with '/'"
        } else if branch.contains("//") {
            "must not contain '//'"
        } else if branch.contains("..") || branch.contains("@{") {
            "must not contain '..' or '@{'"
        } else if branch.contains(['\\', '~', '^', ':', '[', ']']) {
            "must not contain a backslash or any of '~', '^', ':', '[', ']'"
        } else if branch.ends_with('.') {
            "must not end with '.'"
        } else if branch
            .split('/')
            .any(|part| part.starts_with('.') || part.ends_with(".lock"))
        {
            "must not have a path component starting with '.' or ending with '.lock'"
        } else {
            continue;
        };
        return Err(format!("invalid protected_branches[{index}]: {reason}"));
    }
    Ok(())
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
    /// Short branch names or globs that refuse direct pushes and deletions; `[]` disables the guard.
    #[serde(default = "default_protected_branches")]
    pub protected_branches: Vec<String>,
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
        validate_protected_branches(&cfg.protected_branches)?;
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
#[cfg(test)]
mod tests {
    use super::*;
    fn config(protected: Option<&str>) -> String {
        let extra = protected
            .map(|value| format!(r#","protected_branches":{value}"#))
            .unwrap_or_default();
        format!(r#"{{"git":"/bin/git","gh":"/bin/gh","root":"/guard"{extra}}}"#)
    }
    #[test]
    fn protected_branches_default_only_when_absent() {
        let parse =
            |value| serde_json::from_str::<Config>(&config(value)).map(|c| c.protected_branches);
        assert_eq!(parse(None).unwrap(), ["master", "main", "develop"]);
        assert!(parse(Some("[]")).unwrap().is_empty());
        assert_eq!(parse(Some(r#"["trunk"]"#)).unwrap(), ["trunk"]);
        assert!(parse(Some("null")).is_err());
        assert!(parse(Some(r#""main""#)).is_err());
    }
    #[test]
    fn protected_branch_entries_are_validated() {
        assert!(validate_protected_branches(&default_protected_branches()).is_ok());
        assert!(validate_protected_branches(&[]).is_ok());
        for good in [
            "trunk",
            "release/*",
            "release/**",
            "v?.x",
            "feat/refs/x",
            "**/main",
            "*",
            "v1.2",
            "a.b/c",
            "x.locked",
            "me@work",
            "開発",
        ] {
            assert!(
                validate_protected_branches(&[good.into()]).is_ok(),
                "{good}"
            );
        }
        for bad in [
            "",
            " ",
            " main",
            "main ",
            "ma in",
            "main\n",
            "ma\tin",
            "ma\u{3000}in",
            "ma\u{0}in",
            "ma\u{7f}in",
            "refs/heads/main",
            "refs/",
            "/main",
            "main/",
            "/",
            "a//b",
            "a..b",
            "a\\b",
            "a@{b",
            "a~1",
            "a^",
            "a:b",
            "a[b",
            "a]b",
            "[ab]",
            "main.",
            ".main",
            "a/.b",
            "main.lock",
            "a.lock/b",
            "*.lock",
        ] {
            // A bad entry is found even behind a valid one.
            let error = validate_protected_branches(&["main".into(), bad.into()]).unwrap_err();
            assert!(
                error.starts_with("invalid protected_branches[1]: must "),
                "{bad:?}: {error}"
            );
        }
    }
    #[test]
    fn protected_branch_errors_do_not_echo_the_entry() {
        for bad in [
            "s3cret value",
            "refs/s3cret",
            "/s3cret",
            "s3cret//x",
            "s3cret..x",
            "https://s3cret",
            "s3cret:x",
            "s3cret.",
            "s3cret.lock",
        ] {
            let error = validate_protected_branches(&[bad.into()]).unwrap_err();
            assert!(error.starts_with("invalid protected_branches[0]: "));
            assert!(!error.contains("s3cret"), "{error}");
        }
    }
    #[test]
    fn config_read_rejects_invalid_protected_branches() {
        let path = std::env::temp_dir().join(format!(
            "commitguard protected config {}.json",
            std::process::id()
        ));
        std::fs::write(&path, config(Some(r#"["refs/heads/main"]"#))).unwrap();
        let invalid = Config::read(&path);
        std::fs::write(&path, config(None)).unwrap();
        let valid = Config::read(&path);
        std::fs::remove_file(&path).unwrap();
        assert!(invalid.unwrap_err().contains("protected_branches"));
        assert_eq!(
            valid.unwrap().protected_branches,
            default_protected_branches()
        );
    }
}
