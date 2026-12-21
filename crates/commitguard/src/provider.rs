//! Which forge a repository belongs to, decided only from the domain of its `origin` remote.
//!
//! `github.com` is checked against the authenticated `gh` account; every other host is a GitLab and is checked
//! against the account `glab` is authenticated as on that host. No configuration is involved: a rules file may
//! override the choice per scope (`"identity": "gh" | "gitlab" | "passthrough"`), but is never needed for it.
//!
//! A repository without any remote that has a host (a fresh `git init`, a local bare remote, `file://`) keeps the
//! historical behaviour and is checked against `gh`.
use crate::{rules, util};
use std::{path::Path, time::Duration};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provider {
    GitHub,
    /// The lowercase host of the GitLab instance (for `glab api --hostname`).
    GitLab(String),
}

/// Host of a normalized remote (`host/path`, as produced by `rules::normalize_remote_url`); `None` for local paths.
pub fn host_of(normalized: &str) -> Option<String> {
    let (host, rest) = normalized.split_once('/')?;
    let valid = host.len() >= 2
        && !rest.is_empty()
        && host.bytes().any(|b| b.is_ascii_alphabetic())
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    valid.then(|| host.to_ascii_lowercase())
}

/// First host found in `candidates` (normalized remotes), in order.
pub fn first_host(candidates: &[String]) -> Option<String> {
    candidates.iter().find_map(|c| host_of(c))
}

/// `github.com` and its sub-domains (`ssh.github.com` is the SSH-over-443 endpoint of the same service).
fn is_github_host(host: &str) -> bool {
    host == "github.com" || host.ends_with(".github.com")
}

/// The provider named by the first remote with a host; `None` when no remote has one.
pub fn detect(candidates: &[String]) -> Option<Provider> {
    first_host(candidates).map(|host| {
        if is_github_host(&host) {
            Provider::GitHub
        } else {
            Provider::GitLab(host)
        }
    })
}

/// Normalized remotes of the repository with `origin` first, then the others.
pub fn repo_remotes_origin_first(git: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(origin) = util::capture(
        git,
        &["remote".into(), "get-url".into(), "origin".into()],
        None,
        Duration::from_secs(10),
    ) && origin.code == 0
        && let Ok(url) = String::from_utf8(origin.stdout)
        && !url.trim().is_empty()
    {
        out.push(rules::normalize_remote_url(url.trim()));
    }
    out.extend(
        rules::repo_remotes(git)
            .iter()
            .map(|r| rules::normalize_remote_url(r)),
    );
    out
}

/// The provider of the repository at `git`'s current directory: its `origin` decides, GitHub when nothing does.
pub fn of_repo(git: &Path) -> Provider {
    detect(&repo_remotes_origin_first(git)).unwrap_or(Provider::GitHub)
}

/// Resolves `IdentityMode::Auto` to the check that belongs to `provider`; explicit modes are returned unchanged.
pub fn effective_mode(mode: rules::IdentityMode, provider: &Provider) -> rules::IdentityMode {
    match (mode, provider) {
        (rules::IdentityMode::Auto, Provider::GitLab(_)) => rules::IdentityMode::Gitlab,
        (rules::IdentityMode::Auto, Provider::GitHub) => rules::IdentityMode::Gh,
        (explicit, _) => explicit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(raw: &str) -> String {
        rules::normalize_remote_url(raw)
    }

    #[test]
    fn host_is_taken_from_normalized_remotes_only() {
        assert_eq!(
            host_of("gitlab.corp.example/team/app").as_deref(),
            Some("gitlab.corp.example")
        );
        assert_eq!(
            host_of("GitLab.Corp.Example/a/b").as_deref(),
            Some("gitlab.corp.example")
        );
        for local in [
            "/srv/git/app.git",
            "../app.git",
            "app.git",
            "",
            "./x/y",
            "~/x/y",
            "c/x",
        ] {
            assert_eq!(host_of(local), None, "{local}");
        }
    }

    #[test]
    fn origin_domain_decides_the_provider() {
        for github in [
            "https://github.com/me/app.git",
            "git@github.com:me/app.git",
            "ssh://git@ssh.github.com:443/me/app.git",
            "https://GitHub.com/me/app",
        ] {
            assert_eq!(detect(&[n(github)]), Some(Provider::GitHub), "{github}");
        }
        for (gitlab, host) in [
            (
                "git@gitlab.corp.example:team/app.git",
                "gitlab.corp.example",
            ),
            ("https://gitlab.com/team/app.git", "gitlab.com"),
            (
                "ssh://git@gitlab.corp.example:2222/team/app.git",
                "gitlab.corp.example",
            ),
            ("https://git.example.org/team/app", "git.example.org"),
            ("git@gitlab:team/app.git", "gitlab"),
        ] {
            assert_eq!(
                detect(&[n(gitlab)]),
                Some(Provider::GitLab(host.into())),
                "{gitlab}"
            );
        }
    }

    #[test]
    fn local_remotes_have_no_provider() {
        for local in [
            "/srv/git/app.git",
            "file:///srv/git/app.git",
            "../app.git",
            "C:/repos/app.git",
        ] {
            assert_eq!(detect(&[n(local)]), None, "{local}");
        }
        assert_eq!(detect(&[]), None);
    }

    #[test]
    fn the_first_remote_with_a_host_wins() {
        let remotes = [
            n("/tmp/bare.git"),
            n("git@gitlab.corp.example:a/b.git"),
            n("https://github.com/a/b.git"),
        ];
        assert_eq!(
            detect(&remotes),
            Some(Provider::GitLab("gitlab.corp.example".into()))
        );
    }

    #[test]
    fn auto_resolves_to_the_provider_and_explicit_modes_win() {
        use rules::IdentityMode::*;
        let gitlab = Provider::GitLab("gitlab.corp.example".into());
        assert_eq!(effective_mode(Auto, &Provider::GitHub), Gh);
        assert_eq!(effective_mode(Auto, &gitlab), Gitlab);
        for explicit in [Gh, Gitlab, Passthrough] {
            assert_eq!(effective_mode(explicit, &Provider::GitHub), explicit);
            assert_eq!(effective_mode(explicit, &gitlab), explicit);
        }
    }
}
