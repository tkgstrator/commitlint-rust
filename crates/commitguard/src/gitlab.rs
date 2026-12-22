//! GitLab commit identity: the check for every repository whose `origin` is not on `github.com`
//! (see `provider`), or whose scope declares `"identity": "gitlab"`.
//!
//! GitHub repositories are checked against the authenticated `gh` account. A GitLab cannot be: the email it
//! attributes commits to is the account's `commit_email` on that host. The author and committer **emails** must
//! equal the `commit_email` (else the profile `email`) of the account that `glab` is authenticated as on the
//! repository's host.
//!
//! Only the identity is checked. GitLab history has no commit message policy here (Japanese messages are fine),
//! and names are not compared. Verification fails closed: without `glab`, a host, or a readable account the
//! commit or push is refused. Diagnostics never echo an email address or host.
//!
//! The account is asked of the server once and then kept in the private identity cache next to the `gh` one. The
//! cache is bound to the host, the `glab` binary and a hash of the token `glab` holds for that host, so a different
//! token (another account, or a rotated one) never reuses it. Commits and pushes read it without contacting the
//! server; `commitguard --strict gitlab-account HOST` asks again and replaces it, for when the email changed.
use crate::provider::{self, Provider};
use crate::{Result, auth, core, util};
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn valid_email(value: &str) -> bool {
    let value = value.trim();
    value.contains('@')
        && !value.contains(|c: char| c.is_whitespace() || c.is_control() || c == '<' || c == '>')
}

#[derive(Serialize)]
struct Account {
    host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    login: Option<String>,
    email: String,
}

/// The email GitLab attributes commits to: `commit_email`, else the profile `email`.
pub fn parse_commit_email(bytes: &[u8]) -> Result<String> {
    commit_email(&serde_json::from_slice(bytes).map_err(|_| "invalid glab account response")?)
}

fn commit_email(user: &serde_json::Value) -> Result<String> {
    ["commit_email", "email"]
        .into_iter()
        .filter_map(|key| user.get(key).and_then(|v| v.as_str()))
        .map(str::trim)
        .find(|value| valid_email(value))
        .map(str::to_string)
        .ok_or_else(|| {
            "the glab account has no usable commit email; set one in the GitLab profile, or sign in \
             again with `glab auth login --hostname <host>` (read_user or api scope), then run \
             `commitguard --strict gitlab-account <host>`"
                .into()
        })
}

fn parse_account(host: &str, bytes: &[u8]) -> Result<Account> {
    let user: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| "invalid glab account response")?;
    let email = commit_email(&user)?;
    let login = user
        .get("username")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    Ok(Account {
        host: host.to_owned(),
        login,
        email,
    })
}

const GLAB_ENV: [(&str, Option<&str>); 4] = [
    ("NO_PROMPT", Some("1")),
    ("GLAB_CHECK_UPDATE", Some("false")),
    ("DEBUG", None),
    ("GLAB_DEBUG", None),
];

/// What a cached account is bound to. Only a hash of the token is ever derived from `glab`; it is not stored.
struct Context {
    fingerprint: String,
}

fn context(glab: &Path, host: &str) -> Result<Context> {
    let output = util::capture_env_bounded(
        glab,
        &["config", "get", "token", "--host", host].map(str::to_string),
        None,
        Duration::from_secs(15),
        &GLAB_ENV,
        65536,
    )?;
    let token = std::str::from_utf8(&output.stdout)
        .map_err(|_| "invalid local credential")?
        .trim();
    if output.code != 0 || token.is_empty() || token.contains(['\n', '\r', '\0']) {
        return Err(
            "glab is not authenticated for this host; run `glab auth login --hostname <host>` \
                    and retry"
                .into(),
        );
    }
    let glab = glab
        .canonicalize()
        .map_err(|_| "cannot resolve authentication tool")?;
    let fingerprint = auth::hash_fields(&[
        b"commitguard-gitlab-context-v1",
        host.as_bytes(),
        &auth::path_bytes(&glab)?,
        auth::hash_fields(&[b"commitguard-gitlab-token-v1", token.as_bytes()]).as_bytes(),
    ]);
    Ok(Context { fingerprint })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cache {
    schema: u32,
    hostname: String,
    context: String,
    email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    login: Option<String>,
    verified_at: u64,
}

fn cache_name(context: &Context) -> String {
    format!("gitlab-{}.json", context.fingerprint)
}

fn read_cache(context: &Context, host: &str) -> Result<Account> {
    let record: Cache = serde_json::from_slice(&auth::read_private(&cache_name(context))?)
        .map_err(|_| "invalid GitLab account cache")?;
    if record.schema != 1
        || record.hostname != host
        || record.context != context.fingerprint
        || record.verified_at == 0
        || !valid_email(&record.email)
    {
        return Err("invalid GitLab account cache binding".into());
    }
    Ok(Account {
        host: record.hostname,
        login: record.login,
        email: record.email,
    })
}

fn write_cache(context: &Context, account: &Account) -> Result<()> {
    let verified_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock unavailable")?
        .as_secs();
    let record = Cache {
        schema: 1,
        hostname: account.host.clone(),
        context: context.fingerprint.clone(),
        email: account.email.clone(),
        login: account.login.clone(),
        verified_at,
    };
    auth::write_private(
        &cache_name(context),
        &serde_json::to_vec(&record).map_err(|_| "cannot serialize GitLab account cache")?,
    )
}

/// Asks the server (`glab api user`) for the commit email of the account `glab` is authenticated as on `host`.
fn fetch_account(glab: &Path, host: &str) -> Result<Account> {
    let output = util::capture_env_bounded(
        glab,
        &["api", "--hostname", host, "user"].map(str::to_string),
        None,
        Duration::from_secs(15),
        &GLAB_ENV,
        16384,
    )?;
    if output.code != 0 {
        return Err(
            "cannot read the GitLab account from glab; sign in again with \
             `glab auth login --hostname <host>` (read_user or api scope) and retry"
                .into(),
        );
    }
    parse_account(host, &output.stdout)
}

/// Commit email of the account `glab` is authenticated as on `host`. Served from the credential-bound cache; the
/// server is asked only on the first use of a credential, or when `--strict` demands a fresh answer.
pub fn account_email(host: &str) -> Result<String> {
    Ok(account(host)?.email)
}

fn account(host: &str) -> Result<Account> {
    let glab = util::find_tool("glab").map_err(|_| {
        "glab is required for repositories not on github.com but was not found; install glab \
             and run `glab auth login --hostname <host>`"
            .to_string()
    })?;
    let ctx = context(&glab, host)?;
    if !auth::is_strict()
        && let Ok(account) = read_cache(&ctx, host)
    {
        return Ok(account);
    }
    let account = fetch_account(&glab, host)?;
    if context(&glab, host)?.fingerprint != ctx.fingerprint {
        return Err("local credential changed during verification".into());
    }
    write_cache(&ctx, &account)?;
    Ok(account)
}

/// `commitguard [--strict] gitlab-account HOST`: makes sure the account of `HOST` is cached (asking the server
/// again under `--strict`) and prints it. The way to pick up a changed GitLab commit email.
pub fn run_account(args: &[String]) -> Result<()> {
    let [host] = args else {
        return Err("gitlab-account requires exactly one host".into());
    };
    let host = provider::host_of(&format!("{}/x", host.trim().to_ascii_lowercase()))
        .ok_or("invalid GitLab host")?;
    println!("{}", serde_json::json!(account(&host)?));
    Ok(())
}

/// Expected commit email for a repository of `provider`. A GitHub provider only reaches here through an explicit
/// `"identity": "gitlab"` scope, whose matched remotes then name the host.
pub fn expected_email(provider: &Provider, scope_remotes: &[String]) -> Result<String> {
    let host = match provider {
        Provider::GitLab(host) => host.clone(),
        Provider::GitHub | Provider::GitHubEnterprise(_) => provider::first_host(scope_remotes)
            .ok_or("cannot determine the GitLab host: the repository has no remote with a host")?,
    };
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
