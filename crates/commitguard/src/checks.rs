//! Which checks apply to a repository or to one push destination.
//!
//! The Git hooks and the standalone `message`, `commits`, `push` and `pre-push` commands resolve them here, so a
//! command run by hand reaches the same verdict as the hook of the same repository.
use crate::{
    Identity, Result, audit,
    core::{self, Tools},
    gitlab, provider,
    provider::Provider,
    rules::{
        IdentityMode, Policy, ResolvedScope, Target, format_findings_error, normalize_remote_url,
        repo_remotes, repo_root,
    },
};
use std::path::Path;

pub(crate) struct Checks<'a> {
    policy: Option<&'a Policy>,
    scope: Option<ResolvedScope>,
    slug: Option<String>,
    /// Only looked up when the scope needs it (`auto` and `gitlab`).
    provider: Option<Provider>,
    /// Never `Auto`.
    mode: IdentityMode,
}

/// The identity every checked commit must carry.
pub(crate) enum Expected {
    Gh(Identity),
    Gitlab(String),
    Unchecked,
}

impl Expected {
    pub(crate) fn json(&self) -> Option<serde_json::Value> {
        match self {
            Self::Gh(identity) => Some(serde_json::json!(identity)),
            Self::Gitlab(email) => Some(serde_json::json!({ "email": email })),
            Self::Unchecked => None,
        }
    }
}

impl<'a> Checks<'a> {
    /// Checks for the repository at the current directory. `without_policy` applies when no rules are configured.
    pub(crate) fn of_repository(
        tools: &Tools,
        policy: Option<&'a Policy>,
        without_policy: IdentityMode,
    ) -> Result<Self> {
        let remotes = if policy.is_some() {
            repo_remotes(&tools.git)
        } else {
            Vec::new()
        };
        let slug = remotes.first().map(|url| normalize_remote_url(url));
        // The origin's host decides (github.com or a host gh is logged in to: gh, otherwise glab) unless a scope
        // says otherwise.
        Self::resolve(tools, policy, &remotes, slug, without_policy, || {
            provider::of_repo(&tools.git, &tools.gh)
        })
    }

    /// Checks for a push to exactly `url`. `without_policy` applies when no rules are configured.
    pub(crate) fn of_destination(
        tools: &Tools,
        policy: Option<&'a Policy>,
        url: &str,
        without_policy: IdentityMode,
    ) -> Result<Self> {
        let slug = normalize_remote_url(url);
        let remotes = [url.to_string()];
        // The destination's host decides; one without a host (a local bare remote) falls back to the origin.
        let candidates = [slug.clone()];
        Self::resolve(tools, policy, &remotes, Some(slug), without_policy, || {
            provider::detect(&candidates, &|host| provider::gh_logged_in(&tools.gh, host))
                .unwrap_or_else(|| provider::of_repo(&tools.git, &tools.gh))
        })
    }

    fn resolve(
        tools: &Tools,
        policy: Option<&'a Policy>,
        remotes: &[String],
        slug: Option<String>,
        without_policy: IdentityMode,
        provider: impl FnOnce() -> Provider,
    ) -> Result<Self> {
        let scope = policy.map(|p| p.resolve_scope(remotes, repo_root(&tools.git).as_deref()));
        let declared = scope.as_ref().map_or(without_policy, |s| s.identity);
        let provider = matches!(declared, IdentityMode::Auto | IdentityMode::Gitlab).then(provider);
        let mode = match &provider {
            Some(provider) => provider::effective_mode(declared, provider)?,
            None => declared,
        };
        Ok(Self {
            policy,
            scope,
            slug,
            provider,
            mode,
        })
    }

    /// Nothing is checked at all: a `passthrough` scope without content rules.
    pub(crate) fn is_empty(&self) -> bool {
        self.mode == IdentityMode::Passthrough
            && self.scope.as_ref().is_none_or(|s| s.rule_ids.is_empty())
    }

    /// The expected identity. `gh` is only called when this scope is checked against the `gh` account.
    pub(crate) fn expected(&self, gh: impl FnOnce() -> Result<Identity>) -> Result<Expected> {
        Ok(match (self.mode, &self.provider) {
            (IdentityMode::Passthrough, _) => Expected::Unchecked,
            (IdentityMode::Gitlab, Some(provider)) => {
                let matched = self
                    .scope
                    .as_ref()
                    .map_or(&[][..], |s| s.matched_remotes.as_slice());
                Expected::Gitlab(gitlab::expected_email(provider, matched)?)
            }
            (IdentityMode::Gh, _) => Expected::Gh(gh()?),
            _ => return Err("cannot determine which identity to check".into()),
        })
    }

    /// The scope's content rules on existing commits.
    pub(crate) fn check_content(&self, git: &Path, oids: &[String]) -> Result<()> {
        let (Some(policy), Some(scope)) = (self.policy, &self.scope) else {
            return Ok(());
        };
        if scope.rule_ids.is_empty() {
            return Ok(());
        }
        let mut findings = Vec::new();
        for oid in oids {
            findings.extend(audit::scan_commit(
                git,
                oid,
                policy,
                scope,
                self.slug.as_deref(),
            )?);
        }
        refuse(&findings)
    }

    /// The scope's content rules on a proposed commit message.
    pub(crate) fn check_message(&self, message: &[u8], location: &str) -> Result<()> {
        let (Some(policy), Some(scope)) = (self.policy, &self.scope) else {
            return Ok(());
        };
        refuse(&policy.check_text(
            scope,
            Target::Message,
            &String::from_utf8_lossy(message),
            location,
            self.slug.as_deref(),
        ))
    }

    /// The scope's content rules on the staged change.
    pub(crate) fn check_staged(&self, git: &Path) -> Result<()> {
        let (Some(policy), Some(scope)) = (self.policy, &self.scope) else {
            return Ok(());
        };
        refuse(&audit::scan_staged(
            git,
            policy,
            scope,
            self.slug.as_deref(),
        )?)
    }
}

fn refuse(findings: &[crate::rules::Finding]) -> Result<()> {
    if findings.is_empty() {
        Ok(())
    } else {
        Err(format_findings_error(findings))
    }
}

/// Author and committer of an existing commit and, for `gh`, its message policy.
pub(crate) fn check_commit(git: &Path, oid: &str, expected: &Expected) -> Result<()> {
    match expected {
        Expected::Gh(identity) => core::validate_commit(git, oid, identity),
        Expected::Gitlab(email) => gitlab::check_commit(git, oid, email),
        Expected::Unchecked => Ok(()),
    }
}
