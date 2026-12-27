//! Fresh human identity and raw Git object/live outgoing-history checks.
use crate::{
    Config, Identity, Result,
    checks::{self, Checks, Expected},
    policy,
    rules::{IdentityMode, Policy},
    util,
};
use regex::Regex;
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

#[derive(Clone)]
pub struct Tools {
    pub git: PathBuf,
    pub gh: PathBuf,
}
pub fn tools(cfg: Option<&Config>) -> Result<Tools> {
    if let Some(cfg) = cfg {
        Ok(Tools {
            git: cfg.git.clone(),
            gh: cfg.gh.clone(),
        })
    } else {
        Ok(Tools {
            git: util::find_tool("git")?,
            gh: util::find_tool("gh")?,
        })
    }
}
pub fn query(git: &Path, args: &[String], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let output = util::capture(git, args, input, Duration::from_secs(60))?;
    if output.code != 0 {
        return Err("cannot inspect Git state safely".into());
    }
    Ok(output.stdout)
}
pub fn text(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| "Git/authentication output is not UTF-8".into())
}
pub fn git_text(git: &Path, args: &[&str]) -> Result<String> {
    Ok(text(&query(
        git,
        &args.iter().map(|v| v.to_string()).collect::<Vec<_>>(),
        None,
    )?)?
    .trim()
    .to_string())
}
pub fn oid_valid(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn account(tools: &Tools) -> Result<Identity> {
    crate::auth::account(tools)
}
pub fn strict_account(tools: &Tools) -> Result<Identity> {
    crate::auth::strict_account(tools)
}
pub fn decode_account(bytes: &[u8]) -> Result<Identity> {
    let user: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| "invalid gh authentication response")?;
    if user.get("type").and_then(|v| v.as_str()) != Some("User") {
        return Err("gh authentication must identify a human User".into());
    }
    let login = user
        .get("login")
        .and_then(|v| v.as_str())
        .ok_or("invalid gh login")?;
    if login.is_empty()
        || login.len() > 39
        || !login.as_bytes()[0].is_ascii_alphanumeric()
        || !login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("invalid gh login".into());
    }
    let id = user
        .get("id")
        .and_then(|v| v.as_u64())
        .filter(|id| *id > 0 && *id <= 9_007_199_254_740_991)
        .ok_or("invalid gh user ID")?;
    Ok(Identity {
        login: login.into(),
        email: format!("{id}+{login}@users.noreply.github.com"),
    })
}
pub fn check_ident(value: &str, identity: &Identity, label: &str) -> Result<()> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let capture = RE
        .get_or_init(|| Regex::new(r"^(.*?) <([^<>]+)> [0-9]+ [+-][0-9]{4}$").unwrap())
        .captures(value)
        .ok_or_else(|| format!("invalid {label} identity"))?;
    if capture.get(1).map(|v| v.as_str()) != Some(identity.login.as_str())
        || capture.get(2).map(|v| v.as_str()) != Some(identity.email.as_str())
    {
        return Err(format!("{label} must match fresh human gh identity"));
    }
    Ok(())
}
pub fn check_effective(git: &Path, identity: &Identity, both: bool) -> Result<()> {
    for label in if both { &['A', 'C'][..] } else { &['C'][..] } {
        let field = if *label == 'A' {
            "GIT_AUTHOR_IDENT"
        } else {
            "GIT_COMMITTER_IDENT"
        };
        check_ident(&git_text(git, &["var", field])?, identity, field)?;
    }
    Ok(())
}
pub fn resolve_commit(git: &Path, reference: &str) -> Result<Option<String>> {
    let output = util::capture(
        git,
        &[
            "rev-parse".into(),
            "--verify".into(),
            "--end-of-options".into(),
            format!("{reference}^{{commit}}"),
        ],
        None,
        Duration::from_secs(15),
    )?;
    if output.code != 0 {
        return Ok(None);
    }
    let oid = text(&output.stdout)?.trim();
    if !oid_valid(oid) {
        return Err("invalid resolved commit identifier".into());
    }
    Ok(Some(oid.into()))
}
pub fn validate_message_with_git(git: &Path, bytes: &[u8], identity: &Identity) -> Result<()> {
    policy::validate_message(bytes, identity)?;
    validate_trailers_with_git(git, bytes, identity)
}
pub fn validate_trailers_with_git(git: &Path, bytes: &[u8], identity: &Identity) -> Result<()> {
    policy::validate_attribution(bytes, identity)?;
    let parsed = query(
        git,
        &[
            "-c",
            "trailer.separators=:",
            "-c",
            "trailer.co-authored-by.key=Co-authored-by",
            "-c",
            "trailer.signed-off-by.key=Signed-off-by",
            "interpret-trailers",
            "--parse",
        ]
        .map(str::to_string),
        Some(bytes),
    )?;
    policy::validate_attribution(&parsed, identity)
}
pub fn validate_commit_bytes(oid: &str, bytes: &[u8], identity: &Identity) -> Result<()> {
    let raw = text(bytes)?;
    let (headers, message) = raw.split_once("\n\n").ok_or("malformed raw commit")?;
    if headers.contains(['\r', '\0']) {
        return Err(format!("malformed raw commit headers in {oid}"));
    }
    crate::provenance::header_origin(headers).map_err(|error| format!("{error} in {oid}"))?;
    for line in headers.lines() {
        let key = line.split(' ').next().unwrap_or_default();
        if ["encoding", "gpgsig", "gpgsig-sha256"].contains(&key) {
            return Err(format!("unsupported encoding or signature in {oid}"));
        }
    }
    for label in ["author", "committer"] {
        let prefix = format!("{label} ");
        let entries = headers
            .lines()
            .filter(|line| line.split(' ').next() == Some(label))
            .collect::<Vec<_>>();
        if entries.len() != 1 {
            return Err(format!("missing or duplicate {label} in {oid}"));
        }
        let value = entries[0]
            .strip_prefix(&prefix)
            .ok_or_else(|| format!("malformed {label} in {oid}"))?;
        check_ident(value, identity, label).map_err(|_| format!("{label} mismatch in {oid}"))?;
    }
    policy::validate_message(message.as_bytes(), identity)
        .map_err(|error| format!("{oid}: {error}"))
}
pub fn validate_commit(git: &Path, oid: &str, identity: &Identity) -> Result<()> {
    if !oid_valid(oid) {
        return Err("invalid commit identifier".into());
    }
    let raw = query(git, &["cat-file".into(), "commit".into(), oid.into()], None)?;
    validate_commit_bytes(oid, &raw, identity)?;
    let (_, message) = text(&raw)?
        .split_once("\n\n")
        .ok_or("malformed raw commit")?;
    validate_trailers_with_git(git, message.as_bytes(), identity)
        .map_err(|error| format!("{oid}: {error}"))
}
pub fn history_safety(git: &Path) -> Result<()> {
    if git_text(git, &["rev-parse", "--is-shallow-repository"])? == "true" {
        return Err("shallow history cannot be checked; fetch --unshallow".into());
    }
    if Path::new(&git_text(git, &["rev-parse", "--git-path", "info/grafts"])?).exists() {
        return Err("grafted history cannot be safely checked".into());
    }
    Ok(())
}
#[derive(Serialize, Clone)]
pub struct Source {
    pub reference: String,
    pub oid: String,
    pub destination: Option<String>,
}
#[derive(Serialize)]
pub struct Outgoing {
    pub checked: Vec<String>,
    pub sources: Vec<Source>,
    pub destinations: usize,
}
fn check_ref(git: &Path, reference: &str) -> Result<bool> {
    if !reference.starts_with("refs/") {
        return Ok(false);
    }
    Ok(util::capture(
        git,
        &["check-ref-format".into(), reference.into()],
        None,
        Duration::from_secs(15),
    )?
    .code
        == 0)
}
/// One structurally valid update line from Git's `pre-push` input, deletions included.
pub struct PrePushLine {
    pub reference: String,
    pub oid: String,
    pub destination: String,
    pub old: String,
}
impl PrePushLine {
    pub fn is_deletion(&self) -> bool {
        zero_oid(&self.oid)
    }
}
fn zero_oid(oid: &str) -> bool {
    oid.bytes().all(|b| b == b'0')
}
/// Checks only the shape of the input; no object has to exist locally.
pub fn parse_pre_push_lines(git: &Path, payload: &[u8]) -> Result<Vec<PrePushLine>> {
    let mut lines = Vec::new();
    let mut destinations = BTreeSet::new();
    for line in text(payload)?.split_terminator('\n') {
        let fields: Vec<_> = line.split(' ').collect();
        if fields.len() != 4 {
            return Err("malformed pre-push update".into());
        }
        let (reference, oid, destination, old) = (fields[0], fields[1], fields[2], fields[3]);
        if !oid_valid(oid)
            || !oid_valid(old)
            || oid.len() != old.len()
            || !check_ref(git, destination)?
            || !destinations.insert(destination)
        {
            return Err("malformed pre-push ref/OID update".into());
        }
        if zero_oid(oid) != (reference == "(delete)") {
            return Err("invalid pre-push deletion".into());
        }
        lines.push(PrePushLine {
            reference: reference.into(),
            oid: oid.into(),
            destination: destination.into(),
            old: old.into(),
        });
    }
    Ok(lines)
}
/// The short branch name when `destination` is a branch covered by `patterns` (case-sensitive names or globs).
pub fn matching_protected_branch<'a>(destination: &'a str, patterns: &[String]) -> Option<&'a str> {
    let branch = destination.strip_prefix("refs/heads/")?;
    patterns
        .iter()
        .any(|pattern| crate::rules::glob_match(pattern, branch))
        .then_some(branch)
}
/// Refuses the whole push when any line updates, creates or deletes a protected branch.
pub fn check_protected_branches(lines: &[PrePushLine], patterns: &[String]) -> Result<()> {
    let mut blocked: Vec<&str> = Vec::new();
    let (mut pushes, mut deletions) = (false, false);
    for line in lines {
        let Some(branch) = matching_protected_branch(&line.destination, patterns) else {
            continue;
        };
        if line.is_deletion() {
            deletions = true;
        } else {
            pushes = true;
        }
        if !blocked.contains(&branch) {
            blocked.push(branch);
        }
    }
    if blocked.is_empty() {
        return Ok(());
    }
    let noun = if blocked.len() == 1 {
        "branch"
    } else {
        "branches"
    };
    let names = blocked
        .iter()
        .map(|branch| format!("'{branch}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let (action, advice) = match (pushes, deletions) {
        (true, true) => (
            "direct push/deletion of",
            "create a feature/fix branch and open a Pull Request instead",
        ),
        (false, _) => (
            "deleting",
            "protected branches cannot be deleted via direct push",
        ),
        (true, false) => (
            "direct push to",
            "create a feature/fix branch and open a Pull Request instead",
        ),
    };
    Err(format!(
        "{action} protected {noun} {names} is blocked; {advice}"
    ))
}
pub fn pre_push_sources_from_lines(git: &Path, lines: &[PrePushLine]) -> Result<Vec<Source>> {
    let mut sources = Vec::new();
    for line in lines.iter().filter(|line| !line.is_deletion()) {
        let (reference, oid) = (line.reference.as_str(), line.oid.as_str());
        // Git can pass a rev-expression such as HEAD~1 as the source label.
        // The immutable supplied OID remains authoritative; never resolve this
        // label during validation, because its ref may already have moved.
        if reference.is_empty()
            || reference.starts_with('-')
            || reference
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err("invalid pre-push source label".into());
        }
        if oid_valid(reference) && reference != oid {
            return Err("pre-push source identifier mismatch".into());
        }
        if !zero_oid(&line.old) && resolve_commit(git, &line.old)?.is_none() {
            return Err("remote base missing locally; fetch before pushing".into());
        }
        // Peel the immutable object Git supplied, not a concurrently moved ref.
        resolve_commit(git, oid)?.ok_or("pushed sources must peel to commits")?;
        sources.push(Source {
            reference: reference.into(),
            oid: oid.into(),
            destination: Some(line.destination.clone()),
        });
    }
    Ok(sources)
}
pub fn pre_push_sources(git: &Path, payload: &[u8]) -> Result<Vec<Source>> {
    pre_push_sources_from_lines(git, &parse_pre_push_lines(git, payload)?)
}
pub fn outgoing_at(git: &Path, urls: &[String], sources: Vec<Source>) -> Result<Outgoing> {
    history_safety(git)?;
    if urls.is_empty()
        || urls
            .iter()
            .any(|url| url.is_empty() || url.contains(['\r', '\n', '\0']))
    {
        return Err("push destination is unresolved".into());
    }
    let revisions = sources
        .iter()
        .map(|source| {
            resolve_commit(git, &source.oid)?
                .ok_or_else(|| "pushed source must peel to a commit".to_string())
        })
        .collect::<Result<Vec<_>>>()?;
    let mut commits = BTreeSet::new();
    for url in urls {
        let advertised = query(
            git,
            &[
                "ls-remote".into(),
                "--refs".into(),
                "--".into(),
                url.clone(),
            ],
            None,
        )?;
        let mut excluded = BTreeSet::new();
        for line in text(&advertised)?.lines() {
            let Some((oid, reference)) = line.split_once('\t') else {
                return Err("malformed live ref advertisement".into());
            };
            if !oid_valid(oid) || !check_ref(git, reference)? {
                return Err("malformed live ref advertisement".into());
            }
            if let Some(known) = resolve_commit(git, oid)? {
                excluded.insert(known);
            }
            // Unknown remote tips cannot excuse history; never trust tracking refs.
        }
        if revisions.is_empty() {
            continue;
        }
        let mut traversal = revisions.join("\n");
        traversal.push('\n');
        for oid in excluded {
            traversal.push('^');
            traversal.push_str(&oid);
            traversal.push('\n');
        }
        let listed = query(
            git,
            &["rev-list".into(), "--stdin".into()],
            Some(traversal.as_bytes()),
        )?;
        for oid in text(&listed)?.lines() {
            if !oid_valid(oid) {
                return Err("invalid outgoing commit identifier".into());
            }
            commits.insert(oid.into());
        }
    }
    Ok(Outgoing {
        checked: commits.into_iter().collect(),
        sources,
        destinations: urls.len(),
    })
}
pub fn validate_pre_push(cfg: &Config, args: &[String], payload: &[u8]) -> Result<()> {
    if args.len() != 2 {
        return Err("pre-push requires remote name and exact destination URL".into());
    }
    let tools = tools(Some(cfg))?;
    let policy = Policy::load_optional(None, None)?;
    let url = &args[1];
    // The policy above may come from the environment of this one command, so the protected list is taken only
    // from the user's rules file or the guard configuration.
    let protected_branches = Policy::load_user_file()?
        .and_then(|policy| {
            let root = crate::rules::repo_root(&tools.git);
            policy
                .resolve_scope(std::slice::from_ref(url), root.as_deref())
                .protected_branches
        })
        .unwrap_or_else(|| cfg.protected_branches.clone());
    // Decided from the ref names alone, before any account, network or object lookup, so it also covers
    // passthrough scopes and works offline.
    let lines = parse_pre_push_lines(&tools.git, payload)?;
    check_protected_branches(&lines, &protected_branches)?;
    let checks = Checks::of_destination(&tools, policy.as_ref(), url, IdentityMode::Auto)?;
    if checks.is_empty() {
        return Ok(());
    }
    let report = outgoing_at(
        &tools.git,
        std::slice::from_ref(url),
        pre_push_sources_from_lines(&tools.git, &lines)?,
    )?;
    let expected = checks.expected(|| strict_account(&tools))?;
    for oid in &report.checked {
        checks::check_commit(&tools.git, oid, &expected)?;
    }
    checks.check_content(&tools.git, &report.checked)
}
/// Checks the outgoing commits of every destination against that destination's own scope, like one `pre-push` hook
/// run per URL. `sources` receives whether any destination is checked at all.
fn check_destinations(
    tools: &Tools,
    policy: Option<&Policy>,
    urls: &[String],
    sources: impl FnOnce(bool) -> Result<Vec<Source>>,
) -> Result<(Outgoing, Vec<Expected>)> {
    if urls.is_empty() {
        return Err("push destination is unresolved".into());
    }
    let destinations = urls
        .iter()
        .map(|url| Checks::of_destination(tools, policy, url, WITHOUT_POLICY))
        .collect::<Result<Vec<_>>>()?;
    // The gh account is verified online, once for all destinations that need it.
    let mut verified: Option<Identity> = None;
    let mut expected = Vec::new();
    for checks in &destinations {
        expected.push(checks.expected(|| {
            if verified.is_none() {
                verified = Some(strict_account(tools)?);
            }
            verified
                .clone()
                .ok_or_else(|| "gh identity unavailable".into())
        })?);
    }
    let sources = sources(destinations.iter().any(|checks| !checks.is_empty()))?;
    let mut outgoing = Vec::new();
    for (checks, url) in destinations.iter().zip(urls) {
        outgoing.push(if checks.is_empty() {
            Vec::new()
        } else {
            outgoing_at(&tools.git, std::slice::from_ref(url), sources.clone())?.checked
        });
    }
    for ((checks, expected), oids) in destinations.iter().zip(&expected).zip(&outgoing) {
        for oid in oids {
            checks::check_commit(&tools.git, oid, expected)?;
        }
        checks.check_content(&tools.git, oids)?;
    }
    let checked: BTreeSet<String> = outgoing.into_iter().flatten().collect();
    Ok((
        Outgoing {
            checked: checked.into_iter().collect(),
            sources,
            destinations: urls.len(),
        },
        expected,
    ))
}
/// The identity the report names: `null` when none was checked, and a list only when push destinations are checked
/// against different accounts.
fn reported_identity(expected: &[Expected]) -> serde_json::Value {
    let mut distinct = Vec::new();
    for identity in expected.iter().filter_map(Expected::json) {
        if !distinct.contains(&identity) {
            distinct.push(identity);
        }
    }
    match distinct.len() {
        0 => serde_json::Value::Null,
        1 => distinct.remove(0),
        _ => distinct.into(),
    }
}
/// Without a rules file the standalone commands keep checking the `gh` account, whatever the repository's host.
const WITHOUT_POLICY: IdentityMode = IdentityMode::Gh;

pub fn check(mode: &str, args: &[String], cfg: Option<&Config>) -> Result<()> {
    let tools = tools(cfg)?;
    if mode == "account" || mode == "identity" {
        let identity = account(&tools)?;
        if !args.is_empty() {
            return Err("identity/account take no arguments".into());
        }
        if mode == "identity" {
            check_effective(&tools.git, &identity, true)?;
        }
        println!(
            "{}",
            serde_json::to_string(&identity).map_err(|_| "cannot serialize identity")?
        );
        return Ok(());
    }
    let policy = Policy::load_optional(None, None)?;
    let policy = policy.as_ref();
    let mut report = Outgoing {
        checked: Vec::new(),
        sources: Vec::new(),
        destinations: 0,
    };
    let expected = match mode {
        "message" => {
            let (clean, path) = match args {
                [flag, path] if flag == "--clean" => (true, Path::new(path)),
                [path] => (false, Path::new(path)),
                _ => return Err("message requires one file or --clean FILE".into()),
            };
            let checks = Checks::of_repository(&tools, policy, WITHOUT_POLICY)?;
            let expected = checks.expected(|| account(&tools))?;
            let read = || fs::read(path).map_err(|_| "cannot read message file");
            match &expected {
                Expected::Gh(identity) if clean => {
                    check_effective(&tools.git, identity, true)?;
                    crate::hooks::clean_message(&tools.git, path, identity)?;
                }
                Expected::Gh(identity) => {
                    validate_message_with_git(&tools.git, &read()?, identity)?;
                }
                // Like the hooks: no message policy outside gh, so --clean leaves the file as it is.
                Expected::Gitlab(email) if clean => {
                    crate::gitlab::check_effective(&tools.git, email, true)?;
                }
                Expected::Gitlab(_) | Expected::Unchecked => {}
            }
            checks.check_message(&read()?, "message")?;
            report.checked.push("candidate".into());
            vec![expected]
        }
        "commits" => {
            if args.is_empty() {
                return Err("commits requires explicit source refs".into());
            }
            let checks = Checks::of_repository(&tools, policy, WITHOUT_POLICY)?;
            let expected = checks.expected(|| account(&tools))?;
            for reference in args {
                let oid = resolve_commit(&tools.git, reference)?.ok_or("source is not a commit")?;
                checks::check_commit(&tools.git, &oid, &expected)?;
                report.checked.push(oid);
            }
            checks.check_content(&tools.git, &report.checked)?;
            vec![expected]
        }
        "push" => {
            if args.len() < 2 || args[0].starts_with('-') {
                return Err("push requires a destination and explicit source refs".into());
            }
            let named = util::capture(
                &tools.git,
                &[
                    "remote".into(),
                    "get-url".into(),
                    "--push".into(),
                    "--all".into(),
                    args[0].clone(),
                ],
                None,
                Duration::from_secs(15),
            )?;
            let urls: Vec<String> = if named.code == 0 {
                text(&named.stdout)?.lines().map(str::to_string).collect()
            } else {
                vec![args[0].clone()]
            };
            let expected;
            (report, expected) = check_destinations(&tools, policy, &urls, |_| {
                args[1..]
                    .iter()
                    .map(|reference| {
                        Ok(Source {
                            reference: reference.clone(),
                            oid: resolve_commit(&tools.git, reference)?
                                .ok_or("source is not a commit")?,
                            destination: None,
                        })
                    })
                    .collect()
            })?;
            expected
        }
        "pre-push" => {
            if args.len() != 1 {
                return Err("pre-push requires exact destination URL".into());
            }
            let mut payload = Vec::new();
            io::stdin()
                .read_to_end(&mut payload)
                .map_err(|_| "cannot read pre-push updates")?;
            let expected;
            (report, expected) = check_destinations(&tools, policy, args, |checked| {
                // An unchecked destination does not inspect the updates; protected branches are the hook's concern.
                if checked {
                    pre_push_sources(&tools.git, &payload)
                } else {
                    Ok(Vec::new())
                }
            })?;
            expected
        }
        _ => return Err("unknown native checker mode".into()),
    };
    println!(
        "{}",
        serde_json::json!({"valid":true,"identity":reported_identity(&expected),"checked":report.checked,"sources":report.sources,"destinations":report.destinations})
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reported_identity_is_a_list_only_for_different_accounts() {
        let gh = || {
            Expected::Gh(Identity {
                login: "tester".into(),
                email: "44+tester@users.noreply.github.com".into(),
            })
        };
        let gitlab = || Expected::Gitlab("alice@corp.example".into());
        let gh_json =
            serde_json::json!({"login":"tester","email":"44+tester@users.noreply.github.com"});
        let gitlab_json = serde_json::json!({"email":"alice@corp.example"});
        assert!(reported_identity(&[]).is_null());
        assert!(reported_identity(&[Expected::Unchecked]).is_null());
        assert_eq!(reported_identity(&[gh(), gh()]), gh_json);
        assert_eq!(
            reported_identity(&[Expected::Unchecked, gitlab()]),
            gitlab_json
        );
        assert_eq!(
            reported_identity(&[gitlab(), gh(), gitlab()]),
            serde_json::json!([gitlab_json, gh_json])
        );
    }
    #[test]
    fn raw_identity_and_header_validation() {
        let identity = Identity {
            login: "tester".into(),
            email: "44+tester@users.noreply.github.com".into(),
        };
        let good = "tree abc\nauthor tester <44+tester@users.noreply.github.com> 123 +0000\ncommitter tester <44+tester@users.noreply.github.com> 124 +0000\n\nfix: change\n";
        assert!(validate_commit_bytes("fixture", good.as_bytes(), &identity).is_ok());
        for bad in [
            good.replace("committer tester", "committer Other"),
            good.replace("\n\n", "\nencoding UTF-8\n\n"),
            good.replace("\n\n", "\ngpgsig fixture\n\n"),
            good.replace(
                "\n\n",
                "\nauthor tester <44+tester@users.noreply.github.com> 123 +0000\n\n",
            ),
            good.replace("\n\n", "\nauthor\n\n"),
        ] {
            assert!(validate_commit_bytes("fixture", bad.as_bytes(), &identity).is_err());
        }
    }
    #[test]
    fn raw_identity_whitespace_is_not_normalized() {
        let identity = Identity {
            login: "tester".into(),
            email: "44+tester@users.noreply.github.com".into(),
        };
        let value = "tester <44+tester@users.noreply.github.com> 123 +0000";
        assert!(check_ident(value, &identity, "author").is_ok());
        for invalid in [
            format!(" {value}"),
            format!("{value} "),
            format!("{value}\r"),
        ] {
            assert!(check_ident(&invalid, &identity, "author").is_err());
        }
        let raw = format!("tree abc\r\nauthor {value}\r\ncommitter {value}\r\n\nfix: valid\n");
        assert!(validate_commit_bytes("fixture", raw.as_bytes(), &identity).is_err());
    }
    #[cfg(unix)]
    fn test_git() -> PathBuf {
        std::env::var_os("TEST_REAL_GIT").map_or_else(|| "/usr/bin/git".into(), PathBuf::from)
    }
    fn push_line(destination: &str) -> PrePushLine {
        PrePushLine {
            reference: "refs/heads/feat".into(),
            oid: "a".repeat(40),
            destination: destination.into(),
            old: "0".repeat(40),
        }
    }
    fn delete_line(destination: &str) -> PrePushLine {
        PrePushLine {
            reference: "(delete)".into(),
            oid: "0".repeat(40),
            destination: destination.into(),
            old: "b".repeat(40),
        }
    }
    #[test]
    fn protected_branch_matching_is_exact_glob_and_heads_only() {
        let defaults = crate::default_protected_branches();
        for branch in ["master", "main", "develop"] {
            let destination = format!("refs/heads/{branch}");
            assert_eq!(
                matching_protected_branch(&destination, &defaults),
                Some(branch)
            );
        }
        for destination in [
            "refs/heads/Main",
            "refs/heads/feat/main",
            "refs/heads/main/sub",
            "refs/heads/mainline",
            "refs/heads/refs/heads/main",
            "refs/tags/main",
            "refs/notes/main",
            "refs/remotes/origin/main",
            "main",
        ] {
            assert_eq!(
                matching_protected_branch(destination, &defaults),
                None,
                "{destination}"
            );
        }
        let globs = ["release/*".to_string(), "hotfix/**".to_string()];
        assert_eq!(
            matching_protected_branch("refs/heads/release/v1", &globs),
            Some("release/v1")
        );
        assert_eq!(
            matching_protected_branch("refs/heads/release/v1/rc", &globs),
            None
        );
        assert_eq!(
            matching_protected_branch("refs/heads/hotfix/a/b", &globs),
            Some("hotfix/a/b")
        );
        assert_eq!(matching_protected_branch("refs/heads/main", &globs), None);
        assert_eq!(matching_protected_branch("refs/heads/main", &[]), None);
    }
    #[test]
    fn protected_branch_messages_cover_every_combination() {
        let defaults = crate::default_protected_branches();
        let check = |lines: &[PrePushLine]| check_protected_branches(lines, &defaults);
        assert!(check(&[]).is_ok());
        assert!(check(&[push_line("refs/heads/feat"), delete_line("refs/heads/old")]).is_ok());
        for (lines, expected) in [
            (
                vec![push_line("refs/heads/feat"), push_line("refs/heads/main")],
                "direct push to protected branch 'main' is blocked; create a feature/fix branch and open a Pull Request instead",
            ),
            (
                vec![delete_line("refs/heads/main")],
                "deleting protected branch 'main' is blocked; protected branches cannot be deleted via direct push",
            ),
            (
                vec![
                    push_line("refs/heads/main"),
                    push_line("refs/heads/develop"),
                    push_line("refs/heads/main"),
                ],
                "direct push to protected branches 'main', 'develop' is blocked; create a feature/fix branch and open a Pull Request instead",
            ),
            (
                vec![
                    delete_line("refs/heads/master"),
                    delete_line("refs/heads/main"),
                ],
                "deleting protected branches 'master', 'main' is blocked; protected branches cannot be deleted via direct push",
            ),
            (
                vec![
                    delete_line("refs/heads/develop"),
                    push_line("refs/heads/main"),
                ],
                "direct push/deletion of protected branches 'develop', 'main' is blocked; create a feature/fix branch and open a Pull Request instead",
            ),
        ] {
            assert_eq!(check(&lines).unwrap_err(), expected);
        }
        assert!(check_protected_branches(&[push_line("refs/heads/main")], &[]).is_ok());
    }
    #[cfg(unix)]
    #[test]
    fn pre_push_parsing_keeps_deletions_and_structural_validation() {
        let git = test_git();
        let (a, b, zero) = ("a".repeat(40), "b".repeat(40), "0".repeat(40));
        let parse = |payload: String| parse_pre_push_lines(&git, payload.as_bytes());
        let lines = parse(format!(
            "HEAD~1 {a} refs/heads/feat {zero}\n(delete) {zero} refs/heads/main {b}\n"
        ))
        .unwrap();
        assert_eq!(lines.len(), 2);
        assert!(!lines[0].is_deletion() && lines[1].is_deletion());
        assert_eq!(lines[1].destination, "refs/heads/main");
        // Deletions never become outgoing sources.
        assert!(
            pre_push_sources_from_lines(&git, &lines[1..])
                .unwrap()
                .is_empty()
        );
        assert!(parse(String::new()).unwrap().is_empty());
        let wide = "a".repeat(64);
        assert!(parse(format!("x {wide} refs/heads/x {}\n", "0".repeat(64))).is_ok());
        for malformed in [
            format!("x {a} refs/heads/x\n"),
            format!("x {a} refs/heads/x {zero} extra\n"),
            format!("x {} refs/heads/x {zero}\n", "A".repeat(40)),
            format!("x {wide} refs/heads/x {zero}\n"),
            format!("x {a} main {zero}\n"),
            format!("x {a} refs/heads/a..b {zero}\n"),
            format!("x {a} refs/heads/x {zero}\ny {b} refs/heads/x {zero}\n"),
            format!("x {zero} refs/heads/x {b}\n"),
            format!("(delete) {a} refs/heads/x {b}\n"),
        ] {
            assert!(parse(malformed.clone()).is_err(), "{malformed}");
        }
    }
}
