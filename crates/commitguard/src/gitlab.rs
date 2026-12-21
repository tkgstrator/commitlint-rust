//! GitLab commit identity for scopes declared with `"identity": "gitlab"`.
//!
//! GitHub repositories are checked against the authenticated `gh` account. A scope for a GitLab host cannot be:
//! the email GitLab attributes commits to is the account's `commit_email` on that host. For such scopes the
//! author and committer **emails** must equal the `commit_email` (else the profile `email`) of the account that
//! `glab` is authenticated as on the repository's host.
//!
//! Only the identity is checked. GitLab history has no commit message policy here (Japanese messages are fine),
//! and names are not compared. Verification fails closed: without `glab`, a host, or a readable account the
//! commit or push is refused. Diagnostics never echo an email address or host.
use crate::{Result, core, util};
use std::{path::Path, time::Duration};

/// Host of a normalized remote (`host/path`, as produced by `rules::normalize_remote_url`); `None` for local paths.
fn host_of(normalized: &str) -> Option<String> {
    let (host, rest) = normalized.split_once('/')?;
    let valid = !host.is_empty()
        && !rest.is_empty()
        && host.bytes().any(|b| b.is_ascii_alphabetic())
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    valid.then(|| host.to_ascii_lowercase())
}

/// First host found in `candidates`, in order.
pub fn host(candidates: &[String]) -> Option<String> {
    candidates.iter().find_map(|c| host_of(c))
}

fn valid_email(value: &str) -> bool {
    let value = value.trim();
    value.contains('@')
        && !value.contains(|c: char| c.is_whitespace() || c.is_control() || c == '<' || c == '>')
}

/// The email GitLab attributes commits to: `commit_email`, else the profile `email`.
pub fn parse_commit_email(bytes: &[u8]) -> Result<String> {
    let user: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| "invalid glab account response")?;
    ["commit_email", "email"]
        .into_iter()
        .filter_map(|key| user.get(key).and_then(|v| v.as_str()))
        .map(str::trim)
        .find(|value| valid_email(value))
        .map(str::to_string)
        .ok_or_else(|| "the glab account has no usable commit email".into())
}

/// Commit email of the account `glab` is authenticated as on `host`.
pub fn account_email(host: &str) -> Result<String> {
    let glab = util::find_tool("glab")
        .map_err(|_| "glab is required for GitLab scopes but was not found".to_string())?;
    let output = util::capture_env_bounded(
        &glab,
        &["api", "--hostname", host, "user"].map(str::to_string),
        None,
        Duration::from_secs(15),
        &[
            ("NO_PROMPT", Some("1")),
            ("GLAB_CHECK_UPDATE", Some("false")),
            ("DEBUG", None),
            ("GLAB_DEBUG", None),
        ],
        16384,
    )?;
    if output.code != 0 {
        return Err(
            "cannot read the GitLab account from glab (is glab authenticated for this host?)"
                .into(),
        );
    }
    parse_commit_email(&output.stdout)
}

/// Expected commit email for a repository. `scope_remotes` (the remotes the scope matched) are tried before the
/// repository's other remotes, so a GitHub mirror next to the GitLab origin never supplies the host.
pub fn expected_email(git: &Path, scope_remotes: &[String]) -> Result<String> {
    let mut candidates = scope_remotes.to_vec();
    candidates.extend(
        crate::rules::repo_remotes(git)
            .iter()
            .map(|r| crate::rules::normalize_remote_url(r)),
    );
    expected_email_from(&candidates)
}

/// Expected commit email for the first host found in `candidates` (normalized remotes).
pub fn expected_email_from(candidates: &[String]) -> Result<String> {
    let host = host(candidates)
        .ok_or("cannot determine the GitLab host: the repository has no remote with a host")?;
    account_email(&host)
}

/// Email inside a Git identity line (`Name <email> 1700000000 +0900`).
fn ident_email(value: &str) -> Option<&str> {
    let start = value.rfind('<')?;
    let end = value.rfind('>')?;
    (start < end).then(|| &value[start + 1..end])
}

fn check_email(value: &str, expected: &str, label: &str) -> Result<()> {
    match ident_email(value) {
        Some(actual) if actual.eq_ignore_ascii_case(expected) => Ok(()),
        Some(_) => Err(format!(
            "{label} email must match the GitLab commit email of the authenticated glab account"
        )),
        None => Err(format!("invalid {label} identity")),
    }
}

/// The identity Git would use for the next commit (author and, unless `both` is false, committer).
pub fn check_effective(git: &Path, expected: &str, both: bool) -> Result<()> {
    for label in if both { &['A', 'C'][..] } else { &['C'][..] } {
        let field = if *label == 'A' {
            "GIT_AUTHOR_IDENT"
        } else {
            "GIT_COMMITTER_IDENT"
        };
        check_email(&core::git_text(git, &["var", field])?, expected, field)?;
    }
    Ok(())
}

/// Raw author/committer of an existing commit object.
pub fn check_commit(git: &Path, oid: &str, expected: &str) -> Result<()> {
    if !core::oid_valid(oid) {
        return Err("invalid commit identifier".into());
    }
    let raw = core::query(git, &["cat-file".into(), "commit".into(), oid.into()], None)?;
    let (headers, _) = core::text(&raw)?
        .split_once("\n\n")
        .ok_or("malformed raw commit")?;
    for label in ["author", "committer"] {
        let mut entries = headers
            .lines()
            .filter(|line| line.split(' ').next() == Some(label));
        let value = match (entries.next(), entries.next()) {
            (Some(line), None) => line.strip_prefix(&format!("{label} ")).unwrap_or(""),
            _ => return Err(format!("missing or duplicate {label} in {oid}")),
        };
        check_email(value, expected, label).map_err(|_| format!("{label} mismatch in {oid}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        ] {
            assert_eq!(host_of(local), None, "{local}");
        }
    }

    #[test]
    fn first_candidate_with_a_host_wins() {
        let candidates = [
            "/tmp/bare.git".to_string(),
            "gitlab.corp.example/a/b".to_string(),
        ];
        assert_eq!(host(&candidates).as_deref(), Some("gitlab.corp.example"));
        assert_eq!(host(&["/tmp/bare.git".to_string()]), None);
    }

    #[test]
    fn commit_email_is_preferred_then_profile_email() {
        let both = br#"{"commit_email":"commit@corp.example","email":"profile@corp.example"}"#;
        assert_eq!(parse_commit_email(both).unwrap(), "commit@corp.example");
        let blank = br#"{"commit_email":" ","email":"profile@corp.example"}"#;
        assert_eq!(parse_commit_email(blank).unwrap(), "profile@corp.example");
        let placeholder = br#"{"commit_email":"[REDACTED]","email":"profile@corp.example"}"#;
        assert_eq!(
            parse_commit_email(placeholder).unwrap(),
            "profile@corp.example"
        );
        assert!(parse_commit_email(br#"{"commit_email":null}"#).is_err());
        assert!(parse_commit_email(br#"{"email":"a b@corp.example"}"#).is_err());
        assert!(parse_commit_email(b"not json").is_err());
    }

    #[test]
    fn identity_email_comparison_is_case_insensitive_and_exact() {
        let line = "Alice <Alice@Corp.Example> 1700000000 +0900";
        assert!(check_email(line, "alice@corp.example", "author").is_ok());
        assert!(check_email(line, "bob@corp.example", "author").is_err());
        assert!(check_email(line, "alice@corp.example.evil", "author").is_err());
        assert!(check_email("no identity here", "alice@corp.example", "author").is_err());
        // A `<` in the display name must not shift which email is read.
        let tricky = "Eve <alice@corp.example> <eve@evil.example> 1700000000 +0000";
        assert!(check_email(tricky, "alice@corp.example", "author").is_err());
    }

    #[test]
    fn diagnostics_never_contain_the_email() {
        let error =
            check_email("A <a@secret.example> 1 +0000", "b@secret.example", "author").unwrap_err();
        assert!(!error.contains("secret.example"), "{error}");
    }
}
