//! Generic local (`scan`) and remote GitHub (`audit`) policy scanners.
//!
//! All output is strictly redacted: findings report rule IDs, targets, and
//! locations without ever echoing matched sensitive values.
use crate::{
    Config, Result, core,
    rules::{
        Finding, Policy, ResolvedScope, Target, normalize_remote_url, repo_remotes, repo_root,
    },
    util,
};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Serialize)]
pub struct ScanReport {
    pub clean: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub checked_commits: usize,
    pub checked_files: usize,
    pub findings: Vec<Finding>,
}

#[derive(Debug, Serialize)]
pub struct AuditReport {
    pub clean: bool,
    pub scanned_repos: usize,
    pub skipped_repos: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since_utc: Option<String>,
    pub findings: Vec<Finding>,
}

/// Inspect a single Git commit's author, committer, message, paths, and unified diff.
pub fn scan_commit(
    git: &Path,
    oid: &str,
    policy: &Policy,
    scope: &ResolvedScope,
    repo_slug: Option<&str>,
) -> Result<Vec<Finding>> {
    let raw = core::query(git, &["cat-file".into(), "commit".into(), oid.into()], None)?;
    let text = String::from_utf8_lossy(&raw);
    let short_oid = &oid[..oid.len().min(12)];
    let mut findings = Vec::new();
    if let Some((headers, message)) = text.split_once("\n\n") {
        for line in headers.lines() {
            if let Some(author) = line.strip_prefix("author ") {
                findings.extend(policy.check_text(
                    scope,
                    Target::Author,
                    author,
                    &format!("commit:{short_oid}:author"),
                    repo_slug,
                ));
            } else if let Some(committer) = line.strip_prefix("committer ") {
                findings.extend(policy.check_text(
                    scope,
                    Target::Committer,
                    committer,
                    &format!("commit:{short_oid}:committer"),
                    repo_slug,
                ));
            }
        }
        findings.extend(policy.check_text(
            scope,
            Target::Message,
            message,
            &format!("commit:{short_oid}:message"),
            repo_slug,
        ));
    }

    // Inspect commit diff (added/modified paths and added lines).
    let diff_out = util::capture(
        git,
        &[
            "diff-tree".into(),
            "-p".into(),
            "--no-commit-id".into(),
            "-r".into(),
            "--root".into(),
            "-U0".into(),
            "--no-color".into(),
            "--no-ext-diff".into(),
            "--diff-filter=AMCR".into(),
            oid.into(),
        ],
        None,
        Duration::from_secs(60),
    )?;
    if diff_out.code == 0 {
        let diff_text = String::from_utf8_lossy(&diff_out.stdout);
        findings.extend(policy.check_unified_diff(
            scope,
            &diff_text,
            &format!("commit:{short_oid}"),
            repo_slug,
        ));
    }
    Ok(findings)
}

/// Inspect staged files, staged unified diff, and effective Git identity.
pub fn scan_staged(
    git: &Path,
    policy: &Policy,
    scope: &ResolvedScope,
    repo_slug: Option<&str>,
) -> Result<Vec<Finding>> {
    let mut findings = Vec::new();
    if let Ok(author) = core::git_text(git, &["var", "GIT_AUTHOR_IDENT"]) {
        findings.extend(policy.check_text(
            scope,
            Target::Author,
            &author,
            "staged:author",
            repo_slug,
        ));
    }
    if let Ok(committer) = core::git_text(git, &["var", "GIT_COMMITTER_IDENT"]) {
        findings.extend(policy.check_text(
            scope,
            Target::Committer,
            &committer,
            "staged:committer",
            repo_slug,
        ));
    }

    // Also catch staged empty files via `--name-only` (empty files may not emit `+++ b/` hunks).
    let names_out = util::capture(
        git,
        &[
            "diff".into(),
            "--cached".into(),
            "--name-only".into(),
            "--diff-filter=AMCR".into(),
        ],
        None,
        Duration::from_secs(30),
    )?;
    let mut checked_paths = std::collections::BTreeSet::new();
    if names_out.code == 0 {
        for path in String::from_utf8_lossy(&names_out.stdout).lines() {
            let trimmed = path.trim();
            if !trimmed.is_empty() && checked_paths.insert(trimmed.to_string()) {
                findings.extend(policy.check_path(scope, trimmed, "staged", repo_slug));
            }
        }
    }

    let diff_out = util::capture(
        git,
        &[
            "diff".into(),
            "--cached".into(),
            "-U0".into(),
            "--no-color".into(),
            "--no-ext-diff".into(),
            "--diff-filter=AMCR".into(),
        ],
        None,
        Duration::from_secs(60),
    )?;
    if diff_out.code == 0 {
        let diff_text = String::from_utf8_lossy(&diff_out.stdout);
        for f in policy.check_unified_diff(scope, &diff_text, "staged", repo_slug) {
            // Avoid duplicating Path findings already caught via `--name-only`.
            if f.target == Target::Path && findings.contains(&f) {
                continue;
            }
            findings.push(f);
        }
    }
    Ok(findings)
}

/// Inspect tracked paths and text blobs in a tree ref (e.g. `HEAD`).
pub fn scan_tree(
    git: &Path,
    tree_ref: &str,
    policy: &Policy,
    scope: &ResolvedScope,
    repo_slug: Option<&str>,
) -> Result<(usize, Vec<Finding>)> {
    let list_out = core::query(
        git,
        &[
            "ls-tree".into(),
            "-r".into(),
            "--name-only".into(),
            tree_ref.into(),
        ],
        None,
    )?;
    let paths: Vec<String> = String::from_utf8_lossy(&list_out)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let mut findings = Vec::new();
    for path in &paths {
        findings.extend(policy.check_path(scope, path, &format!("tree:{tree_ref}"), repo_slug));
        let blob_spec = format!("{tree_ref}:{path}");
        let Ok(blob_out) = util::capture(
            git,
            &["show".into(), blob_spec],
            None,
            Duration::from_secs(15),
        ) else {
            continue;
        };
        if blob_out.code != 0 || blob_out.stdout.contains(&0) {
            continue;
        }
        let content = String::from_utf8_lossy(&blob_out.stdout);
        for (idx, line) in content.lines().enumerate() {
            let line_no = idx + 1;
            let mut line_findings = policy.check_text(
                scope,
                Target::Diff,
                line,
                &format!("tree:{tree_ref}:{path}:{line_no}"),
                repo_slug,
            );
            line_findings.retain(|f| {
                policy
                    .rules
                    .get(&f.rule_id)
                    .is_none_or(|r| !r.path_is_allowed(path))
            });
            findings.extend(line_findings);
        }
    }
    Ok((paths.len(), findings))
}

pub fn run_scan(args: &[String], cfg: Option<&Config>) -> Result<i32> {
    let mut rules_path: Option<PathBuf> = None;
    let mut rules_env: Option<String> = None;
    let mut staged = false;
    let mut range: Option<String> = None;
    let mut tree_ref: Option<String> = None;
    let mut repo_override: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--rules" => {
                i += 1;
                rules_path = Some(PathBuf::from(
                    args.get(i).ok_or("--rules requires a file path")?,
                ));
            }
            "--rules-env" => {
                i += 1;
                rules_env = Some(
                    args.get(i)
                        .ok_or("--rules-env requires a variable name")?
                        .clone(),
                );
            }
            "--staged" => staged = true,
            "--range" => {
                i += 1;
                range = Some(
                    args.get(i)
                        .ok_or("--range requires a Git revision range")?
                        .clone(),
                );
            }
            "--tree" => {
                i += 1;
                tree_ref = Some(
                    args.get(i)
                        .ok_or("--tree requires a Git ref (e.g. HEAD)")?
                        .clone(),
                );
            }
            "--repo" => {
                i += 1;
                repo_override = Some(
                    args.get(i)
                        .ok_or("--repo requires an owner/name value")?
                        .clone(),
                );
            }
            other => return Err(format!("unknown scan option '{other}'")),
        }
        i += 1;
    }

    if !staged && range.is_none() && tree_ref.is_none() {
        staged = true;
    }

    let policy = Policy::load_optional(rules_path.as_deref(), rules_env.as_deref())?
        .ok_or("no rules configured; pass --rules FILE, --rules-env VAR, or create ~/.config/commitguard/rules.json")?;
    let tools = core::tools(cfg)?;
    let remotes = repo_remotes(&tools.git);
    let root = repo_root(&tools.git);
    let scope = policy.resolve_scope(&remotes, root.as_deref());
    let repo_slug = repo_override.or_else(|| remotes.first().map(|u| normalize_remote_url(u)));

    let mut findings = Vec::new();
    let mut checked_commits = 0usize;
    let mut checked_files = 0usize;

    if staged {
        findings.extend(scan_staged(
            &tools.git,
            &policy,
            &scope,
            repo_slug.as_deref(),
        )?);
    }
    if let Some(ref r) = range {
        let rev_args = if r == "--all" {
            vec!["rev-list".into(), "--all".into()]
        } else {
            vec!["rev-list".into(), r.clone()]
        };
        let oids_raw = core::query(&tools.git, &rev_args, None)?;
        for oid in core::text(&oids_raw)?.lines() {
            if !core::oid_valid(oid) {
                continue;
            }
            checked_commits += 1;
            findings.extend(scan_commit(
                &tools.git,
                oid,
                &policy,
                &scope,
                repo_slug.as_deref(),
            )?);
        }
    }
    if let Some(ref tref) = tree_ref {
        let (files, tree_findings) =
            scan_tree(&tools.git, tref, &policy, &scope, repo_slug.as_deref())?;
        checked_files += files;
        findings.extend(tree_findings);
    }

    let clean = findings.is_empty();
    let report = ScanReport {
        clean,
        scope: scope.scope_name,
        checked_commits,
        checked_files,
        findings,
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&report).map_err(|_| "cannot serialize scan report")?
    );
    Ok(if clean { 0 } else { 1 })
}

pub fn run_audit(args: &[String], cfg: Option<&Config>) -> Result<i32> {
    let mut owners: Vec<String> = Vec::new();
    let mut since: Option<String> = None;
    let mut rules_path: Option<PathBuf> = None;
    let mut rules_env: Option<String> = None;
    let mut max_commits: usize = 50;
    let mut max_prs: usize = 30;
    let mut include_forks = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--owners" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or("--owners requires a comma-separated list of GitHub users/orgs")?;
                for part in raw.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        owners.push(trimmed.to_string());
                    }
                }
            }
            "--since" => {
                i += 1;
                since = Some(
                    args.get(i)
                        .ok_or(
                            "--since requires a duration (e.g. 24h, 48h, 7d) or RFC3339 timestamp",
                        )?
                        .clone(),
                );
            }
            "--rules" => {
                i += 1;
                rules_path = Some(PathBuf::from(
                    args.get(i).ok_or("--rules requires a file path")?,
                ));
            }
            "--rules-env" => {
                i += 1;
                rules_env = Some(
                    args.get(i)
                        .ok_or("--rules-env requires a variable name")?
                        .clone(),
                );
            }
            "--max-commits" => {
                i += 1;
                max_commits = args
                    .get(i)
                    .ok_or("--max-commits requires a number")?
                    .parse::<usize>()
                    .map_err(|_| "--max-commits must be a positive integer")?;
            }
            "--max-prs" => {
                i += 1;
                max_prs = args
                    .get(i)
                    .ok_or("--max-prs requires a number")?
                    .parse::<usize>()
                    .map_err(|_| "--max-prs must be a positive integer")?;
            }
            "--include-forks" => include_forks = true,
            other => return Err(format!("unknown audit option '{other}'")),
        }
        i += 1;
    }

    if owners.is_empty() {
        return Err("audit requires --owners <owner1,owner2,...>".into());
    }

    let since_utc = match since {
        Some(ref raw) => Some(resolve_since_utc(raw)?),
        None => None,
    };

    let policy = Policy::load_optional(rules_path.as_deref(), rules_env.as_deref())?
        .ok_or("no rules configured; pass --rules FILE, --rules-env VAR, or create ~/.config/commitguard/rules.json")?;
    let tools = core::tools(cfg)?;

    let mut findings = Vec::new();
    let mut scanned_repos = 0usize;
    let mut skipped_repos = 0usize;

    for owner in &owners {
        let mut cursor: Option<String> = None;
        loop {
            let query = build_audit_graphql_query(owner, cursor.as_deref(), max_commits, max_prs);
            let out = util::capture(
                &tools.gh,
                &[
                    "api".into(),
                    "--hostname".into(),
                    "github.com".into(),
                    "graphql".into(),
                    "-f".into(),
                    format!("query={query}"),
                ],
                None,
                Duration::from_secs(60),
            )?;
            if out.code != 0 {
                return Err(format!("gh graphql audit query failed for owner '{owner}'"));
            }
            let payload: serde_json::Value = serde_json::from_slice(&out.stdout)
                .map_err(|_| format!("invalid GraphQL response for owner '{owner}'"))?;
            let owner_node = payload
                .get("data")
                .and_then(|d| d.get("repositoryOwner"))
                .ok_or_else(|| format!("GitHub owner '{owner}' not found"))?;
            if owner_node.is_null() {
                return Err(format!("GitHub owner '{owner}' not found"));
            }
            let repos_conn = owner_node
                .get("repositories")
                .ok_or("missing repositories field in GraphQL response")?;
            let nodes = repos_conn
                .get("nodes")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            let mut stop_pagination = false;
            for node in &nodes {
                let Some(full_name) = node.get("nameWithOwner").and_then(|v| v.as_str()) else {
                    continue;
                };
                let is_fork = node
                    .get("isFork")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if is_fork && !include_forks {
                    skipped_repos += 1;
                    continue;
                }
                if let Some(ref cutoff) = since_utc {
                    let pushed_at = node.get("pushedAt").and_then(|v| v.as_str()).unwrap_or("");
                    if pushed_at.is_empty() || pushed_at < cutoff.as_str() {
                        skipped_repos += 1;
                        stop_pagination = true;
                        continue;
                    }
                }
                scanned_repos += 1;
                let remote_url = format!("https://github.com/{full_name}.git");
                let scope = policy.resolve_scope(&[remote_url], None);
                findings.extend(evaluate_audit_repo_node(node, full_name, &policy, &scope));
            }

            let has_next = repos_conn
                .get("pageInfo")
                .and_then(|p| p.get("hasNextPage"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let next_cursor = repos_conn
                .get("pageInfo")
                .and_then(|p| p.get("endCursor"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            if stop_pagination || !has_next || next_cursor.is_none() {
                break;
            }
            cursor = next_cursor;
        }
    }

    let clean = findings.is_empty();
    let report = AuditReport {
        clean,
        scanned_repos,
        skipped_repos,
        since_utc,
        findings,
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&report).map_err(|_| "cannot serialize audit report")?
    );
    Ok(if clean { 0 } else { 1 })
}

fn evaluate_audit_repo_node(
    node: &serde_json::Value,
    full_name: &str,
    policy: &Policy,
    scope: &ResolvedScope,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut seen_commits = std::collections::BTreeSet::new();

    if let Some(refs) = node
        .get("refs")
        .and_then(|r| r.get("nodes"))
        .and_then(|n| n.as_array())
    {
        for r in refs {
            let bname = r.get("name").and_then(|v| v.as_str()).unwrap_or("unknown");
            let Some(commits) = r
                .get("target")
                .and_then(|t| t.get("history"))
                .and_then(|h| h.get("nodes"))
                .and_then(|n| n.as_array())
            else {
                continue;
            };
            for c in commits {
                let oid = c.get("oid").and_then(|v| v.as_str()).unwrap_or("unknown");
                if !seen_commits.insert(oid.to_string()) {
                    continue;
                }
                let short = &oid[..oid.len().min(12)];
                findings.extend(evaluate_graphql_commit(
                    c,
                    &format!("branch:{bname}:{short}"),
                    full_name,
                    policy,
                    scope,
                ));
            }
        }
    }

    if let Some(prs) = node
        .get("pullRequests")
        .and_then(|p| p.get("nodes"))
        .and_then(|n| n.as_array())
    {
        for pr in prs {
            let num = pr.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
            let title = pr.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let body = pr.get("body").and_then(|v| v.as_str()).unwrap_or("");
            findings.extend(policy.check_pr(scope, num, title, body, Some(full_name)));

            if let Some(pr_commits) = pr
                .get("commits")
                .and_then(|c| c.get("nodes"))
                .and_then(|n| n.as_array())
            {
                for cn in pr_commits {
                    let Some(c) = cn.get("commit") else {
                        continue;
                    };
                    let oid = c.get("oid").and_then(|v| v.as_str()).unwrap_or("unknown");
                    let short = &oid[..oid.len().min(12)];
                    findings.extend(evaluate_graphql_commit(
                        c,
                        &format!("PR#{num}:{short}"),
                        full_name,
                        policy,
                        scope,
                    ));
                }
            }
        }
    }

    findings
}

fn evaluate_graphql_commit(
    c: &serde_json::Value,
    loc_prefix: &str,
    full_name: &str,
    policy: &Policy,
    scope: &ResolvedScope,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    let author_name = c
        .get("author")
        .and_then(|a| a.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let author_email = c
        .get("author")
        .and_then(|a| a.get("email"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let author_ident = format!("{author_name} <{author_email}>");
    findings.extend(policy.check_text(
        scope,
        Target::Author,
        &author_ident,
        &format!("{loc_prefix}:author"),
        Some(full_name),
    ));

    let committer_name = c
        .get("committer")
        .and_then(|a| a.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let committer_email = c
        .get("committer")
        .and_then(|a| a.get("email"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let committer_ident = format!("{committer_name} <{committer_email}>");
    findings.extend(policy.check_text(
        scope,
        Target::Committer,
        &committer_ident,
        &format!("{loc_prefix}:committer"),
        Some(full_name),
    ));

    let message = c.get("message").and_then(|v| v.as_str()).unwrap_or("");
    findings.extend(policy.check_text(
        scope,
        Target::Message,
        message,
        &format!("{loc_prefix}:message"),
        Some(full_name),
    ));
    findings
}

fn build_audit_graphql_query(
    owner: &str,
    after: Option<&str>,
    max_commits: usize,
    max_prs: usize,
) -> String {
    let safe_owner = owner.replace('"', "");
    let after_clause = match after {
        Some(c) => format!(", after: \"{}\"", c.replace('"', "")),
        None => String::new(),
    };
    format!(
        r#"query {{
  repositoryOwner(login: "{safe_owner}") {{
    repositories(first: 20, orderBy: {{field: PUSHED_AT, direction: DESC}}, ownerAffiliations: [OWNER]{after_clause}) {{
      pageInfo {{ hasNextPage endCursor }}
      nodes {{
        nameWithOwner
        isFork
        pushedAt
        refs(refPrefix: "refs/heads/", first: 20) {{
          nodes {{
            name
            target {{
              ... on Commit {{
                history(first: {max_commits}) {{
                  nodes {{
                    oid
                    message
                    author {{ name email }}
                    committer {{ name email }}
                  }}
                }}
              }}
            }}
          }}
        }}
        pullRequests(last: {max_prs}) {{
          nodes {{
            number
            title
            body
            commits(first: 30) {{
              nodes {{
                commit {{
                  oid
                  message
                  author {{ name email }}
                  committer {{ name email }}
                }}
              }}
            }}
          }}
        }}
      }}
    }}
  }}
}}"#
    )
}

/// Convert duration string (`24h`, `48h`, `7d`, `30m`) or RFC3339 timestamp to UTC ISO-8601 string.
pub fn resolve_since_utc(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.len() >= 20 && trimmed.contains('T') && trimmed.ends_with('Z') {
        return Ok(trimmed.to_string());
    }
    let (num_str, mult) = if let Some(s) = trimmed.strip_suffix('d') {
        (s, 86_400u64)
    } else if let Some(s) = trimmed.strip_suffix('h') {
        (s, 3_600u64)
    } else if let Some(s) = trimmed.strip_suffix('m') {
        (s, 60u64)
    } else {
        return Err(format!(
            "invalid --since value '{raw}' (expected e.g. 24h, 48h, 7d, or YYYY-MM-DDTHH:MM:SSZ)"
        ));
    };
    let value: u64 = num_str
        .parse()
        .map_err(|_| format!("invalid --since number '{raw}'"))?;
    let delta = value
        .checked_mul(mult)
        .ok_or_else(|| format!("--since duration overflow '{raw}'"))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock before UNIX epoch")?
        .as_secs();
    Ok(format_unix_utc(now.saturating_sub(delta)))
}

fn format_unix_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    // Howard Hinnant's civil_from_days algorithm (UTC Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_known_unix_timestamps_accurately() {
        assert_eq!(format_unix_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_utc(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(format_unix_utc(1_735_689_600), "2025-01-01T00:00:00Z");
    }

    #[test]
    fn parses_since_durations_and_timestamps() {
        assert_eq!(
            resolve_since_utc("2026-10-30T00:00:00Z").unwrap(),
            "2026-10-30T00:00:00Z"
        );
        assert!(resolve_since_utc("48h").unwrap().ends_with('Z'));
        assert!(resolve_since_utc("7d").unwrap().ends_with('Z'));
        assert!(resolve_since_utc("bogus").is_err());
    }
}
