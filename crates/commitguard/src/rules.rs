//! Generic external content/identity/path rules and repository scopes.
//!
//! All user-specific patterns live outside the repository (e.g.
//! `~/.config/commitguard/rules.json` or an environment variable in CI).
//! Diagnostics report only rule IDs and locations, never the matched text.
use crate::{Result, util};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub const RULES_PATH_ENV: &str = "COMMITGUARD_RULES";
pub const RULES_JSON_ENV: &str = "COMMITGUARD_RULES_JSON";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IdentityMode {
    /// The check follows the domain of the repository's `origin` (see `provider`): `github.com` is checked against
    /// `gh`, any other host against `glab`. This is the default and needs no configuration.
    Auto,
    /// Always the authenticated `gh` account, whatever the origin (for example GitHub Enterprise hosts).
    Gh,
    /// Commit emails must equal the `commit_email` of the account `glab` is authenticated as on the repository's host.
    Gitlab,
    Passthrough,
}

fn default_identity_mode() -> IdentityMode {
    IdentityMode::Auto
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Target {
    Author,
    Committer,
    Message,
    Diff,
    Path,
    Pr,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRulesFile {
    schema_version: u32,
    #[serde(default)]
    scopes: Vec<RawScope>,
    #[serde(default)]
    rules: Vec<RawRule>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScope {
    name: String,
    #[serde(default)]
    remotes: Vec<String>,
    #[serde(default)]
    gitdirs: Vec<String>,
    #[serde(default = "default_identity_mode")]
    identity: IdentityMode,
    #[serde(default)]
    rules: Vec<String>,
    #[serde(default)]
    protected_branches: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    id: String,
    #[serde(default)]
    description: Option<String>,
    targets: Vec<Target>,
    patterns: Vec<RawPattern>,
    #[serde(default)]
    allow_paths: Vec<String>,
    #[serde(default)]
    allow_repos: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPattern {
    #[serde(default)]
    literal: Option<String>,
    #[serde(default)]
    regex: Option<String>,
    #[serde(default)]
    glob: Option<String>,
    #[serde(default)]
    case_insensitive: bool,
}

#[derive(Debug, Clone)]
enum CompiledPattern {
    Literal {
        needle: String,
        case_insensitive: bool,
    },
    Regex(Regex),
    Glob {
        pattern: String,
        case_insensitive: bool,
    },
}

impl CompiledPattern {
    fn compile(raw: &RawPattern, rule_id: &str) -> Result<Self> {
        let count = usize::from(raw.literal.is_some())
            + usize::from(raw.regex.is_some())
            + usize::from(raw.glob.is_some());
        if count != 1 {
            return Err(format!(
                "rule '{rule_id}' pattern must specify exactly one of literal, regex, or glob"
            ));
        }
        if let Some(lit) = &raw.literal {
            if lit.is_empty() {
                return Err(format!("rule '{rule_id}' literal pattern cannot be empty"));
            }
            let needle = if raw.case_insensitive {
                lit.to_lowercase()
            } else {
                lit.clone()
            };
            return Ok(Self::Literal {
                needle,
                case_insensitive: raw.case_insensitive,
            });
        }
        if let Some(pat) = &raw.regex {
            if pat.is_empty() {
                return Err(format!("rule '{rule_id}' regex pattern cannot be empty"));
            }
            let compiled = RegexBuilder::new(pat)
                .case_insensitive(raw.case_insensitive)
                .build()
                .map_err(|_| format!("rule '{rule_id}' contains an invalid regex"))?;
            return Ok(Self::Regex(compiled));
        }
        if let Some(g) = &raw.glob {
            if g.is_empty() {
                return Err(format!("rule '{rule_id}' glob pattern cannot be empty"));
            }
            return Ok(Self::Glob {
                pattern: g.clone(),
                case_insensitive: raw.case_insensitive,
            });
        }
        unreachable!()
    }

    fn is_match(&self, text: &str) -> bool {
        match self {
            Self::Literal {
                needle,
                case_insensitive,
            } => {
                if *case_insensitive {
                    text.to_lowercase().contains(needle)
                } else {
                    text.contains(needle)
                }
            }
            Self::Regex(re) => re.is_match(text),
            Self::Glob {
                pattern,
                case_insensitive,
            } => {
                if *case_insensitive {
                    glob_match(&pattern.to_lowercase(), &text.to_lowercase())
                } else {
                    glob_match(pattern, text)
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledRule {
    pub id: String,
    pub description: Option<String>,
    pub targets: BTreeSet<Target>,
    patterns: Vec<CompiledPattern>,
    allow_paths: Vec<String>,
    allow_repos: Vec<String>,
}

impl CompiledRule {
    pub fn applies_to_repo(&self, repo_slug: Option<&str>) -> bool {
        let Some(slug) = repo_slug else {
            return true;
        };
        let normalized = normalize_repo_slug(slug);
        !self.allow_repos.iter().any(|allowed| {
            let a = normalize_repo_slug(allowed);
            glob_match(&a.to_lowercase(), &normalized.to_lowercase())
                || normalized
                    .to_lowercase()
                    .ends_with(&format!("/{}", a.to_lowercase()))
        })
    }

    pub fn path_is_allowed(&self, path: &str) -> bool {
        let normalized = path.trim_start_matches("./");
        self.allow_paths
            .iter()
            .any(|pat| glob_match(pat, normalized))
    }

    pub fn matches_text(&self, text: &str) -> bool {
        self.patterns.iter().any(|p| p.is_match(text))
    }
}

#[derive(Debug, Clone)]
pub struct CompiledScope {
    pub name: String,
    pub remotes: Vec<String>,
    pub gitdirs: Vec<String>,
    pub identity: IdentityMode,
    pub rule_ids: Vec<String>,
    pub protected_branches: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct Policy {
    pub scopes: Vec<CompiledScope>,
    pub rules: BTreeMap<String, CompiledRule>,
    rule_order: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedScope {
    pub scope_name: Option<String>,
    pub identity: IdentityMode,
    pub rule_ids: Vec<String>,
    /// Normalized remotes of the repository that matched the scope; the GitLab host is read from these first.
    pub matched_remotes: Vec<String>,
    /// Overrides the guard configuration's protected branches; `Some` of an empty list protects none.
    pub protected_branches: Option<Vec<String>>,
}

/// Redacted violation report: never stores or prints matched secret/PII text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub rule_id: String,
    pub target: Target,
    pub location: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(repo) = &self.repo {
            write!(
                f,
                "rule '{}' matched {:?} in {} at {}",
                self.rule_id, self.target, repo, self.location
            )
        } else {
            write!(
                f,
                "rule '{}' matched {:?} at {}",
                self.rule_id, self.target, self.location
            )
        }
    }
}

impl Policy {
    pub fn parse_json(bytes: &[u8]) -> Result<Self> {
        let raw: RawRulesFile = serde_json::from_slice(bytes)
            .map_err(|e| format!("invalid commitguard rules JSON: {e}"))?;
        if raw.schema_version != 1 {
            return Err(format!(
                "unsupported rules schema_version {} (expected 1)",
                raw.schema_version
            ));
        }
        let mut rules = BTreeMap::new();
        let mut rule_order = Vec::new();
        for r in raw.rules {
            if r.id.trim().is_empty() {
                return Err("rule id cannot be empty".into());
            }
            if rules.contains_key(&r.id) {
                return Err(format!("duplicate rule id '{}'", r.id));
            }
            if r.targets.is_empty() {
                return Err(format!("rule '{}' must declare at least one target", r.id));
            }
            if r.patterns.is_empty() {
                return Err(format!("rule '{}' must declare at least one pattern", r.id));
            }
            let compiled_patterns = r
                .patterns
                .iter()
                .map(|p| CompiledPattern::compile(p, &r.id))
                .collect::<Result<Vec<_>>>()?;
            let targets: BTreeSet<Target> = r.targets.into_iter().collect();
            rule_order.push(r.id.clone());
            rules.insert(
                r.id.clone(),
                CompiledRule {
                    id: r.id,
                    description: r.description,
                    targets,
                    patterns: compiled_patterns,
                    allow_paths: r.allow_paths,
                    allow_repos: r.allow_repos,
                },
            );
        }

        let mut scopes = Vec::new();
        let mut scope_names = BTreeSet::new();
        for s in raw.scopes {
            if s.name.trim().is_empty() {
                return Err("scope name cannot be empty".into());
            }
            if !scope_names.insert(s.name.clone()) {
                return Err(format!("duplicate scope name '{}'", s.name));
            }
            if s.remotes.is_empty() && s.gitdirs.is_empty() {
                return Err(format!(
                    "scope '{}' must specify at least one remote or gitdir matcher",
                    s.name
                ));
            }
            for rid in &s.rules {
                if !rules.contains_key(rid) {
                    return Err(format!(
                        "scope '{}' references unknown rule '{}'",
                        s.name, rid
                    ));
                }
            }
            if let Some(branches) = &s.protected_branches {
                crate::validate_protected_branches(branches)
                    .map_err(|error| format!("scope '{}': {error}", s.name))?;
            }
            scopes.push(CompiledScope {
                name: s.name,
                remotes: s.remotes,
                gitdirs: s.gitdirs,
                identity: s.identity,
                rule_ids: s.rules,
                protected_branches: s.protected_branches,
            });
        }

        Ok(Self {
            scopes,
            rules,
            rule_order,
        })
    }

    pub fn from_file(path: &Path) -> Result<Self> {
        let bytes = fs::read(path)
            .map_err(|_| format!("cannot read commitguard rules file '{}'", path.display()))?;
        Self::parse_json(&bytes)
    }

    /// Resolve rules from explicit path/env, or discover `~/.config/commitguard/rules.json`.
    /// Returns `Ok(None)` only when no rules source is configured and the default file does not exist.
    pub fn load_optional(
        explicit_path: Option<&Path>,
        explicit_env: Option<&str>,
    ) -> Result<Option<Self>> {
        if let Some(path) = explicit_path {
            return Self::from_file(path).map(Some);
        }
        if let Some(var) = explicit_env {
            let val = env::var(var)
                .map_err(|_| format!("rules environment variable '{var}' is not set"))?;
            return Self::parse_json(val.as_bytes()).map(Some);
        }
        if let Ok(json) = env::var(RULES_JSON_ENV)
            && !json.trim().is_empty()
        {
            return Self::parse_json(json.as_bytes()).map(Some);
        }
        if let Ok(path) = env::var(RULES_PATH_ENV)
            && !path.trim().is_empty()
        {
            return Self::from_file(Path::new(&path)).map(Some);
        }
        Self::load_user_file()
    }

    /// Loads only the user's `~/.config/commitguard/rules.json`, ignoring `COMMITGUARD_RULES_JSON` and
    /// `COMMITGUARD_RULES`. Settings a single command must not be able to weaken are read from here.
    pub fn load_user_file() -> Result<Option<Self>> {
        if let Some(default_path) = default_rules_path()
            && default_path.exists()
        {
            return Self::from_file(&default_path).map(Some);
        }
        Ok(None)
    }

    /// Resolve which scope applies to a repository given its remote URLs and working directory.
    /// First matching scope wins. When no scope matches (or no scopes are declared), the identity
    /// is `IdentityMode::Auto` (decided by the origin domain) with all rules active.
    pub fn resolve_scope(&self, remotes: &[String], repo_dir: Option<&Path>) -> ResolvedScope {
        let norm_remotes: Vec<String> = remotes.iter().map(|r| normalize_remote_url(r)).collect();
        let norm_dir = repo_dir.map(|d| {
            let canonical = d.canonicalize().unwrap_or_else(|_| d.to_path_buf());
            normalize_dir_string(&canonical)
        });

        for scope in &self.scopes {
            let remote_hit = !scope.remotes.is_empty()
                && scope.remotes.iter().any(|pat| {
                    let norm_pat = normalize_remote_url(pat).to_lowercase();
                    norm_remotes
                        .iter()
                        .any(|r| glob_match(&norm_pat, &r.to_lowercase()))
                });
            let dir_hit = !scope.gitdirs.is_empty()
                && norm_dir.as_ref().is_some_and(|dir| {
                    scope.gitdirs.iter().any(|g| {
                        let expanded = expand_tilde(g);
                        let norm_g = normalize_dir_string(&expanded);
                        dir == &norm_g || dir.starts_with(&format!("{norm_g}/"))
                    })
                });

            let matched = match (!scope.remotes.is_empty(), !scope.gitdirs.is_empty()) {
                (true, true) => remote_hit || dir_hit,
                (true, false) => remote_hit,
                (false, true) => dir_hit,
                (false, false) => false,
            };
            if matched {
                let matched_remotes = norm_remotes
                    .iter()
                    .filter(|r| {
                        scope.remotes.iter().any(|pat| {
                            glob_match(&normalize_remote_url(pat).to_lowercase(), &r.to_lowercase())
                        })
                    })
                    .cloned()
                    .collect();
                return ResolvedScope {
                    scope_name: Some(scope.name.clone()),
                    identity: scope.identity,
                    rule_ids: scope.rule_ids.clone(),
                    matched_remotes,
                    protected_branches: scope.protected_branches.clone(),
                };
            }
        }

        ResolvedScope {
            scope_name: None,
            identity: IdentityMode::Auto,
            rule_ids: self.rule_order.clone(),
            matched_remotes: Vec::new(),
            protected_branches: None,
        }
    }

    fn active_rules<'a>(
        &'a self,
        scope: &'a ResolvedScope,
        target: Target,
        repo_slug: Option<&str>,
    ) -> Vec<&'a CompiledRule> {
        scope
            .rule_ids
            .iter()
            .filter_map(|id| self.rules.get(id))
            .filter(|r| r.targets.contains(&target) && r.applies_to_repo(repo_slug))
            .collect()
    }

    pub fn check_text(
        &self,
        scope: &ResolvedScope,
        target: Target,
        text: &str,
        location: &str,
        repo_slug: Option<&str>,
    ) -> Vec<Finding> {
        let mut findings = Vec::new();
        for rule in self.active_rules(scope, target, repo_slug) {
            if rule.matches_text(text) {
                findings.push(Finding {
                    rule_id: rule.id.clone(),
                    target,
                    location: location.to_string(),
                    repo: repo_slug.map(str::to_string),
                });
            }
        }
        findings
    }

    pub fn check_path(
        &self,
        scope: &ResolvedScope,
        path: &str,
        location_prefix: &str,
        repo_slug: Option<&str>,
    ) -> Vec<Finding> {
        let normalized = path.trim_start_matches("./");
        let mut findings = Vec::new();
        for rule in self.active_rules(scope, Target::Path, repo_slug) {
            if rule.path_is_allowed(normalized) {
                continue;
            }
            if rule.matches_text(normalized) {
                let loc = if location_prefix.is_empty() {
                    normalized.to_string()
                } else {
                    format!("{location_prefix}:{normalized}")
                };
                findings.push(Finding {
                    rule_id: rule.id.clone(),
                    target: Target::Path,
                    location: loc,
                    repo: repo_slug.map(str::to_string),
                });
            }
        }
        findings
    }

    /// Parse unified diff (`git diff -U0 --no-color`) and check added/modified file paths
    /// against `Target::Path` and added lines (`+...`) against `Target::Diff`.
    pub fn check_unified_diff(
        &self,
        scope: &ResolvedScope,
        diff: &str,
        location_prefix: &str,
        repo_slug: Option<&str>,
    ) -> Vec<Finding> {
        let path_rules = self.active_rules(scope, Target::Path, repo_slug);
        let diff_rules = self.active_rules(scope, Target::Diff, repo_slug);
        if path_rules.is_empty() && diff_rules.is_empty() {
            return Vec::new();
        }

        let mut findings = Vec::new();
        let mut current_file: Option<String> = None;
        let mut current_line: usize = 0;
        let mut seen_paths = BTreeSet::new();

        for line in diff.lines() {
            if let Some(rest) = line.strip_prefix("+++ b/") {
                let path = rest.trim_end_matches('\r').to_string();
                if seen_paths.insert(path.clone()) {
                    for rule in &path_rules {
                        if !rule.path_is_allowed(&path) && rule.matches_text(&path) {
                            let loc = if location_prefix.is_empty() {
                                path.clone()
                            } else {
                                format!("{location_prefix}:{path}")
                            };
                            findings.push(Finding {
                                rule_id: rule.id.clone(),
                                target: Target::Path,
                                location: loc,
                                repo: repo_slug.map(str::to_string),
                            });
                        }
                    }
                }
                current_file = Some(path);
                current_line = 0;
                continue;
            }
            if line.starts_with("+++ /dev/null") {
                current_file = None;
                continue;
            }
            if line.starts_with("@@ ") {
                if let Some(plus_part) = line.split('+').nth(1) {
                    let start_str = plus_part.split([',', ' ']).next().unwrap_or("0");
                    current_line = start_str.parse::<usize>().unwrap_or(0);
                }
                continue;
            }
            if let Some(added) = line.strip_prefix('+') {
                if line.starts_with("+++") {
                    continue;
                }
                if let Some(path) = &current_file {
                    for rule in &diff_rules {
                        if rule.path_is_allowed(path) {
                            continue;
                        }
                        if rule.matches_text(added) {
                            let loc = if location_prefix.is_empty() {
                                format!("{path}:{current_line}")
                            } else {
                                format!("{location_prefix}:{path}:{current_line}")
                            };
                            findings.push(Finding {
                                rule_id: rule.id.clone(),
                                target: Target::Diff,
                                location: loc,
                                repo: repo_slug.map(str::to_string),
                            });
                        }
                    }
                }
                current_line = current_line.saturating_add(1);
            }
        }
        findings
    }

    pub fn check_pr(
        &self,
        scope: &ResolvedScope,
        pr_number: u64,
        title: &str,
        body: &str,
        repo_slug: Option<&str>,
    ) -> Vec<Finding> {
        let mut findings = self.check_text(
            scope,
            Target::Pr,
            title,
            &format!("PR#{pr_number}:title"),
            repo_slug,
        );
        findings.extend(self.check_text(
            scope,
            Target::Pr,
            body,
            &format!("PR#{pr_number}:body"),
            repo_slug,
        ));
        findings
    }
}

pub fn default_rules_path() -> Option<PathBuf> {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("commitguard/rules.json"));
    }
    env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/commitguard/rules.json"))
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    if path == "~"
        && let Some(home) = env::var_os("HOME")
    {
        return PathBuf::from(home);
    }
    PathBuf::from(path)
}

fn normalize_dir_string(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    s.trim_end_matches('/').to_string()
}

/// Normalize remote URLs such as:
/// - `https://github.com/org/repo.git` -> `github.com/org/repo`
/// - `git@github.com:org/repo.git` -> `github.com/org/repo`
/// - `ssh://git@gitlab.corp.example:2222/team/app.git` -> `gitlab.corp.example/team/app`
pub fn normalize_remote_url(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    for scheme in ["https://", "http://", "ssh://", "git://", "file://"] {
        if let Some(rest) = s.strip_prefix(scheme) {
            s = rest.to_string();
            break;
        }
    }
    if let Some(at) = s.find('@') {
        let before_slash = s.find('/').unwrap_or(s.len());
        let before_colon = s.find(':').unwrap_or(s.len());
        if at < before_slash && at < before_colon {
            s = s[at + 1..].to_string();
        }
    }
    // Strip optional `:port/` or convert SCP-style `host:path` to `host/path`
    if let Some(colon) = s.find(':') {
        let slash = s.find('/').unwrap_or(s.len());
        if colon < slash {
            let after_colon = &s[colon + 1..];
            if let Some(next_slash) = after_colon.find('/')
                && after_colon[..next_slash]
                    .bytes()
                    .all(|b| b.is_ascii_digit())
            {
                s = format!("{}{}", &s[..colon], &after_colon[next_slash..]);
            } else {
                s = format!("{}/{}", &s[..colon], after_colon);
            }
        }
    }
    while s.ends_with('/') {
        s.pop();
    }
    if let Some(stripped) = s.strip_suffix(".git") {
        s = stripped.to_string();
    }
    s
}

pub fn normalize_repo_slug(raw: &str) -> String {
    normalize_remote_url(raw)
}

/// Discover configured push/fetch remote URLs in the current Git repository.
pub fn repo_remotes(git: &Path) -> Vec<String> {
    let Ok(out) = util::capture(
        git,
        &["remote".into(), "-v".into()],
        None,
        Duration::from_secs(10),
    ) else {
        return Vec::new();
    };
    if out.code != 0 {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut urls = BTreeSet::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let _name = parts.next();
        if let Some(url) = parts.next() {
            urls.insert(url.to_string());
        }
    }
    urls.into_iter().collect()
}

pub fn repo_root(git: &Path) -> Option<PathBuf> {
    let out = util::capture(
        git,
        &["rev-parse".into(), "--show-toplevel".into()],
        None,
        Duration::from_secs(10),
    )
    .ok()?;
    if out.code != 0 {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

/// Format findings into a redacted error string (never reveals matched sensitive text).
pub fn format_findings_error(findings: &[Finding]) -> String {
    let preview: Vec<String> = findings.iter().take(5).map(ToString::to_string).collect();
    if findings.len() > 5 {
        format!(
            "content policy violation ({} findings): {}; ... (+{} more)",
            findings.len(),
            preview.join("; "),
            findings.len() - 5
        )
    } else {
        format!(
            "content policy violation ({} findings): {}",
            findings.len(),
            preview.join("; ")
        )
    }
}

/// Glob matcher supporting `*` (non-slash), `**` (any path segments), and `?` (single non-slash).
/// What follows `**/` starts a path segment, so `**/main` matches `main` and `a/main` but not `domain`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut memo = vec![vec![None; t.len() + 1]; p.len() + 1];
    glob_dp(&p, &t, 0, 0, &mut memo)
}

fn glob_dp(p: &[char], t: &[char], pi: usize, ti: usize, memo: &mut [Vec<Option<bool>>]) -> bool {
    if let Some(cached) = memo[pi][ti] {
        return cached;
    }
    let ans = if pi == p.len() {
        ti == t.len()
    } else if p[pi] == '*' && pi + 1 < p.len() && p[pi + 1] == '*' {
        // Handle `**/` matching zero or more directories, ending only at a segment boundary
        if pi + 2 < p.len() && p[pi + 2] == '/' {
            ((ti == 0 || t[ti - 1] == '/') && glob_dp(p, t, pi + 3, ti, memo))
                || (ti < t.len() && glob_dp(p, t, pi, ti + 1, memo))
        } else {
            glob_dp(p, t, pi + 2, ti, memo) || (ti < t.len() && glob_dp(p, t, pi, ti + 1, memo))
        }
    } else if p[pi] == '*' {
        glob_dp(p, t, pi + 1, ti, memo)
            || (ti < t.len() && t[ti] != '/' && glob_dp(p, t, pi, ti + 1, memo))
    } else if p[pi] == '?' {
        ti < t.len() && t[ti] != '/' && glob_dp(p, t, pi + 1, ti + 1, memo)
    } else {
        ti < t.len() && p[pi] == t[ti] && glob_dp(p, t, pi + 1, ti + 1, memo)
    };
    memo[pi][ti] = Some(ans);
    ans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_policy() -> Policy {
        let json = r#"{
          "schema_version": 1,
          "scopes": [
            {
              "name": "personal-github",
              "remotes": ["github.com/tester/*", "github.com/myorg/*"],
              "identity": "gh",
              "rules": ["no-work-identity", "no-work-domain", "no-work-files"]
            },
            {
              "name": "work-gitlab",
              "remotes": ["gitlab.corp.example/**"],
              "gitdirs": ["~/Developer/work"],
              "identity": "passthrough",
              "rules": []
            }
          ],
          "rules": [
            {
              "id": "no-work-identity",
              "targets": ["author", "committer", "message", "diff", "pr"],
              "patterns": [
                { "literal": "alice@corp.example", "case_insensitive": true },
                { "regex": "\\bAlice\\s+Smith\\b", "case_insensitive": true },
                { "literal": "asmith", "case_insensitive": true }
              ],
              "allow_paths": ["**/fixtures/**"]
            },
            {
              "id": "no-work-domain",
              "targets": ["message", "diff", "pr"],
              "patterns": [
                { "literal": "corp.example", "case_insensitive": true }
              ],
              "allow_repos": ["tester/public-api-client"]
            },
            {
              "id": "no-work-files",
              "targets": ["path"],
              "patterns": [
                { "glob": ".pr_agent.toml" },
                { "glob": "**/.env.corp" }
              ]
            }
          ]
        }"#;
        Policy::parse_json(json.as_bytes()).unwrap()
    }

    #[test]
    fn normalizes_remote_urls() {
        assert_eq!(
            normalize_remote_url("https://github.com/myorg/repo.git"),
            "github.com/myorg/repo"
        );
        assert_eq!(
            normalize_remote_url("git@gitlab.corp.example:team/service.git"),
            "gitlab.corp.example/team/service"
        );
        assert_eq!(
            normalize_remote_url("ssh://git@gitlab.corp.example:2222/team/service.git"),
            "gitlab.corp.example/team/service"
        );
    }

    #[test]
    fn glob_matches_paths_and_remotes() {
        assert!(glob_match("github.com/myorg/*", "github.com/myorg/repo"));
        assert!(!glob_match("github.com/myorg/*", "github.com/other/repo"));
        assert!(glob_match("**/fixtures/**", "tests/fixtures/song.json"));
        assert!(glob_match("**/fixtures/**", "fixtures/song.json"));
        assert!(glob_match(".pr_agent.toml", ".pr_agent.toml"));
        assert!(glob_match("**/.env.corp", "deploy/.env.corp"));
    }

    #[test]
    fn glob_double_star_slash_matches_only_at_segment_boundaries() {
        for (pattern, matching, other) in [
            (
                "**/main",
                &["main", "a/main", "a/b/main"][..],
                &["domain", "a/domain", "a/b/domain", "main/a", "mainline"][..],
            ),
            (
                "a/**/main",
                &["a/main", "a/b/main", "a/b/c/main"],
                &["a/domain", "a/b/domain", "amain", "b/main"],
            ),
            ("**/a/**/b", &["a/b", "x/a/y/b"], &["xa/b", "a/xb"]),
            ("rel**/main", &["rel/main", "release/x/main"], &["relmain"]),
            ("**/*", &["main", "a/b"], &[]),
        ] {
            for text in matching {
                assert!(glob_match(pattern, text), "{pattern} vs {text}");
            }
            for text in other {
                assert!(!glob_match(pattern, text), "{pattern} vs {text}");
            }
        }
    }

    #[test]
    fn resolves_scopes_with_remote_priority_over_work_dir() {
        let policy = sample_policy();
        let personal = policy.resolve_scope(
            &["https://github.com/myorg/tool.git".into()],
            Some(Path::new("/tmp/work/tool")),
        );
        assert_eq!(personal.scope_name.as_deref(), Some("personal-github"));
        assert_eq!(personal.identity, IdentityMode::Gh);
        assert_eq!(personal.rule_ids.len(), 3);

        let work = policy.resolve_scope(&["git@gitlab.corp.example:team/app.git".into()], None);
        assert_eq!(work.scope_name.as_deref(), Some("work-gitlab"));
        assert_eq!(work.identity, IdentityMode::Passthrough);
        assert!(work.rule_ids.is_empty());
    }

    #[test]
    fn catches_diff_paths_and_redacts_values() {
        let policy = sample_policy();
        let scope = policy.resolve_scope(&["https://github.com/tester/demo.git".into()], None);
        let diff = "\
diff --git a/.pr_agent.toml b/.pr_agent.toml
new file mode 100644
--- /dev/null
+++ b/.pr_agent.toml
@@ -0,0 +1,2 @@
+[gitlab]
+url = \"https://gitlab.corp.example\"
diff --git a/src/App.swift b/src/App.swift
--- a/src/App.swift
+++ b/src/App.swift
@@ -1,0 +1,2 @@
+// Created by Alice Smith on 2026/01/01.
+let ok = true
diff --git a/tests/fixtures/songs.json b/tests/fixtures/songs.json
--- /dev/null
+++ b/tests/fixtures/songs.json
@@ -0,0 +1 @@
+{\"song\": \"Song by Alice Smith\"}
";
        let findings = policy.check_unified_diff(&scope, diff, "", Some("tester/demo"));
        assert_eq!(findings.len(), 3);
        let err = format_findings_error(&findings);
        assert!(err.contains("no-work-files"));
        assert!(err.contains("no-work-domain"));
        assert!(err.contains("no-work-identity"));
        assert!(err.contains(".pr_agent.toml"));
        assert!(err.contains("src/App.swift:1"));
        // Fixture path is exempted!
        assert!(!err.contains("songs.json"));
        // Sensitive matched strings are NEVER printed!
        assert!(!err.contains("Alice Smith"));
        assert!(!err.contains("corp.example"));
    }

    #[test]
    fn allow_repos_exempts_domain_but_still_blocks_identity() {
        let policy = sample_policy();
        let scope = policy.resolve_scope(
            &["https://github.com/tester/public-api-client.git".into()],
            None,
        );
        let diff = "\
diff --git a/src/client.ts b/src/client.ts
--- /dev/null
+++ b/src/client.ts
@@ -0,0 +1,2 @@
+const WS = \"wss://api.corp.example\";
+const AUTHOR = \"asmith\";
";
        let findings =
            policy.check_unified_diff(&scope, diff, "", Some("tester/public-api-client"));
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].rule_id, "no-work-identity");
        assert_eq!(findings[0].location, "src/client.ts:2");
    }

    #[test]
    fn rejects_invalid_rules_explicitly() {
        assert!(Policy::parse_json(br#"{"schema_version": 2}"#).is_err());
        assert!(Policy::parse_json(br#"{"schema_version": 1, "unknown": true}"#).is_err());
        assert!(
            Policy::parse_json(
                br#"{"schema_version": 1, "scopes": [{"name": "s", "remotes": ["*"], "rules": ["missing"]}]}"#
            )
            .is_err()
        );
        assert!(
            Policy::parse_json(
                br#"{"schema_version": 1, "rules": [{"id": "r", "targets": ["diff"], "patterns": [{"literal": "a", "regex": "b"}]}]}"#
            )
            .is_err()
        );
    }

    #[test]
    fn scope_protected_branches_distinguish_absent_from_empty() {
        let parse = |field: &str| {
            Policy::parse_json(
                format!(
                    r#"{{"schema_version":1,"scopes":[{{"name":"s","remotes":["github.com/org/*"]{field}}}]}}"#
                )
                .as_bytes(),
            )
        };
        for (field, expected) in [
            ("", None),
            (r#","protected_branches":null"#, None),
            (r#","protected_branches":[]"#, Some(vec![])),
            (
                r#","protected_branches":["trunk","release/*"]"#,
                Some(vec!["trunk".to_string(), "release/*".to_string()]),
            ),
        ] {
            let policy = parse(field).unwrap();
            let hit = policy.resolve_scope(&["git@github.com:org/app.git".into()], None);
            assert_eq!(hit.protected_branches, expected, "{field}");
            // An unmatched repository always falls back to the guard configuration.
            let miss = policy.resolve_scope(&["git@github.com:other/app.git".into()], None);
            assert_eq!(miss.protected_branches, None, "{field}");
        }
        for invalid in [r#"["refs/heads/main"]"#, r#"["ok",""]"#, r#"["a b"]"#] {
            let error = parse(&format!(r#","protected_branches":{invalid}"#)).unwrap_err();
            assert!(
                error.contains("scope 's'") && error.contains("invalid protected_branches["),
                "{error}"
            );
        }
        assert!(parse(r#","protected_branches":"main""#).is_err());
    }
}
