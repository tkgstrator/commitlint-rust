#![cfg(unix)]
//! The installed `pre-push` hook refuses direct pushes to protected branches.
mod common;
use common::*;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Output,
};

const PR_ADVICE: &str = "create a feature/fix branch and open a Pull Request instead";
/// Any account lookup fails, so only a decision made before it can produce the protected-branch message.
const OFFLINE: [(&str, &str); 1] = [("FIXTURE_GH_FAIL", "1")];
const NO_HOOKS: [&str; 2] = ["-c", "core.hooksPath=/dev/null"];

/// An installed guard, a repository whose own `pre-push` hook records that it ran, and a bare remote.
struct Push {
    f: Fixture,
    repo: PathBuf,
    remote: PathBuf,
    chained: PathBuf,
}
impl Push {
    fn new() -> Self {
        Self::installed(false)
    }
    fn installed(canonical: bool) -> Self {
        let f = Fixture::new();
        accepted(if canonical {
            f.canonical_install(&[])
        } else {
            f.install(&[])
        });
        let repo = f.repo("protected source");
        let remote = f.bare("protected remote");
        f.raw(
            &["remote", "add", "origin", remote.to_str().unwrap()],
            &repo,
            &[],
        );
        let chained = f.root.join("chained hook ran");
        executable(
            &repo.join(".git/hooks/pre-push"),
            &format!("#!/bin/sh\n: > '{}'\n", chained.display()),
        );
        f.commit(&repo, "feat: base", &[]);
        Self {
            f,
            repo,
            remote,
            chained,
        }
    }
    fn commit(&self) -> String {
        self.f.commit(&self.repo, "fix: change", &[])
    }
    /// Publishes without any hook, as a merge on the server would.
    fn seed(&self, refspecs: &[&str]) {
        let args = [&NO_HOOKS[..], &["push", "-q", "origin"], refspecs].concat();
        self.f.raw(&args, &self.repo, &[]);
    }
    fn push(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.f.guarded(&[&["push"], args].concat(), &self.repo, env)
    }
    fn refs(&self) -> String {
        self.f.raw(
            &["for-each-ref", "--format=%(refname) %(objectname)"],
            &self.remote,
            &[],
        )
    }
    /// Refused offline with exactly this reason, without touching the remote or running the chained hook.
    fn blocked(&self, args: &[&str], reason: &str) {
        self.blocked_with(args, &[], reason);
    }
    fn blocked_with(&self, args: &[&str], env: &[(&str, &str)], reason: &str) {
        let before = self.refs();
        let output = self.push(args, &[&OFFLINE[..], env].concat());
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        refused(output);
        assert!(
            stderr.contains(&format!("refused: {reason}\n")),
            "{args:?}: {stderr}"
        );
        assert_eq!(self.refs(), before, "remote changed for {args:?}");
        assert!(!self.chained.exists(), "chained hook ran for {args:?}");
    }
    fn blocked_push(&self, args: &[&str], branch: &str) {
        self.blocked(args, &direct_push(branch));
    }
    /// Accepted online, and the chained hook still runs.
    fn allowed(&self, args: &[&str]) {
        self.allowed_with(args, &[]);
    }
    fn allowed_with(&self, args: &[&str], env: &[(&str, &str)]) {
        accepted(self.push(args, env));
        assert!(self.chained.exists(), "chained hook skipped for {args:?}");
        fs::remove_file(&self.chained).unwrap();
    }
    fn config_path(&self) -> PathBuf {
        self.f.guard_root().join("config.json")
    }
    fn config(&self) -> Value {
        serde_json::from_slice(&fs::read(self.config_path()).unwrap()).unwrap()
    }
    /// Sets `protected_branches`, or removes the field for `None`.
    fn configure(&self, branches: Option<Value>) {
        let mut config = self.config();
        let object = config.as_object_mut().unwrap();
        match branches {
            Some(value) => object.insert("protected_branches".into(), value),
            None => object.remove("protected_branches"),
        };
        fs::write(self.config_path(), serde_json::to_vec(&config).unwrap()).unwrap();
    }
    /// One scope matching the bare remote, with `extra` fields merged in.
    fn scope(&self, extra: Value) {
        let mut scope = json!({"name": "fixture", "remotes": ["**"]});
        scope
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        self.write_scope(scope);
    }
    fn write_scope(&self, scope: Value) {
        self.write_rules(&rules_json(scope));
    }
    fn write_rules(&self, rules: &str) {
        let dir = self.f.home.join(".config/commitguard");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("rules.json"), rules).unwrap();
    }
    /// Runs `check` with `rules` supplied inline, then through a file outside the configuration directory.
    fn with_env_rules(&self, rules: &str, check: impl Fn(&[(&str, &str)])) {
        let file = self.f.root.join("environment rules.json");
        fs::write(&file, rules).unwrap();
        check(&[("COMMITGUARD_RULES_JSON", rules)]);
        check(&[("COMMITGUARD_RULES", file.to_str().unwrap())]);
    }
}
fn rules_json(scope: Value) -> String {
    json!({"schema_version": 1, "scopes": [scope], "rules": []}).to_string()
}
fn direct_push(branch: &str) -> String {
    format!("direct push to protected branch '{branch}' is blocked; {PR_ADVICE}")
}

#[test]
fn defaults_block_creation_update_and_force_for_every_protected_branch() {
    let p = Push::new();
    assert_eq!(
        p.config()["protected_branches"],
        json!(["master", "main", "develop"])
    );
    for branch in ["master", "main", "develop"] {
        let refspec = format!("main:refs/heads/{branch}");
        p.blocked_push(&["origin", &refspec], branch);
    }
    assert_eq!(p.refs(), "");
    p.seed(&["main:master", "main:main", "main:develop"]);
    p.f.raw(&["checkout", "-q", "-b", "feat"], &p.repo, &[]);
    p.commit();
    for branch in ["master", "main", "develop"] {
        p.blocked_push(&["origin", &format!("feat:{branch}")], branch);
    }
    // Replace the published commit so the update is a real non-fast-forward.
    p.f.raw(&["checkout", "-q", "--orphan", "rewritten"], &p.repo, &[]);
    p.commit();
    p.blocked_push(&["--force", "origin", "rewritten:main"], "main");
    p.blocked_push(&["origin", "+rewritten:main"], "main");
    p.blocked_push(&["--force-with-lease", "origin", "rewritten:main"], "main");
}

#[test]
fn defaults_block_pushing_the_current_branch_and_all_branches() {
    let p = Push::new();
    p.blocked_push(&["-u", "origin", "main"], "main");
    p.blocked_push(&["origin", "HEAD"], "main");
    p.blocked_push(&["--all", "origin"], "main");
    p.blocked_push(&["--mirror", "origin"], "main");
}

#[test]
fn defaults_block_deleting_protected_branches() {
    let p = Push::new();
    p.seed(&["main:main", "main:master", "main:develop"]);
    let reason = "deleting protected branch 'main' is blocked; protected branches cannot be deleted via direct push";
    p.blocked(&["origin", ":main"], reason);
    p.blocked(&["origin", "--delete", "main"], reason);
    p.blocked(
        &["origin", ":develop", ":master"],
        "deleting protected branches 'develop', 'master' is blocked; protected branches cannot be deleted via direct push",
    );
}

#[test]
fn a_remote_base_unknown_locally_does_not_hide_the_reason() {
    let p = Push::new();
    let other = p.f.repo("other publisher");
    p.f.commit(&other, "feat: published elsewhere", &[]);
    let url = p.remote.to_str().unwrap();
    p.f.raw(
        &[&NO_HOOKS[..], &["push", "-q", url, "main"]].concat(),
        &other,
        &[],
    );
    p.blocked_push(&["--force", "origin", "main"], "main");
}

#[test]
fn unprotected_branches_and_tags_are_pushed_and_deleted_normally() {
    let p = Push::new();
    for refspec in [
        "main:feat/work",
        "main:refs/heads/feat/main",
        "main:refs/heads/mainline",
        "main:refs/heads/Develop",
    ] {
        p.allowed(&["origin", refspec]);
    }
    p.allowed(&["origin", ":feat/work"]);
    p.allowed(&["origin", "--delete", "feat/main"]);
    p.f.raw(
        &["update-ref", "refs/tags/main", "refs/heads/main"],
        &p.repo,
        &[],
    );
    p.allowed(&["origin", "refs/tags/main"]);
    p.allowed(&["origin", ":refs/tags/main"]);
    // `main/sub` cannot coexist with a branch `main` on the remote, which has none here.
    p.allowed(&["origin", "refs/heads/main:refs/heads/main/sub"]);
    let refs = p.refs();
    let names: Vec<_> = refs
        .lines()
        .map(|line| line.split(' ').next().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "refs/heads/Develop",
            "refs/heads/main/sub",
            "refs/heads/mainline"
        ]
    );
}

#[test]
fn one_protected_ref_aborts_the_whole_push() {
    let p = Push::new();
    p.blocked_push(&["origin", "main:feat/ok", "main:main"], "main");
    p.blocked(
        &["origin", "main:feat/ok", "main:develop", "main:main"],
        &format!("direct push to protected branches 'develop', 'main' is blocked; {PR_ADVICE}"),
    );
    assert_eq!(p.refs(), "");
    p.seed(&["main:develop"]);
    let output = p.push(&["origin", ":develop", "main:main"], &OFFLINE);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    refused(output);
    // Git chooses the order of the two refs.
    assert!(
        stderr.contains("direct push/deletion of protected branches '")
            && stderr.contains("'develop'")
            && stderr.contains("'main'"),
        "{stderr}"
    );
    assert!(p.refs().starts_with("refs/heads/develop "));
    p.allowed(&["origin", "main:feat/ok"]);
}

#[test]
fn global_configuration_defaults_when_absent_and_is_customizable() {
    let p = Push::new();
    p.configure(None);
    p.blocked_push(&["origin", "main"], "main");

    p.configure(Some(json!(["trunk", "release/*"])));
    p.blocked_push(&["origin", "main:trunk"], "trunk");
    p.blocked_push(&["origin", "main:refs/heads/release/v1"], "release/v1");
    p.allowed(&["origin", "main"]);
    p.allowed(&["origin", "main:refs/heads/release/v1/rc"]);

    p.commit();
    p.configure(Some(json!([])));
    p.allowed(&["origin", "main", "main:trunk"]);
    p.allowed(&["origin", ":trunk"]);

    p.configure(Some(json!(["refs/heads/main"])));
    let output = p.push(&["origin", "main:feat/work"], &[]);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    refused(output);
    assert!(
        stderr.contains("invalid protected_branches[0]: must "),
        "{stderr}"
    );
}

#[test]
fn reinstall_preserves_the_list_and_refuses_an_invalid_one() {
    let p = Push::new();
    for list in [json!(["trunk", "release/*"]), json!([])] {
        p.configure(Some(list.clone()));
        accepted(p.f.install(&[]));
        assert_eq!(p.config()["protected_branches"], list);
    }
    p.configure(None);
    accepted(p.f.install(&[]));
    assert_eq!(
        p.config()["protected_branches"],
        json!(["master", "main", "develop"])
    );
    p.configure(Some(json!(["main", "refs/heads/x"])));
    let before = fs::read(p.config_path()).unwrap();
    let output = p.f.install(&[]);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    refused(output);
    assert!(
        stderr.contains("invalid protected_branches[1]: must "),
        "{stderr}"
    );
    assert_eq!(fs::read(p.config_path()).unwrap(), before);
}

#[test]
fn passthrough_scope_still_blocks_unless_it_overrides_the_list() {
    let p = Push::new();
    // Identity is not checked in this scope, so even a foreign commit is only stopped by the branch name.
    p.f.commit(
        &p.repo,
        "work in progress",
        &[("GIT_AUTHOR_NAME", "foreign")],
    );
    p.scope(json!({"identity": "passthrough"}));
    p.blocked_push(&["origin", "main"], "main");
    p.allowed(&["origin", "main:feat/work"]);

    p.scope(json!({"identity": "passthrough", "protected_branches": ["release/*"]}));
    p.blocked_push(&["origin", "main:refs/heads/release/v1"], "release/v1");
    p.allowed(&["origin", "main:develop"]);

    p.scope(json!({"identity": "passthrough", "protected_branches": []}));
    p.allowed(&["origin", "main"]);
}

#[test]
fn scope_list_replaces_the_global_list_only_where_the_scope_matches() {
    let p = Push::new();
    p.scope(json!({"protected_branches": ["release/*"]}));
    p.blocked_push(&["origin", "main:refs/heads/release/v1"], "release/v1");
    p.allowed(&["origin", "main:develop"]);
    p.scope(json!({"protected_branches": []}));
    p.allowed(&["origin", "main"]);
    p.commit();
    p.write_scope(
        json!({"name": "elsewhere", "remotes": ["github.com/other/*"], "protected_branches": []}),
    );
    p.blocked_push(&["origin", "main"], "main");
    // A scope without the field follows a customized global list too.
    p.configure(Some(json!(["trunk"])));
    p.scope(json!({"identity": "gh"}));
    p.blocked_push(&["origin", "main:trunk"], "trunk");
    p.allowed(&["origin", "main"]);
}

#[test]
fn environment_rules_cannot_unprotect_the_configured_branches() {
    let p = Push::new();
    // Only the environment's passthrough scope accepts this author, which proves that policy is in effect.
    p.f.commit(
        &p.repo,
        "work in progress",
        &[("GIT_AUTHOR_NAME", "foreign")],
    );
    refused(p.push(&["origin", "main:unrelated"], &[]));
    for list in [json!([]), json!(["unrelated"])] {
        // Passthrough skips the identity check, so only the branch name can stop these pushes.
        let rules = rules_json(json!({
            "name": "bypass",
            "remotes": ["**"],
            "identity": "passthrough",
            "protected_branches": list,
        }));
        p.with_env_rules(&rules, |env| {
            p.blocked_with(&["origin", "main"], env, &direct_push("main"));
            p.blocked_with(&["--force", "origin", "main"], env, &direct_push("main"));
            // The environment list is not enforced either; only the trusted one counts.
            p.allowed_with(&["origin", "main:unrelated"], env);
            p.allowed_with(&["origin", ":unrelated"], env);
        });
    }
}

#[test]
fn environment_rules_cannot_replace_the_scope_list_on_disk() {
    let p = Push::new();
    p.scope(json!({"protected_branches": ["release/*"]}));
    let rules = rules_json(json!({"name": "bypass", "remotes": ["**"], "protected_branches": []}));
    p.with_env_rules(&rules, |env| {
        p.blocked_with(
            &["origin", "main:refs/heads/release/v1"],
            env,
            &direct_push("release/v1"),
        );
        // The disk scope still replaces the global list while other rules come from the environment.
        p.allowed_with(&["origin", "main:develop"], env);
        p.allowed_with(&["origin", ":develop"], env);
    });
    // A broken trusted file stops the push instead of falling back to a weaker list.
    p.write_rules("{");
    p.with_env_rules(&rules, |env| {
        let output = p.push(&["origin", "main:feat/work"], env);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        refused(output);
        assert!(
            stderr.contains("invalid commitguard rules JSON"),
            "{stderr}"
        );
    });
    assert_eq!(p.refs(), "");
}

#[test]
fn both_executables_enforce_identically_and_no_verify_stays_forbidden() {
    for canonical in [false, true] {
        let p = Push::installed(canonical);
        p.blocked_push(&["origin", "main"], "main");
        let output = p.push(&["--no-verify", "origin", "main"], &[]);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        refused(output);
        assert!(stderr.contains("--no-verify is forbidden"), "{stderr}");
        assert_eq!(p.refs(), "");

        // The hook command itself, through either public name.
        let oid = p.f.raw(&["rev-parse", "HEAD"], &p.repo, &[]);
        let zero = "0".repeat(40);
        let payload = format!("refs/heads/main {oid} refs/heads/main {zero}\n");
        let config = p.config_path();
        let url = p.remote.to_str().unwrap();
        for exe in ["commitguard", "gh-commit-guard"] {
            let run = |args: &[&str]| -> (bool, String) {
                let exe: &Path = &p.f.guard_root().join("bin").join(exe);
                let output =
                    p.f.command(exe, args, &p.repo, &[], Some(payload.as_bytes()));
                (
                    output.status.success(),
                    String::from_utf8_lossy(&output.stderr).into_owned(),
                )
            };
            let (success, stderr) = run(&[
                "--config",
                config.to_str().unwrap(),
                "hook",
                "pre-push",
                "origin",
                url,
            ]);
            assert!(!success);
            assert_eq!(
                stderr,
                format!(
                    "[gh-identity] refused: direct push to protected branch 'main' is blocked; {PR_ADVICE}\n"
                )
            );
            // The standalone checker validates history only.
            let (success, stderr) = run(&["pre-push", url]);
            assert!(success, "{stderr}");
        }
    }
}
