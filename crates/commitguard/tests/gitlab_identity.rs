mod common;

use common::{Fixture, accepted, executable, refused};
use std::fs;

const EMAIL: &str = "alice@corp.example";

const GHE_PASSTHROUGH: &str = r#"{
  "schema_version": 1,
  "scopes": [
    { "name": "ghe", "remotes": ["ghe.corp.example/**"], "identity": "passthrough", "rules": [] }
  ],
  "rules": []
}"#;

/// Makes `gh` report a login for `host` (like `gh auth token --hostname <host>` does from its credential store) and
/// records every gh invocation, so tests can assert which questions were asked.
fn gh_logged_in_to(f: &Fixture, host: &str) {
    let real = f.bin.join("gh-fixture");
    fs::rename(f.bin.join("gh"), &real).unwrap();
    executable(
        &f.bin.join("gh"),
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> "{log}"
if [ "$1 $2 $3 $4" = "auth token --hostname {host}" ]; then echo 'fixture-ghe-token'; exit 0; fi
exec "{real}" "$@"
"#,
            log = f.root.join("gh-calls.log").display(),
            real = real.display(),
        ),
    );
}

fn gh_calls(f: &Fixture) -> String {
    fs::read_to_string(f.root.join("gh-calls.log")).unwrap_or_default()
}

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

/// A `glab` stand-in. It answers `api --hostname <host> user` like GitLab (recording the hostname it was asked for)
/// and `config get token --host <host>` with the contents of `glab-token.txt`; an empty file means "not logged in".
fn install_glab(f: &Fixture, body: &str) {
    let token = f.root.join("glab-token.txt");
    if !token.exists() {
        fs::write(&token, "token-a\n").unwrap();
    }
    executable(
        &f.bin.join("glab"),
        &format!(
            r#"#!/bin/sh
if [ "$1" = config ] && [ "$2" = get ] && [ "$3" = token ] && [ "$4" = --host ]; then
  # The tests run with a PATH holding only this directory: shell builtins only (no cat).
  IFS= read -r token < "{token}" || true
  printf '%s\n' "$token"; exit 0
fi
if [ "$1" = api ] && [ "$2" = --hostname ] && [ "$4" = user ]; then
  printf '%s\n' "$3" >> "{log}"
  {body}
fi
echo 'unexpected glab command' >&2; exit 78
"#,
            token = token.display(),
            log = f.root.join("glab-hosts.log").display(),
            body = body,
        ),
    );
}

fn set_glab_token(f: &Fixture, token: &str) {
    fs::write(f.root.join("glab-token.txt"), format!("{token}\n")).unwrap();
}

fn glab_answers(f: &Fixture) -> usize {
    glab_hosts(f).map_or(0, |log| log.lines().count())
}

fn glab_account(email: &str) -> String {
    format!(
        r#"echo '{{"username":"alice","commit_email":"{email}","email":"public@corp.example"}}'; exit 0;"#
    )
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
    assert!(stderr(&out).contains("install glab"), "{}", stderr(&out));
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
    let payload = format!(
        "refs/heads/main {oid} refs/heads/feat/work {}\n",
        "0".repeat(40)
    );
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
fn a_host_gh_is_logged_in_to_is_never_treated_as_gitlab() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    glab_ok(&f);
    gh_logged_in_to(&f, "ghe.corp.example");
    let repo = work_repo(&f, "ghe", "https://ghe.corp.example/tester/app.git");

    // gh is authenticated for this host, so it is a GitHub: glab is not asked. Only github.com accounts can be
    // verified, so the commit is refused (fail closed) with a message that says why.
    for email in [EMAIL, "44+tester@users.noreply.github.com"] {
        let out = f.guarded(&["commit", "-m", "chore: x"], &repo, &identity(email));
        refused(out.clone());
        assert!(stderr(&out).contains("only github.com"), "{}", stderr(&out));
    }
    assert_eq!(
        glab_hosts(&f),
        None,
        "glab must not be asked about a host gh is logged in to"
    );

    // An explicit scope is the way out for such a host.
    write_rules(&f, GHE_PASSTHROUGH);
    accepted(f.guarded(&["commit", "-m", "chore: x"], &repo, &identity(EMAIL)));
}

#[test]
fn deciding_the_provider_never_contacts_a_server() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    glab_ok(&f);
    gh_logged_in_to(&f, "ghe.corp.example");
    let gitlab = work_repo(&f, "gl", "git@gitlab.corp.example:team/app.git");
    accepted(f.guarded(&["commit", "-m", "仕事の変更"], &gitlab, &identity(EMAIL)));
    let github = work_repo(&f, "gh", "https://github.com/tester/app.git");
    accepted(f.guarded(&["commit", "-m", "chore: x"], &github, &OWN_GITHUB));
    // `gh auth status` validates the token online; only the local credential lookup is allowed for deciding.
    let calls = gh_calls(&f);
    assert!(!calls.contains("auth status"), "{calls}");
    assert!(
        calls.contains("auth token --hostname gitlab.corp.example"),
        "{calls}"
    );
}

fn cli(f: &Fixture, repo: &std::path::Path, args: &[&str]) -> std::process::Output {
    f.command(
        &f.guard_root().join("bin/commitguard"),
        args,
        repo,
        &[],
        None,
    )
}

#[test]
fn the_account_is_asked_of_the_server_once_and_then_served_from_the_cache() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    install_glab(&f, &glab_account(EMAIL));
    let repo = work_repo(&f, "cache", "git@gitlab.corp.example:team/app.git");
    // One commit runs several hooks; the first use asks the server, nothing after that does.
    accepted(f.guarded(&["commit", "-m", "one"], &repo, &identity(EMAIL)));
    assert_eq!(glab_answers(&f), 1, "{:?}", glab_hosts(&f));
    fs::write(repo.join("b.txt"), "y\n").unwrap();
    f.raw(&["add", "b.txt"], &repo, &[]);
    accepted(f.guarded(&["commit", "-m", "two"], &repo, &identity(EMAIL)));
    assert_eq!(glab_answers(&f), 1);

    // Offline (the server no longer answers): the cached account keeps working, and still refuses a wrong email.
    install_glab(&f, "echo 'offline' >&2; exit 1;");
    fs::write(repo.join("c.txt"), "z\n").unwrap();
    f.raw(&["add", "c.txt"], &repo, &[]);
    accepted(f.guarded(&["commit", "-m", "three"], &repo, &identity(EMAIL)));
    refused(f.guarded(
        &["commit", "--allow-empty", "-m", "four"],
        &repo,
        &identity("someone@else.example"),
    ));
    assert_eq!(
        glab_answers(&f),
        1,
        "the offline glab must not even be asked"
    );

    // The same account is shared by every repository on the host.
    let other = work_repo(&f, "cache2", "https://gitlab.corp.example/team/other.git");
    accepted(f.guarded(&["commit", "-m", "five"], &other, &identity(EMAIL)));
    assert_eq!(glab_answers(&f), 1);
}

#[test]
fn a_different_token_does_not_reuse_the_cached_account() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    install_glab(&f, &glab_account(EMAIL));
    let repo = work_repo(&f, "token", "git@gitlab.corp.example:team/app.git");
    accepted(f.guarded(&["commit", "-m", "one"], &repo, &identity(EMAIL)));
    assert_eq!(glab_answers(&f), 1);

    // glab now holds another account's token: the old answer must not be trusted, the server is asked again.
    set_glab_token(&f, "token-b");
    install_glab(&f, &glab_account("bob@corp.example"));
    refused(f.guarded(
        &["commit", "--allow-empty", "-m", "two"],
        &repo,
        &identity(EMAIL),
    ));
    accepted(f.guarded(
        &["commit", "--allow-empty", "-m", "three"],
        &repo,
        &identity("bob@corp.example"),
    ));
    assert_eq!(glab_answers(&f), 2);

    // Going back to the first token finds its own cached account again, with no further question.
    set_glab_token(&f, "token-a");
    accepted(f.guarded(
        &["commit", "--allow-empty", "-m", "four"],
        &repo,
        &identity(EMAIL),
    ));
    assert_eq!(glab_answers(&f), 2);
}

#[test]
fn gitlab_account_reports_optional_login_online_and_offline() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    let repo = f.repo("account");
    let args = ["gitlab-account", "GitLab.Corp.Example"];
    let read = || {
        let out = cli(&f, &repo, &args);
        accepted(out.clone());
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let legacy = serde_json::json!({"host": "gitlab.corp.example", "email": EMAIL});
    install_glab(&f, r#"echo '{"email":"alice@corp.example"}'; exit 0;"#);
    assert_eq!(read(), legacy);
    install_glab(&f, "exit 1;");
    assert_eq!(read(), legacy);
    assert_eq!(glab_answers(&f), 1);

    set_glab_token(&f, "token-b");
    glab_ok(&f);
    let current =
        serde_json::json!({"host": "gitlab.corp.example", "login": "alice", "email": EMAIL});
    assert_eq!(read(), current);
    install_glab(&f, "exit 1;");
    assert_eq!(read(), current);
    assert_eq!(glab_answers(&f), 2);
}

#[test]
fn strict_gitlab_account_refreshes_a_changed_email() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    install_glab(&f, &glab_account(EMAIL));
    let repo = work_repo(&f, "refresh", "git@gitlab.corp.example:team/app.git");
    accepted(f.guarded(&["commit", "-m", "one"], &repo, &identity(EMAIL)));

    // The commit email is changed on GitLab. The cache keeps answering with the old one until it is refreshed.
    install_glab(
        &f,
        r#"echo '{"username":"renamed","commit_email":"new@corp.example"}'; exit 0;"#,
    );
    refused(f.guarded(
        &["commit", "--allow-empty", "-m", "two"],
        &repo,
        &identity("new@corp.example"),
    ));
    assert_eq!(glab_answers(&f), 1);

    let out = cli(
        &f,
        &repo,
        &["--strict", "gitlab-account", "gitlab.corp.example"],
    );
    accepted(out.clone());
    let expected = serde_json::json!({"host":"gitlab.corp.example","login":"renamed","email":"new@corp.example"});
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
        expected
    );
    assert_eq!(glab_answers(&f), 2);
    accepted(f.guarded(
        &["commit", "--allow-empty", "-m", "three"],
        &repo,
        &identity("new@corp.example"),
    ));
    refused(f.guarded(
        &["commit", "--allow-empty", "-m", "four"],
        &repo,
        &identity(EMAIL),
    ));
    assert_eq!(glab_answers(&f), 2);

    // Without --strict the command only reports the cached account.
    let again = cli(&f, &repo, &["gitlab-account", "gitlab.corp.example"]);
    accepted(again.clone());
    assert_eq!(again.stdout, out.stdout);
    assert_eq!(glab_answers(&f), 2);
    refused(cli(&f, &repo, &["gitlab-account"]));
    refused(cli(&f, &repo, &["gitlab-account", "not a host"]));
}

#[test]
fn no_cache_is_written_when_glab_has_no_token_or_no_email_and_the_token_is_never_stored() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    let repo = work_repo(&f, "nocache", "git@gitlab.corp.example:team/app.git");

    // Not logged in (glab holds no token for the host): refused, glab is never asked for the account.
    install_glab(&f, &glab_account(EMAIL));
    set_glab_token(&f, "");
    let out = f.guarded(&["commit", "-m", "x"], &repo, &identity(EMAIL));
    refused(out.clone());
    let text = stderr(&out);
    assert!(text.contains("not authenticated"), "{text}");
    // The error says what to run; it names a `<host>` placeholder, never the real host.
    assert!(text.contains("glab auth login --hostname <host>"), "{text}");
    assert!(!text.contains("gitlab.corp.example"), "{text}");
    assert_eq!(glab_answers(&f), 0);

    // An account without an email is not cached either, so fixing it on GitLab is picked up at once.
    set_glab_token(&f, "token-secret-value");
    install_glab(&f, r#"echo '{"username":"alice"}'; exit 0;"#);
    let no_email = f.guarded(&["commit", "-m", "x"], &repo, &identity(EMAIL));
    refused(no_email.clone());
    let text = stderr(&no_email);
    assert!(text.contains("no usable commit email"), "{text}");
    assert!(
        text.contains("commitguard --strict gitlab-account <host>"),
        "{text}"
    );
    assert!(
        !text.contains("gitlab.corp.example") && !text.contains(EMAIL),
        "{text}"
    );
    install_glab(&f, &glab_account(EMAIL));
    accepted(f.guarded(&["commit", "-m", "x"], &repo, &identity(EMAIL)));
    assert_eq!(glab_answers(&f), 2);

    // The cache file holds the email and a fingerprint, never the token.
    let state = f.home.join(".local/state/commitguard");
    let mut seen = 0;
    for entry in fs::read_dir(&state).unwrap() {
        let path = entry.unwrap().path();
        if path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("gitlab-")
        {
            seen += 1;
            let text = fs::read_to_string(&path).unwrap();
            assert!(
                text.contains(EMAIL) && !text.contains("token-secret-value"),
                "{text}"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
            }
        }
    }
    assert_eq!(seen, 1);
}
