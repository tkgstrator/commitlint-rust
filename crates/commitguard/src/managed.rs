//! Classifies paths written by any guard generation, so that saved user records
//! never chain back into a guard hook, wrapper or executable.
use crate::{guard_root, legacy_guard_root};
use std::path::{Path, PathBuf};

const ENTRIES: [&str; 5] = ["hooks", "bin", "sign-openpgp", "sign-ssh", "sign-x509"];

pub(crate) struct ManagedPaths {
    home: Option<PathBuf>,
    roots: Vec<PathBuf>,
}
impl ManagedPaths {
    /// Covers `root` plus every known guard location below `home`.
    pub(crate) fn new(home: Option<PathBuf>, root: &Path) -> Self {
        let mut roots = vec![root.to_path_buf()];
        if let Some(home) = &home {
            roots.extend([
                guard_root(home),
                legacy_guard_root(home),
                home.join(".codex/git-identity-guard"),
            ]);
        }
        Self { home, roots }
    }
    /// Whether `path` is, or resolves into, a managed guard entry. Relative
    /// paths depend on the repository; callers resolve them first.
    pub(crate) fn contains(&self, path: &Path) -> bool {
        let path = match (path.strip_prefix("~"), &self.home) {
            (Ok(rest), Some(home)) => home.join(rest),
            _ => path.to_path_buf(),
        };
        if !path.is_absolute() {
            return false;
        }
        let resolved = path.canonicalize().unwrap_or_else(|_| path.clone());
        self.roots
            .iter()
            .flat_map(|root| ENTRIES.map(|entry| root.join(entry)))
            .any(|entry| {
                path.starts_with(&entry)
                    || resolved.starts_with(entry.canonicalize().unwrap_or(entry))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_generation_is_managed_and_user_paths_are_not() {
        let home = Path::new("/fixture/home");
        let managed = ManagedPaths::new(Some(home.into()), Path::new("/custom/guard"));
        for path in [
            "/custom/guard/hooks",
            "/fixture/home/.local/share/commitguard/guard/hooks/",
            "/fixture/home/.local/share/gh-commit-identity/guard/hooks/pre-commit",
            "/fixture/home/.local/share/gh-commit-identity/guard/sign-ssh",
            "/fixture/home/.codex/git-identity-guard/bin/git",
            "~/.local/share/commitguard/guard/bin/commitguard",
        ] {
            assert!(managed.contains(Path::new(path)), "{path}");
        }
        for path in [
            "/fixture/home/.local/share/commitguard/guard-hooks",
            "/fixture/home/.local/share/commitguard/guard/hooks-mine",
            "/fixture/home/.githooks",
            "/usr/bin/gpg",
            ".githooks",
            "hooks",
        ] {
            assert!(!managed.contains(Path::new(path)), "{path}");
        }
    }
}
