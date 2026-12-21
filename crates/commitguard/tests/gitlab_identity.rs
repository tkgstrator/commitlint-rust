mod common;

use common::{Fixture, accepted, executable, refused};
use std::fs;

const EMAIL: &str = "alice@corp.example";

const GHE_OVERRIDE: &str = r#"{
  "schema_version": 1,
  "scopes": [
    { "name": "ghe", "remotes": ["ghe.corp.example/**"], "identity": "gh", "rules": [] }
  ],
  "rules": []
}"#;

/// Only needed to override the origin-domain choice; nothing else here uses a rules file.
fn write_rules(f: &Fixture, json: &str) {
    let dir = f.home.join(".config/commitguard");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("rules.json"), json).unwrap();
}

fn glab_hosts(f: &Fixture) -> Option<String> {
    fs::read_to_string(f.root.join("glab-hosts.log")).ok()
}

const OWN_GITHUB: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "tester"),
    ("GIT_AUTHOR_EMAIL", "44+tester@users.noreply.github.com"),
    ("GIT_COMMITTER_NAME", "tester"),
    ("GIT_COMMITTER_EMAIL", "44+tester@users.noreply.github.com"),
];

/// A `glab` stand-in. It answers `api --hostname <host> user` like GitLab and records the hostname it was asked for.
fn install_glab(f: &Fixture, body: &str) {
    executable(
        &f.bin.join("glab"),
        &format!(
            r#"#!/bin/sh
if [ "$1" = api ] && [ "$2" = --hostname ] && [ "$4" = user ]; then
  printf '%s\n' "$3" >> "{log}"
  {body}
fi
echo 'unexpected glab command' >&2; exit 78
"#,
            log = f.root.join("glab-hosts.log").display(),
            body = body,
        ),
    );
}

fn glab_ok(f: &Fixture) {
    install_glab(
        f,
        &format!(
            r#"echo '{{"username":"alice","commit_email":"{EMAIL}","email":"public@corp.example"}}'; exit 0;"#
        ),
    );
}

fn work_repo(f: &Fixture, name: &str, remote: &str) -> std::path::PathBuf {
    let repo = f.repo(name);
    f.raw(&["remote", "add", "origin", remote], &repo, &[]);
    fs::write(repo.join("a.txt"), "x\n").unwrap();
    f.raw(&["add", "a.txt"], &repo, &[]);
    repo
}

fn identity(email: &'static str) -> [(&'static str, &'static str); 4] {
    [
        ("GIT_AUTHOR_NAME", "Alice"),
        ("GIT_AUTHOR_EMAIL", email),
        ("GIT_COMMITTER_NAME", "Alice"),
        ("GIT_COMMITTER_EMAIL", email),
    ]
}

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn commit_with_the_gitlab_commit_email_is_accepted_without_gh_or_message_policy() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    glab_ok(&f);
    // The gh fixture would reject this author; a GitLab scope must never consult gh.
    let repo = work_repo(&f, "ok", "git@gitlab.corp.example:team/app.git");
    // Japanese, non-conventional message: GitLab history has no message policy.
    accepted(f.guarded(
        &["commit", "-m", "仕事用の変更を追加"],
        &repo,
        &identity(EMAIL),
    ));
    let hosts = fs::read_to_string(f.root.join("glab-hosts.log")).unwrap();
    assert!(hosts.lines().all(|h| h == "gitlab.corp.example"), "{hosts}");
}

#[test]
fn commit_with_another_email_is_refused_and_the_email_is_not_echoed() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    glab_ok(&f);
    let repo = work_repo(&f, "wrong", "https://gitlab.corp.example/team/app.git");
    let out = f.guarded(
        &["commit", "-m", "chore: x"],
        &repo,
        &identity("44+tester@users.noreply.github.com"),
    );
    refused(out.clone());
    let text = stderr(&out);
    assert!(text.contains("GitLab commit email"), "{text}");
    assert!(!text.contains(EMAIL) && !text.contains("noreply"), "{text}");
}

#[test]
fn author_or_committer_alone_is_enough_to_refuse() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    glab_ok(&f);
    let repo = work_repo(&f, "mixed", "git@gitlab.corp.example:team/app.git");
    refused(f.guarded(
        &["commit", "-m", "x"],
        &repo,
        &[
            ("GIT_AUTHOR_NAME", "Alice"),
            ("GIT_AUTHOR_EMAIL", EMAIL),
            ("GIT_COMMITTER_NAME", "Alice"),
            ("GIT_COMMITTER_EMAIL", "someone@else.example"),
        ],
    ));
}

#[test]
fn profile_email_is_used_when_there_is_no_commit_email() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    install_glab(
        &f,
        r#"echo '{"username":"alice","commit_email":null,"email":"alice@corp.example"}'; exit 0;"#,
    );
    let repo = work_repo(&f, "profile", "git@gitlab.corp.example:team/app.git");
    accepted(f.guarded(&["commit", "-m", "x"], &repo, &identity(EMAIL)));
}

#[test]
fn fails_closed_when_glab_is_missing_or_unauthenticated() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    let repo = work_repo(&f, "noglab", "git@gitlab.corp.example:team/app.git");
    // No glab on PATH at all.
    let out = f.guarded(&["commit", "-m", "x"], &repo, &identity(EMAIL));
    refused(out.clone());
    assert!(stderr(&out).contains("glab"), "{}", stderr(&out));
    // glab present but not logged in.
    install_glab(&f, "echo 'not logged in' >&2; exit 1;");
    refused(f.guarded(&["commit", "-m", "x"], &repo, &identity(EMAIL)));
    // glab returns an account without any email.
    install_glab(&f, r#"echo '{"username":"alice"}'; exit 0;"#);
    refused(f.guarded(&["commit", "-m", "x"], &repo, &identity(EMAIL)));
}

/// Runs the installed `pre-push` hook exactly as Git does: `<remote> <url>` arguments and one update line on stdin.
fn run_pre_push(f: &Fixture, repo: &std::path::Path, url: &str, oid: &str) -> std::process::Output {
    let hook = f.guard_root().join("hooks/pre-push");
    let payload = format!("refs/heads/main {oid} refs/heads/main {}\n", "0".repeat(40));
    f.command(&hook, &["origin", url], repo, &[], Some(payload.as_bytes()))
}

#[test]
fn pre_push_checks_every_outgoing_commit_even_when_the_hook_was_skipped() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    glab_ok(&f);
    // An empty remote at a GitLab-looking URL (the push destination Git hands to the hook).
    let remote = f.bare("remote.git");
    let url = "https://gitlab.corp.example/team/app.git";
    let repo = f.repo("push");
    f.raw(&["remote", "add", "origin", url], &repo, &[]);
    // `ls-remote` in the check must reach a real repository, so resolve the URL to the bare one for reads.
    f.raw(
        &[
            "config",
            &format!("url.file://{}.insteadOf", remote.display()),
            url,
        ],
        &repo,
        &[],
    );

    // Created with hooks disabled, so only `pre-push` can notice the identity.
    fs::write(repo.join("a.txt"), "x\n").unwrap();
    f.raw(&["add", "a.txt"], &repo, &[]);
    let hook_free = [
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
    ];
    let bad = [&hook_free[..], &["-m", "first"]].concat();
    f.raw(&bad, &repo, &identity("someone@else.example"));
    let wrong = f.raw(&["rev-parse", "HEAD"], &repo, &[]);
    let out = run_pre_push(&f, &repo, url, &wrong);
    refused(out.clone());
    assert!(stderr(&out).contains("mismatch"), "{}", stderr(&out));
    assert!(
        !stderr(&out).contains("someone@else.example"),
        "{}",
        stderr(&out)
    );

    // The same history with the GitLab commit email passes.
    f.raw(&["reset", "-q", "--soft", "HEAD~0"], &repo, &[]);
    let good = [
        &hook_free[..],
        &["--amend", "--reset-author", "-m", "first"],
    ]
    .concat();
    f.raw(&good, &repo, &identity(EMAIL));
    let right = f.raw(&["rev-parse", "HEAD"], &repo, &[]);
    accepted(run_pre_push(&f, &repo, url, &right));
}

#[test]
fn github_origin_is_checked_against_gh_and_never_asks_glab() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    glab_ok(&f);
    let repo = work_repo(&f, "gh", "https://github.com/tester/app.git");
    refused(f.guarded(&["commit", "-m", "chore: x"], &repo, &identity(EMAIL)));
    accepted(f.guarded(&["commit", "-m", "chore: x"], &repo, &OWN_GITHUB));
    // The GitHub message policy still applies.
    refused(f.guarded(
        &["commit", "--allow-empty", "-m", "日本語のメッセージ"],
        &repo,
        &OWN_GITHUB,
    ));
    assert_eq!(
        glab_hosts(&f),
        None,
        "glab must not be consulted for github.com"
    );
}

#[test]
fn ssh_over_443_github_endpoint_is_still_github() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    glab_ok(&f);
    let repo = work_repo(&f, "ssh443", "ssh://git@ssh.github.com:443/tester/app.git");
    accepted(f.guarded(&["commit", "-m", "chore: x"], &repo, &OWN_GITHUB));
    refused(f.guarded(
        &["commit", "--allow-empty", "-m", "chore: y"],
        &repo,
        &identity(EMAIL),
    ));
    assert_eq!(glab_hosts(&f), None);
}

#[test]
fn repositories_without_a_hosted_origin_keep_the_gh_check() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    glab_ok(&f);
    // No remote at all, and a local bare remote, behave as before: gh decides.
    let none = f.repo("none");
    fs::write(none.join("a.txt"), "x\n").unwrap();
    f.raw(&["add", "a.txt"], &none, &[]);
    refused(f.guarded(&["commit", "-m", "chore: x"], &none, &identity(EMAIL)));
    accepted(f.guarded(&["commit", "-m", "chore: x"], &none, &OWN_GITHUB));

    let bare = f.bare("local.git");
    let local = work_repo(&f, "local", bare.to_str().unwrap());
    refused(f.guarded(&["commit", "-m", "chore: x"], &local, &identity(EMAIL)));
    accepted(f.guarded(&["commit", "-m", "chore: x"], &local, &OWN_GITHUB));

    let file_url = format!("file://{}", bare.display());
    let via_file = work_repo(&f, "fileurl", &file_url);
    refused(f.guarded(&["commit", "-m", "chore: x"], &via_file, &identity(EMAIL)));
    accepted(f.guarded(&["commit", "-m", "chore: x"], &via_file, &OWN_GITHUB));
    assert_eq!(glab_hosts(&f), None);
}

#[test]
fn origin_decides_not_the_other_remotes() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    glab_ok(&f);

    // GitLab origin with a GitHub remote next to it: glab, asked about the origin's host only.
    let repo = work_repo(&f, "gl-origin", "git@gitlab.corp.example:team/app.git");
    f.raw(
        &[
            "remote",
            "add",
            "github",
            "https://github.com/tester/app.git",
        ],
        &repo,
        &[],
    );
    accepted(f.guarded(&["commit", "-m", "仕事の変更"], &repo, &identity(EMAIL)));
    let hosts = glab_hosts(&f).unwrap();
    assert!(hosts.lines().all(|h| h == "gitlab.corp.example"), "{hosts}");

    // GitHub origin with a GitLab remote next to it: gh.
    let other = work_repo(&f, "gh-origin", "https://github.com/tester/app.git");
    f.raw(
        &[
            "remote",
            "add",
            "mirror",
            "git@gitlab.corp.example:team/app.git",
        ],
        &other,
        &[],
    );
    refused(f.guarded(&["commit", "-m", "chore: x"], &other, &identity(EMAIL)));
    accepted(f.guarded(&["commit", "-m", "chore: x"], &other, &OWN_GITHUB));
}

#[test]
fn a_scope_can_force_gh_for_a_self_hosted_github() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    glab_ok(&f);
    let repo = work_repo(&f, "ghe", "https://ghe.corp.example/tester/app.git");

    // Without a scope, any host other than github.com is a GitLab.
    refused(f.guarded(&["commit", "-m", "chore: x"], &repo, &OWN_GITHUB));

    // The optional scope says this host is GitHub: gh decides and glab is never asked.
    write_rules(&f, GHE_OVERRIDE);
    accepted(f.guarded(&["commit", "-m", "chore: x"], &repo, &OWN_GITHUB));
    refused(f.guarded(
        &["commit", "--allow-empty", "-m", "chore: y"],
        &repo,
        &identity(EMAIL),
    ));
}
