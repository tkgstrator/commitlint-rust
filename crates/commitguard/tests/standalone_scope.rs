//! `message`, `commits`, `push` and `pre-push` run by hand follow the scopes of the rules file like the hooks do.
mod common;

use common::{Fixture, accepted, executable, refused};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Output,
};

const EMAIL: &str = "alice@corp.example";
const GITLAB: &str = "git@gitlab.corp.example:team/app.git";
const MIRROR: &str = "git@mirror.corp.example:team/app.git";
const GITHUB: &str = "git@github.com:tester/app.git";
const OWN_GITHUB_EMAIL: &str = "44+tester@users.noreply.github.com";
/// `gh` cannot answer anything about github.com.
const NO_GH: [(&str, &str); 1] = [("FIXTURE_GH_FAIL", "1")];

/// `work` is the identity of the GitLab scope, `work_rules` its content rules.
fn rules(work: &str, work_rules: &[&str]) -> String {
    json!({
        "schema_version": 1,
        "scopes": [
            {"name": "personal-github", "remotes": ["github.com/tester/**"], "identity": "gh", "rules": ["no-codename"]},
            {"name": "work-gitlab", "remotes": ["gitlab.corp.example/**"], "identity": work, "rules": work_rules},
            {"name": "mirror", "remotes": ["mirror.corp.example/**"], "identity": "passthrough", "rules": []}
        ],
        "rules": [{
            "id": "no-codename",
            "targets": ["message", "diff"],
            "patterns": [{"literal": "bluebird", "case_insensitive": true}]
        }]
    })
    .to_string()
}

struct Scoped {
    f: Fixture,
    repo: PathBuf,
    bare: PathBuf,
}

impl Scoped {
    /// A repository whose `origin` is `url`. Every SSH remote is served from one local bare repository.
    fn new(url: &str) -> Self {
        let f = Fixture::new();
        let real = f.bin.join("gh-fixture");
        fs::rename(f.bin.join("gh"), &real).unwrap();
        executable(
            &f.bin.join("gh"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\nexec \"{}\" \"$@\"\n",
                f.root.join("gh-calls.log").display(),
                real.display()
            ),
        );
        executable(
            &f.bin.join("glab"),
            &format!(
                r#"#!/bin/sh
case "$*" in
 'config get token --host gitlab.corp.example') echo 'token-a'; exit 0;;
 'api --hostname gitlab.corp.example user')
   echo '{{"username":"alice","commit_email":"{EMAIL}","email":"public@corp.example"}}'; exit 0;;
esac
echo 'unexpected glab command' >&2; exit 78
"#
            ),
        );
        let bare = f.bare("remote.git");
        let ssh = f.root.join("fake-ssh");
        executable(
            &ssh,
            &format!(
                r#"#!/bin/sh
case "$*" in
 *git-upload-pack*) exec "{git}" upload-pack "{bare}";;
 *git-receive-pack*) exec "{git}" receive-pack "{bare}";;
esac
exit 78
"#,
                git = f.git.display(),
                bare = bare.display()
            ),
        );
        let repo = f.repo("work");
        let ssh = format!("'{}'", ssh.display());
        f.raw(&["config", "core.sshCommand", &ssh], &repo, &[]);
        f.raw(&["config", "ssh.variant", "ssh"], &repo, &[]);
        f.raw(&["remote", "add", "origin", url], &repo, &[]);
        Self { f, repo, bare }
    }

    fn with_rules(url: &str, rules: &str) -> Self {
        let s = Self::new(url);
        let dir = s.f.home.join(".config/commitguard");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("rules.json"), rules).unwrap();
        s
    }

    /// A commit made without any hook.
    fn commit(&self, message: &str, email: &str) -> String {
        self.f.commit(
            &self.repo,
            message,
            &[
                ("GIT_AUTHOR_EMAIL", email),
                ("GIT_COMMITTER_EMAIL", email),
                (
                    "GIT_AUTHOR_NAME",
                    if email == EMAIL { "Alice" } else { "tester" },
                ),
                (
                    "GIT_COMMITTER_NAME",
                    if email == EMAIL { "Alice" } else { "tester" },
                ),
            ],
        )
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.f.canonical(args, &self.repo, env, None)
    }

    fn pre_push(&self, url: &str, oid: &str, env: &[(&str, &str)]) -> Output {
        let update = format!("refs/heads/main {oid} refs/heads/main {}\n", "0".repeat(40));
        self.f
            .canonical(&["pre-push", url], &self.repo, env, Some(update.as_bytes()))
    }

    fn message(&self, text: &str) -> String {
        let path = self.f.root.join("message.txt");
        fs::write(&path, text).unwrap();
        path.to_str().unwrap().into()
    }

    /// Whether `gh` was asked for its github.com account since the last call of this function.
    fn asked_github(&self) -> bool {
        let log = self.f.root.join("gh-calls.log");
        let calls = fs::read_to_string(&log).unwrap_or_default();
        let _ = fs::remove_file(&log);
        calls.contains("github.com")
    }

    fn asked_github_online(&self) -> bool {
        let log = self.f.root.join("gh-calls.log");
        let calls = fs::read_to_string(&log).unwrap_or_default();
        let _ = fs::remove_file(&log);
        calls.contains("api --hostname github.com user")
    }
}

fn report(output: &Output) -> Value {
    accepted(output.clone());
    serde_json::from_slice(&output.stdout).unwrap()
}

fn refusal(output: &Output, expected: &str) {
    refused(output.clone());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains(expected), "expected '{expected}' in: {text}");
    for secret in [EMAIL, OWN_GITHUB_EMAIL, "bluebird"] {
        assert!(!text.contains(secret), "leaked '{secret}': {text}");
    }
}

fn gh_identity() -> Value {
    json!({"login": "tester", "email": OWN_GITHUB_EMAIL})
}

#[test]
fn push_to_gitlab_is_checked_against_glab_only() {
    let s = Scoped::with_rules(GITLAB, &rules("auto", &["no-codename"]));
    // Japanese and not a Conventional Commit: GitLab has no message policy.
    let good = s.commit("仕事用の変更を追加", EMAIL);
    for env in [
        &[][..],
        &NO_GH[..],
        &[("FIXTURE_GH_ACCOUNT", "switched")][..],
    ] {
        let value = report(&s.run(&["push", "origin", "main"], env));
        assert_eq!(value["valid"], true);
        assert_eq!(value["identity"], json!({"email": EMAIL}));
        assert_eq!(value["checked"], json!([good]));
        assert_eq!(
            value["sources"],
            json!([{"reference": "main", "oid": good, "destination": null}])
        );
        assert_eq!(value["destinations"], 1);
    }
    assert!(!s.asked_github(), "gh must not be asked for its account");

    s.commit("feat: personal identity", OWN_GITHUB_EMAIL);
    refusal(&s.run(&["push", "origin", "main"], &[]), "author mismatch");
}

#[test]
fn standalone_push_and_the_real_push_agree() {
    let s = Scoped::with_rules(GITLAB, &rules("auto", &["no-codename"]));
    accepted(s.f.canonical_install(&[]));
    let both = |ok: bool| {
        let standalone = s.run(&["push", "origin", "main"], &NO_GH);
        // The hook also refuses protected branches, which the standalone checker does not cover.
        let hook = s.f.guarded(
            &["push", "--dry-run", "origin", "main:feat/work"],
            &s.repo,
            &NO_GH,
        );
        for output in [standalone, hook] {
            if ok {
                accepted(output)
            } else {
                refused(output)
            }
        }
    };
    s.commit("仕事の変更", EMAIL);
    both(true);
    s.commit("bluebird の変更", EMAIL);
    both(false);
    s.f.raw(&["reset", "-q", "--hard", "HEAD~1"], &s.repo, &[]);
    s.commit("feat: personal", OWN_GITHUB_EMAIL);
    both(false);
}

#[test]
fn pre_push_follows_the_destination_not_the_origin() {
    let s = Scoped::with_rules(GITHUB, &rules("auto", &["no-codename"]));
    let work = s.commit("仕事の変更", EMAIL);
    for url in [GITLAB, "ssh://git@gitlab.corp.example:2222/team/app.git"] {
        let value = report(&s.pre_push(url, &work, &NO_GH));
        assert_eq!(value["identity"], json!({"email": EMAIL}));
        assert_eq!(value["checked"], json!([work]));
        assert_eq!(value["sources"][0]["destination"], "refs/heads/main");
    }
    assert!(!s.asked_github());
    refusal(&s.pre_push(GITHUB, &work, &[]), "author mismatch");

    let personal = s.commit("feat: personal", OWN_GITHUB_EMAIL);
    refusal(&s.pre_push(GITLAB, &personal, &[]), "mismatch");
}

#[test]
fn commits_and_message_follow_the_gitlab_scope() {
    for mode in ["auto", "gitlab"] {
        let s = Scoped::with_rules(GITLAB, &rules(mode, &["no-codename"]));
        let good = s.commit("仕事の変更", EMAIL);
        let value = report(&s.run(&["commits", "HEAD"], &NO_GH));
        assert_eq!(value["identity"], json!({"email": EMAIL}));
        assert_eq!(value["checked"], json!([good]));

        let path = s.message("仕事の変更\n");
        let value = report(&s.run(&["message", &path], &NO_GH));
        assert_eq!(value["identity"], json!({"email": EMAIL}));
        assert_eq!(value["checked"], json!(["candidate"]));

        // --clean also checks the identity of the next commit and leaves the file alone.
        let commented = s.message("変更\n# comment\n");
        let own = [
            ("FIXTURE_GH_FAIL", "1"),
            ("GIT_AUTHOR_EMAIL", EMAIL),
            ("GIT_COMMITTER_EMAIL", EMAIL),
        ];
        accepted(s.run(&["message", "--clean", &commented], &own));
        assert_eq!(fs::read_to_string(&commented).unwrap(), "変更\n# comment\n");
        refusal(
            &s.run(&["message", "--clean", &commented], &NO_GH),
            "GitLab commit email",
        );
        assert!(!s.asked_github());

        // The scope's content rules apply to both.
        let leaked = s.message("Bluebird の変更\n");
        refusal(&s.run(&["message", &leaked], &[]), "no-codename");
        s.commit("Bluebird の変更", EMAIL);
        refusal(&s.run(&["commits", "HEAD"], &[]), "no-codename");
        s.commit("feat: personal", OWN_GITHUB_EMAIL);
        refusal(&s.run(&["commits", "HEAD"], &[]), "author mismatch");
    }
}

#[test]
fn gitlab_scope_fails_closed_without_glab() {
    let s = Scoped::with_rules(GITLAB, &rules("auto", &[]));
    s.commit("feat: change", EMAIL);
    fs::remove_file(s.f.bin.join("glab")).unwrap();
    let path = s.message("feat: change\n");
    for args in [
        ["push", "origin", "main"].as_slice(),
        &["commits", "HEAD"],
        &["message", &path],
    ] {
        refusal(&s.run(args, &[]), "glab");
    }
}

#[test]
fn passthrough_without_rules_checks_nothing() {
    let s = Scoped::with_rules(GITLAB, &rules("passthrough", &[]));
    let oid = s.commit("Bluebird 誰かの変更", "someone@else.example");
    // Like the hook, the push is not inspected at all: an unreachable remote does not matter.
    fs::remove_dir_all(&s.bare).unwrap();
    let push = report(&s.run(&["push", "origin", "main"], &NO_GH));
    assert_eq!(push["identity"], Value::Null);
    assert_eq!(push["checked"], json!([]));
    assert_eq!(push["sources"][0]["oid"], json!(oid));
    let pre_push = report(&s.pre_push(GITLAB, &oid, &NO_GH));
    assert_eq!(pre_push["identity"], Value::Null);
    assert_eq!(pre_push["checked"], json!([]));

    assert_eq!(
        report(&s.run(&["commits", "HEAD"], &NO_GH))["checked"],
        json!([oid])
    );
    let path = s.message("Bluebird\n");
    accepted(s.run(&["message", &path], &NO_GH));
    accepted(s.run(&["message", "--clean", &path], &NO_GH));
    assert!(!s.asked_github());

    // Requests that make no sense are still errors.
    refused(s.run(&["push", "origin", "no-such-ref"], &[]));
    refused(s.run(&["commits", "no-such-ref"], &[]));
    refused(s.run(&["message", "/no/such/file"], &[]));
}

#[test]
fn passthrough_still_enforces_its_content_rules() {
    let s = Scoped::with_rules(GITLAB, &rules("passthrough", &["no-codename"]));
    let clean = s.commit("誰かの変更", "someone@else.example");
    assert_eq!(
        report(&s.run(&["push", "origin", "main"], &NO_GH))["checked"],
        json!([clean])
    );
    accepted(s.run(&["commits", "HEAD"], &NO_GH));

    fs::write(s.repo.join("notes.txt"), "project bluebird\n").unwrap();
    s.f.raw(&["add", "notes.txt"], &s.repo, &[]);
    let leaked = s.commit("メモを追加", "someone@else.example");
    let path = s.message("bluebird\n");
    refusal(&s.run(&["push", "origin", "main"], &NO_GH), "no-codename");
    refusal(&s.pre_push(GITLAB, &leaked, &NO_GH), "no-codename");
    refusal(&s.run(&["commits", "HEAD"], &NO_GH), "no-codename");
    refusal(&s.run(&["message", &path], &NO_GH), "no-codename");
    assert!(!s.asked_github());
}

#[test]
fn each_push_url_is_checked_against_its_own_scope() {
    let s = Scoped::with_rules(GITLAB, &rules("auto", &[]));
    let add = |url: &str| {
        s.f.raw(
            &["remote", "set-url", "--add", "--push", "origin", url],
            &s.repo,
            &[],
        )
    };
    let work = s.commit("仕事の変更", EMAIL);
    add(GITLAB);
    add(MIRROR);
    let value = report(&s.run(&["push", "origin", "main"], &NO_GH));
    assert_eq!(value["identity"], json!({"email": EMAIL}));
    assert_eq!(value["checked"], json!([work]));
    assert_eq!(value["destinations"], 2);

    // The same commit may not go to GitHub, and the identity of GitHub may not go to GitLab.
    add(GITHUB);
    refusal(&s.run(&["push", "origin", "main"], &[]), "author mismatch");
    refused(s.run(&["push", "origin", "main"], &NO_GH));

    // Nothing left to push: both accounts were still verified, and the report names both.
    s.f.raw(&["push", "-q", GITLAB, "main"], &s.repo, &[]);
    let value = report(&s.run(&["push", "origin", "main"], &[]));
    assert_eq!(value["identity"], json!([{"email": EMAIL}, gh_identity()]));
    assert_eq!(value["checked"], json!([]));
    assert_eq!(value["destinations"], 3);
}

#[test]
fn github_scope_keeps_the_gh_checks_and_adds_content_rules() {
    let s = Scoped::with_rules(GITHUB, &rules("auto", &[]));
    let good = s.commit("feat: change", OWN_GITHUB_EMAIL);
    s.asked_github();
    assert_eq!(
        report(&s.run(&["commits", "HEAD"], &[])),
        json!({"valid": true, "identity": gh_identity(), "checked": [good], "sources": [], "destinations": 0})
    );
    let path = s.message("feat: change\n");
    accepted(s.run(&["message", &path], &[]));
    assert!(
        !s.asked_github_online(),
        "commits and message use the cache"
    );
    assert_eq!(
        report(&s.run(&["push", "origin", "main"], &[])),
        json!({
            "valid": true, "identity": gh_identity(), "checked": [good],
            "sources": [{"reference": "main", "oid": good, "destination": null}], "destinations": 1
        })
    );
    assert!(s.asked_github_online(), "push verifies online");
    accepted(s.pre_push(GITHUB, &good, &[]));
    assert!(s.asked_github_online(), "pre-push verifies online");
    refused(s.run(&["push", "origin", "main"], &NO_GH));

    let japanese = s.message("日本語のメッセージ\n");
    refused(s.run(&["message", &japanese], &[]));
    let leaked = s.message("feat: add bluebird\n");
    refusal(&s.run(&["message", &leaked], &[]), "no-codename");
    let commit = s.commit("feat: add bluebird", OWN_GITHUB_EMAIL);
    refusal(&s.run(&["commits", "HEAD"], &[]), "no-codename");
    refusal(&s.run(&["push", "origin", "main"], &[]), "no-codename");
    refusal(&s.pre_push(GITHUB, &commit, &[]), "no-codename");
}

#[test]
fn without_a_rules_file_gh_is_checked_whatever_the_host() {
    for url in [GITLAB, GITHUB] {
        let s = Scoped::new(url);
        let good = s.commit("feat: change bluebird", OWN_GITHUB_EMAIL);
        let path = s.message("feat: change bluebird\n");
        accepted(s.run(&["message", &path], &[]));
        for output in [
            s.run(&["commits", "HEAD"], &[]),
            s.run(&["push", "origin", "main"], &[]),
            s.pre_push(url, &good, &[]),
        ] {
            let value = report(&output);
            assert_eq!(value["identity"], gh_identity());
            assert_eq!(value["checked"], json!([good]));
        }
        refused(s.run(&["push", "origin", "main"], &NO_GH));
        s.commit("feat: work identity", EMAIL);
        refusal(&s.run(&["commits", "HEAD"], &[]), "author mismatch");
        refusal(&s.run(&["push", "origin", "main"], &[]), "author mismatch");
    }
}

#[test]
fn rules_from_the_environment_are_followed_and_must_be_valid() {
    let s = Scoped::new(GITLAB);
    s.commit("仕事の変更", EMAIL);
    let path = s.message("仕事の変更\n");
    let json = rules("auto", &[]);
    let file = s.f.root.join("custom-rules.json");
    fs::write(&file, &json).unwrap();
    let commands: [&[&str]; 3] = [
        &["push", "origin", "main"],
        &["commits", "HEAD"],
        &["message", &path],
    ];
    let missing = Path::new("/no/such/rules.json");
    for args in commands {
        accepted(s.run(args, &[("COMMITGUARD_RULES_JSON", &json), NO_GH[0]]));
        let from_file = [("COMMITGUARD_RULES", file.to_str().unwrap()), NO_GH[0]];
        accepted(s.run(args, &from_file));
        // An unusable rules source is refused, never treated as "no rules".
        refused(s.run(args, &[("COMMITGUARD_RULES_JSON", "{")]));
        refused(s.run(args, &[("COMMITGUARD_RULES", missing.to_str().unwrap())]));
    }
    // The account commands do not depend on the rules.
    accepted(s.run(&["account"], &[("COMMITGUARD_RULES_JSON", "{")]));
    accepted(s.run(&["identity"], &[("COMMITGUARD_RULES_JSON", "{")]));
}
