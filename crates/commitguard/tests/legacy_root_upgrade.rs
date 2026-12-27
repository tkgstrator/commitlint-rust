#![cfg(unix)]
//! Upgrading from, and coexisting with, the former `gh-commit-identity` root.
mod common;
use common::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::Output,
};

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn write_json(path: &Path, value: &Value) {
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}
fn global(f: &Fixture, key: &str) -> String {
    f.raw(&["config", "--global", "--get", key], &f.root, &[])
}
/// Refusal for the stated reason, so an unrelated failure cannot pass.
fn refused_with(output: Output, reason: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    refused(output);
    assert!(stderr.contains(reason), "expected {reason:?}: {stderr}");
}
/// Every entry below `root`, without following symlinks.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut entries = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let kind = fs::symlink_metadata(&path).unwrap().file_type();
        let content = if kind.is_symlink() {
            fs::read_link(&path)
                .unwrap()
                .into_os_string()
                .into_encoded_bytes()
        } else if kind.is_dir() {
            pending.extend(fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            Vec::new()
        } else {
            fs::read(&path).unwrap()
        };
        entries.insert(path, content);
    }
    entries
}
/// An executable that appends one line to `log` per run, then exits `code`.
fn counter(path: &Path, log: &Path, code: i32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    executable(
        path,
        &format!(
            "#!/bin/sh\nprintf 'ran\\n' >> '{}'\nexit {code}\n",
            log.display()
        ),
    );
}
fn runs(log: &Path) -> usize {
    fs::read_to_string(log).unwrap_or_default().lines().count()
}

#[test]
fn upgrade_carries_records_over_without_chaining_into_the_former_guard() {
    let f = Fixture::new();
    let chain = f.root.join("original hooks");
    fs::create_dir(&chain).unwrap();
    let ran = f.root.join("original hook runs");
    executable(
        &chain.join("pre-commit"),
        &format!("#!/bin/sh\nprintf 'ran\\n' >> '{}'\n", ran.display()),
    );
    f.raw(
        &[
            "config",
            "--global",
            "core.hooksPath",
            &chain.display().to_string(),
        ],
        &f.root,
        &[],
    );
    fs::write(f.home.join(".zshrc"), "export BEFORE=1\n").unwrap();
    accepted(f.canonical_install(&[]));
    f.use_legacy_layout();
    let rc = f.home.join(".zshrc");
    fs::write(&rc, fs::read_to_string(&rc).unwrap() + "export AFTER=1\n").unwrap();
    let old_config = f.legacy_guard_root().join("config.json");
    let mut old = read_json(&old_config);
    assert_eq!(old["root"], f.legacy_guard_root().display().to_string());
    assert_eq!(old["previous_hooks"], chain.display().to_string());
    old["repo_hooks"] = json!({"/fixture/other/.git": "/fixture/other hooks"});
    // A missing record is rediscovered from Git, which names the old wrapper.
    old["verify_programs"] = json!({"openpgp": "/fixture/gpg", "x509": "/fixture/gpgsm"});
    old["user_metadata"] = json!({"keep": "unchanged"});
    old["protected_branches"] = json!(["trunk", "release/*"]);
    write_json(&old_config, &old);
    let old_bytes = fs::read(&old_config).unwrap();

    // Setup normally runs with the former guarded Git still first on PATH.
    let shim = f.legacy_guard_root().join("bin");
    let path = format!("{}:{}", shim.display(), f.bin.display());
    let upgrade = || {
        accepted(f.command(
            canonical_exe(),
            &["install", "--home", &f.home.display().to_string()],
            &f.root,
            &[("PATH", &path)],
            None,
        ));
    };
    upgrade();

    let config = read_json(&f.guard_root().join("config.json"));
    assert_eq!(config["root"], f.guard_root().display().to_string());
    for key in [
        "git",
        "previous_hooks",
        "repo_hooks",
        "user_metadata",
        "protected_branches",
    ] {
        assert_eq!(config[key], old[key], "{key}");
    }
    assert_eq!(config["verify_programs"]["openpgp"], "/fixture/gpg");
    let ssh = config["verify_programs"]["ssh"].as_str().unwrap();
    assert!(!ssh.contains("gh-commit-identity"), "{ssh}");

    let root = f.guard_root();
    assert_eq!(
        global(&f, "core.hooksPath"),
        root.join("hooks").display().to_string()
    );
    for (key, wrapper) in [
        ("gpg.program", "sign-openpgp"),
        ("gpg.openpgp.program", "sign-openpgp"),
        ("gpg.ssh.program", "sign-ssh"),
        ("gpg.x509.program", "sign-x509"),
    ] {
        assert_eq!(global(&f, key), root.join(wrapper).display().to_string());
    }
    let managed: Vec<_> = SHELLS
        .iter()
        .map(|file| f.home.join(file))
        .chain([f.codex.join("AGENTS.md"), f.home.join(".claude/CLAUDE.md")])
        .collect();
    let contents = || -> Vec<String> {
        managed
            .iter()
            .map(|path| fs::read_to_string(path).unwrap())
            .collect()
    };
    let upgraded = contents();
    for text in &upgraded {
        assert!(!text.contains("gh-commit-"), "{text}");
    }
    for text in &upgraded[..SHELLS.len()] {
        assert_eq!(text.matches("export PATH=").count(), 1, "{text}");
        assert_eq!(text.matches("# commitguard PATH").count(), 1, "{text}");
    }
    let rc = fs::read_to_string(&rc).unwrap();
    assert!(
        rc.starts_with("export BEFORE=1\n# commitguard PATH\n"),
        "{rc}"
    );
    assert!(
        rc.ends_with("# /commitguard PATH\nexport AFTER=1\n"),
        "{rc}"
    );

    // Shells opened earlier still resolve the former tree, so it stays intact.
    assert_eq!(fs::read(&old_config).unwrap(), old_bytes);
    assert!(shim.join("git").is_file());
    upgrade();
    assert_eq!(contents(), upgraded);
    assert_eq!(read_json(&root.join("config.json")), config);

    // Either entry point enforces policy and runs the original chain once.
    let repo = f.repo("upgraded commits");
    for (index, git) in [root.join("bin/git"), shim.join("git")].iter().enumerate() {
        let commit = |message: &str| {
            f.command(
                git,
                &["commit", "--allow-empty", "-m", message],
                &repo,
                &[],
                None,
            )
        };
        accepted(commit("fix: commit after upgrade"));
        assert_eq!(fs::read_to_string(&ran).unwrap().lines().count(), index + 1);
        let head = f.raw(&["rev-parse", "HEAD"], &repo, &[]);
        refused(commit("not conventional"));
        assert_eq!(f.raw(&["rev-parse", "HEAD"], &repo, &[]), head);
        // The refused commit reached pre-commit too; count only accepted ones.
        fs::write(&ran, "ran\n".repeat(index + 1)).unwrap();
    }
}

#[test]
fn unrelated_or_malformed_former_state_is_refused_without_activation() {
    for (file, body) in [
        (
            "config.json",
            r#"{"git":"/usr/bin/git","gh":"/bin/gh","root":"/unrelated/guard"}"#,
        ),
        ("config.json", "not json"),
        (".zshrc", "# gh-commit-identity PATH\nexport PATH=x\n"),
    ] {
        let f = Fixture::new();
        let target = if file == "config.json" {
            fs::create_dir_all(f.legacy_guard_root()).unwrap();
            f.legacy_guard_root().join(file)
        } else {
            f.home.join(file)
        };
        fs::write(&target, body).unwrap();
        let before = fs::read(&f.global).unwrap();
        refused(f.canonical_install(&[]));
        assert_eq!(fs::read(&f.global).unwrap(), before);
        assert_eq!(fs::read_to_string(&target).unwrap(), body);
        assert!(!f.guard_root().join("bin/git").exists());
    }
}

#[test]
fn container_upgrade_reads_only_its_own_former_root() {
    let f = Fixture::new();
    let repo = f.repo("container upgrade");
    let args = ["--container", "--repo", &repo.display().to_string()];
    let protected = f.home.join(".codex");
    fs::create_dir_all(&protected).unwrap();
    fs::create_dir_all(f.legacy_guard_root().parent().unwrap()).unwrap();
    symlink(&protected, f.legacy_guard_root()).unwrap();
    refused(f.install(&args));
    assert!(!f.guard_root().exists());
    fs::remove_file(f.legacy_guard_root()).unwrap();

    fs::create_dir(f.legacy_guard_root()).unwrap();
    write_json(
        &f.legacy_guard_root().join("config.json"),
        &json!({"schema_version":1,"git":f.git,"gh":f.bin.join("gh"),"root":f.legacy_guard_root(),"user_metadata":"container"}),
    );
    accepted(f.install(&args));
    let config = read_json(&f.guard_root().join("config.json"));
    assert_eq!(config["user_metadata"], "container");
}

#[test]
fn fix_discovers_the_former_guard_only_while_the_new_one_is_absent() {
    let f = Fixture::new();
    let repo = f.repo("fix discovery");
    f.commit(&repo, "feat: published base", &[]);
    let remote = f.bare("fix remote");
    f.raw(
        &["remote", "add", "origin", remote.to_str().unwrap()],
        &repo,
        &[],
    );
    f.raw(&["push", "-q", "origin", "main"], &repo, &[]);
    f.commit(&repo, "not conventional", &[]);
    accepted(f.canonical_install(&[]));
    f.use_legacy_layout();
    // The new parent alone, as created by other tooling, is not an installation.
    fs::create_dir_all(f.guard_root()).unwrap();
    let plan = |name: &str| {
        let path = f.root.join(name);
        let args = [
            "fix",
            "--range",
            "HEAD~1..HEAD",
            "--plan",
            path.to_str().unwrap(),
        ];
        (f.canonical(&args, &repo, &[], None), path)
    };
    let (output, path) = plan("former.json");
    accepted(output);
    let mut proposal = read_json(&path);
    proposal["candidates"][0]["message"] = json!("fix: repaired wording\n");
    write_json(&path, &proposal);
    let apply = || {
        f.canonical(
            &["fix", "--apply", path.to_str().unwrap()],
            &repo,
            &[],
            None,
        )
    };

    // A broken new configuration fails closed instead of selecting the old one.
    let config = f.guard_root().join("config.json");
    let former = f.legacy_guard_root().join("config.json");
    fs::write(&config, "malformed").unwrap();
    refused(plan("broken.json").0);
    fs::remove_file(&config).unwrap();
    symlink(f.root.join("missing"), &config).unwrap();
    refused(plan("dangling.json").0);
    fs::remove_file(&config).unwrap();
    accepted(apply());
    assert_eq!(
        f.raw(&["show", "-s", "--format=%s"], &repo, &[]),
        "fix: repaired wording"
    );

    // With both present the new configuration wins over a broken former one.
    accepted(f.canonical_install(&[]));
    fs::write(&former, "malformed").unwrap();
    f.commit(&repo, "still not conventional", &[]);
    accepted(plan("current.json").0);
}

#[test]
fn plan_from_the_former_guard_is_stale_after_upgrade() {
    let f = Fixture::new();
    let repo = f.repo("stale plan");
    f.commit(&repo, "feat: published base", &[]);
    let remote = f.bare("stale remote");
    f.raw(
        &["remote", "add", "origin", remote.to_str().unwrap()],
        &repo,
        &[],
    );
    f.raw(&["push", "-q", "origin", "main"], &repo, &[]);
    let tip = f.commit(&repo, "not conventional", &[]);
    accepted(f.canonical_install(&[]));
    f.use_legacy_layout();
    let path = f.root.join("plan.json");
    let path = path.to_str().unwrap();
    accepted(f.canonical(
        &["fix", "--range", "HEAD~1..HEAD", "--plan", path],
        &repo,
        &[],
        None,
    ));
    let mut proposal = read_json(Path::new(path));
    proposal["candidates"][0]["message"] = json!("fix: repaired wording\n");
    write_json(Path::new(path), &proposal);
    accepted(f.canonical_install(&[]));
    refused(f.canonical(&["fix", "--apply", path], &repo, &[], None));
    assert_eq!(f.raw(&["rev-parse", "HEAD"], &repo, &[]), tip);
}

#[test]
fn unusable_new_configuration_never_falls_back_to_the_former_guard() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    f.use_legacy_layout();
    let guard = f.guard_root();
    let config = guard.join("config.json");
    let missing = f.root.join("missing target");
    for case in ["dangling", "directory", "malformed", "blocked parent"] {
        let (reason, fix_reason) = match case {
            "malformed" => (
                "existing guard configuration is malformed",
                "invalid guard configuration",
            ),
            "blocked parent" => (
                "cannot inspect guard configuration",
                "cannot inspect guard configuration",
            ),
            _ => (
                "cannot read existing guard configuration",
                "cannot read guard configuration",
            ),
        };
        if case == "blocked parent" {
            fs::create_dir_all(guard.parent().unwrap()).unwrap();
            fs::write(&guard, "not a directory").unwrap();
        } else {
            fs::create_dir_all(&guard).unwrap();
        }
        match case {
            "dangling" => symlink(&missing, &config).unwrap(),
            "directory" => fs::create_dir(&config).unwrap(),
            "malformed" => fs::write(&config, "not json").unwrap(),
            _ => {}
        }
        // Covers the former tree, Git configuration, shells and instructions.
        let before = snapshot(&f.home);
        refused_with(f.canonical_install(&[]), reason);
        assert_eq!(snapshot(&f.home), before, "{case}");
        assert!(!missing.exists());
        refused_with(f.canonical(&["fix"], &f.root, &[], None), fix_reason);
        fs::remove_dir_all(guard.parent().unwrap()).unwrap();
    }
    accepted(f.canonical_install(&[]));
}

#[test]
fn unsupported_configuration_versions_are_refused_before_activation() {
    for former in [false, true] {
        let f = Fixture::new();
        accepted(f.canonical_install(&[]));
        let mut root = f.guard_root();
        if former {
            f.use_legacy_layout();
            root = f.legacy_guard_root();
        }
        let path = root.join("config.json");
        let original = read_json(&path);
        for version in [json!(2), json!(0), json!("1"), json!(null)] {
            let mut config = original.clone();
            config["schema_version"] = version.clone();
            write_json(&path, &config);
            let before = snapshot(&f.home);
            for args in [&[][..], &["--skills-only"]] {
                refused_with(
                    f.canonical_install(args),
                    "unsupported existing guard configuration version",
                );
                assert_eq!(snapshot(&f.home), before, "{version}");
            }
        }
        // Records from before versioning carry no field and stay supported.
        let mut config = original.clone();
        config.as_object_mut().unwrap().remove("schema_version");
        write_json(&path, &config);
        accepted(f.canonical_install(&[]));
        let config = read_json(&f.guard_root().join("config.json"));
        assert_eq!(config["schema_version"], 1);
    }
}

#[test]
fn fix_refuses_an_implicit_configuration_naming_another_root() {
    const MISMATCH: &str = "installed fix configuration root mismatch";
    // Reached only once discovery has accepted the configuration.
    const DISCOVERED: &str = "fix requires --range";
    let f = Fixture::new();
    let fix = |args: &[&str]| f.canonical(args, &f.root, &[], None);
    accepted(f.canonical_install(&[]));
    f.use_legacy_layout();
    let former = f.legacy_guard_root();
    let current = f.guard_root();
    let check = |found: &Path, other: &Path| {
        let path = found.join("config.json");
        let mut config = read_json(&path);
        refused_with(fix(&["fix"]), DISCOVERED);
        config["root"] = json!(other);
        write_json(&path, &config);
        refused_with(fix(&["fix"]), MISMATCH);
        // The installed executable discovers the same file beside itself.
        let installed = found.join("bin/commitguard");
        refused_with(
            f.command(&installed, &["fix"], &f.root, &[], None),
            MISMATCH,
        );
        // An explicitly named file is the caller's choice.
        refused_with(
            fix(&["--config", path.to_str().unwrap(), "fix"]),
            DISCOVERED,
        );
        config["root"] = json!(found);
        write_json(&path, &config);
        refused_with(fix(&["fix"]), DISCOVERED);
    };
    check(&former, &current);
    accepted(f.canonical_install(&[]));
    check(&current, &former);
}

/// Two repositories with counting user hooks: one keeps them in `.git/hooks`
/// while its saved record names a guard, the other has a legitimate record.
struct SavedRecords {
    f: Fixture,
    recorded: PathBuf,
    mapped: PathBuf,
    user_hooks: PathBuf,
    default_runs: PathBuf,
    mapped_runs: PathBuf,
    /// Every spelling of a guard hook directory that must not be chained.
    guards: Vec<PathBuf>,
}
impl SavedRecords {
    fn new() -> Self {
        let f = Fixture::new();
        let default_runs = f.root.join("default hook runs");
        let mapped_runs = f.root.join("mapped hook runs");
        let recorded = f.repo("recorded guard");
        counter(&recorded.join(".git/hooks/pre-commit"), &default_runs, 0);
        let mapped = f.repo("recorded user hooks");
        let user_hooks = f.root.join("user hooks");
        counter(&user_hooks.join("pre-commit"), &mapped_runs, 0);
        accepted(f.canonical_install(&[]));
        f.use_legacy_layout();
        let former = f.legacy_guard_root().join("hooks");
        let alias = f.root.join("alias to former hooks");
        symlink(&former, &alias).unwrap();
        let guards = vec![
            former,
            f.guard_root().join("hooks"),
            f.home.join(".codex/git-identity-guard/hooks"),
            "~/.local/share/gh-commit-identity/guard/hooks".into(),
            alias,
        ];
        Self {
            f,
            recorded,
            mapped,
            user_hooks,
            default_runs,
            mapped_runs,
            guards,
        }
    }
    /// Hooks look records up by the resolved Git directory.
    fn key(repo: &Path) -> String {
        let path = repo.join(".git").canonicalize().unwrap();
        path.to_str().unwrap().to_owned()
    }
    fn naming(&self, config: &Value, guard: &Path) -> Value {
        let mut config = config.clone();
        config["previous_hooks"] = json!(guard);
        config["repo_hooks"] =
            json!({Self::key(&self.recorded): guard, Self::key(&self.mapped): self.user_hooks});
        config
    }
    /// Commits in both repositories; each user hook runs exactly once.
    fn commit_runs_each_hook_once(&self, label: &Path) {
        for (repo, log) in [
            (&self.recorded, &self.default_runs),
            (&self.mapped, &self.mapped_runs),
        ] {
            let before = runs(log);
            accepted(self.f.guarded(
                &["commit", "--allow-empty", "-m", "fix: run user hooks once"],
                repo,
                &[],
            ));
            assert_eq!(runs(log), before + 1, "{label:?} {repo:?}");
        }
    }
}

#[test]
fn saved_records_naming_a_guard_are_not_carried_over() {
    let records = SavedRecords::new();
    let f = &records.f;
    // Real verifiers that setup can find once a wrapper record is dropped.
    let verified = f.root.join("verifier runs");
    for tool in ["gpg", "ssh-keygen"] {
        counter(&f.bin.join(tool), &verified, 23);
    }
    let (former, current) = (f.legacy_guard_root(), f.guard_root());
    let original = read_json(&former.join("config.json"));
    for guard in &records.guards {
        let mut old = records.naming(&original, guard);
        old["verify_programs"] = json!({
            "openpgp": former.join("sign-openpgp"),
            "ssh": current.join("sign-ssh"),
            "x509": "/fixture/gpgsm",
        });
        write_json(&former.join("config.json"), &old);
        let _ = fs::remove_dir_all(current.parent().unwrap());
        accepted(f.canonical_install(&[]));
        let config = read_json(&current.join("config.json"));
        assert_eq!(config["previous_hooks"], Value::Null, "{guard:?}");
        assert_eq!(
            config["repo_hooks"],
            json!({SavedRecords::key(&records.mapped): records.user_hooks}),
            "{guard:?}"
        );
        for (kind, tool) in [("openpgp", "gpg"), ("ssh", "ssh-keygen")] {
            let found = f.bin.join(tool).canonicalize().unwrap();
            assert_eq!(config["verify_programs"][kind], json!(found));
        }
        assert_eq!(config["verify_programs"]["x509"], "/fixture/gpgsm");
    }
    records.commit_runs_each_hook_once(Path::new("installed"));
    let args = ["--verify", "signature", "data"];
    let output = f.command(&current.join("sign-openpgp"), &args, &f.root, &[], None);
    assert_eq!(output.status.code(), Some(23));
    assert_eq!(runs(&verified), 1);
}

#[test]
fn active_records_naming_a_guard_are_never_chained() {
    let records = SavedRecords::new();
    let f = &records.f;
    accepted(f.canonical_install(&[]));
    let path = f.guard_root().join("config.json");
    let original = read_json(&path);
    for guard in &records.guards {
        write_json(&path, &records.naming(&original, guard));
        records.commit_runs_each_hook_once(guard);
    }
    // A repository still configured with the former hooks path is no exception.
    let former = f.legacy_guard_root();
    for repo in [&records.recorded, &records.mapped] {
        let hooks = former.join("hooks");
        f.raw(
            &["config", "core.hooksPath", hooks.to_str().unwrap()],
            repo,
            &[],
        );
    }
    records.commit_runs_each_hook_once(Path::new("local core.hooksPath"));

    let mut config = original.clone();
    config["verify_programs"]["openpgp"] = json!(former.join("sign-openpgp"));
    write_json(&path, &config);
    let wrapper = f.guard_root().join("sign-openpgp");
    refused_with(
        f.command(&wrapper, &["--verify", "signature"], &f.root, &[], None),
        "recursive verification backend is forbidden",
    );
}

#[test]
fn ambiguous_managed_blocks_are_refused_and_inline_mentions_kept() {
    let f = Fixture::new();
    let rc = f.home.join(".zshrc");
    let nested = "mine\n# gh-commit-identity PATH\n# commitguard PATH\nx\n# /commitguard PATH\n# /gh-commit-identity PATH\n";
    fs::write(&rc, nested).unwrap();
    let before = fs::read(&f.global).unwrap();
    refused_with(
        f.canonical_install(&[]),
        "malformed managed shell block: unmatched marker at line 3",
    );
    assert_eq!(fs::read_to_string(&rc).unwrap(), nested);
    assert_eq!(fs::read(&f.global).unwrap(), before);
    let mention = "echo '# gh-commit-identity PATH' # commitguard PATH\r\n";
    fs::write(&rc, mention).unwrap();
    accepted(f.canonical_install(&[]));
    let text = fs::read_to_string(&rc).unwrap();
    // The user's line keeps CRLF; the generated shell block is LF.
    assert!(
        text.starts_with(&format!("{mention}# commitguard PATH\nexport PATH=")),
        "{text}"
    );
    assert!(text.ends_with("# /commitguard PATH\n"), "{text}");
}

/// Shells read `\r` as part of a word, so a CRLF profile must not leak it into
/// the generated assignment, while the user's own lines stay as written.
#[test]
fn crlf_shell_profiles_export_a_clean_path() {
    let f = Fixture::new();
    let user = "export BEFORE=1\r\n";
    let block =
        |name: &str| format!("# {name} PATH\r\nexport PATH=stale:\"$PATH\"\r\n# /{name} PATH\r\n");
    // Appended (terminated or not), and replaced under either marker generation.
    let cases = [
        (".zshrc", user.to_owned(), user, ""),
        (
            ".zprofile",
            "export BEFORE=1\r\nexport LAST=1".into(),
            user,
            "",
        ),
        (
            ".profile",
            format!("{user}{}{user}", block("commitguard")),
            user,
            user,
        ),
        (
            ".bashrc",
            format!("{user}{}{user}", block("gh-commit-identity")),
            user,
            user,
        ),
    ];
    for (file, original, ..) in &cases {
        fs::write(f.home.join(file), original).unwrap();
    }
    accepted(f.canonical_install(&[]));
    let bin = f.guard_root().join("bin");
    let generated = format!(
        "# commitguard PATH\nexport PATH='{}':\"$PATH\"\n# /commitguard PATH\n",
        bin.display()
    );
    let expected = [
        format!("{user}{generated}"),
        format!("export BEFORE=1\r\nexport LAST=1\n{generated}"),
        format!("{user}{generated}{user}"),
        format!("{user}{generated}{user}"),
    ];
    for ((file, ..), expected) in cases.iter().zip(&expected) {
        let profile = f.home.join(file);
        let output = f.command(
            Path::new("/bin/sh"),
            &[
                "-c",
                ". \"$1\"; printf %s \"$PATH\"",
                "sh",
                profile.to_str().unwrap(),
            ],
            &f.root,
            &[],
            None,
        );
        let path = format!("{}:{}", bin.display(), f.bin.display());
        assert_eq!(output.stdout, path.as_bytes(), "{file}");
        assert_eq!(&fs::read_to_string(&profile).unwrap(), expected, "{file}");
    }
    accepted(f.canonical_install(&[]));
    for ((file, ..), expected) in cases.iter().zip(&expected) {
        assert_eq!(&fs::read_to_string(f.home.join(file)).unwrap(), expected);
    }
}

#[test]
fn verifier_fallback_skips_managed_wrappers_on_path() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    let root = f.guard_root();
    let (shadow, genuine) = (f.root.join("shadow bin"), f.root.join("genuine bin"));
    fs::create_dir_all(&shadow).unwrap();
    let verified = f.root.join("verifier runs");
    let tools = [
        ("openpgp", "gpg", "sign-openpgp"),
        ("ssh", "ssh-keygen", "sign-ssh"),
        ("x509", "gpgsm", "sign-x509"),
    ];
    for (_, tool, wrapper) in tools {
        symlink(root.join(wrapper), shadow.join(tool)).unwrap();
        counter(&genuine.join(tool), &verified, 23);
    }
    // Without saved records, and with Git naming the wrappers, setup searches PATH.
    let path = root.join("config.json");
    let mut config = read_json(&path);
    config["verify_programs"] = json!({});
    write_json(&path, &config);
    let search = format!(
        "{}:{}:{}",
        shadow.display(),
        genuine.display(),
        f.bin.display()
    );
    accepted(f.command(
        canonical_exe(),
        &["install", "--home", &f.home.display().to_string()],
        &f.root,
        &[("PATH", &search)],
        None,
    ));
    let config = read_json(&path);
    for (kind, tool, _) in tools {
        let found = genuine.join(tool).canonicalize().unwrap();
        assert_eq!(config["verify_programs"][kind], json!(found), "{kind}");
    }
    let args = ["--verify", "signature", "data"];
    let output = f.command(&root.join("sign-openpgp"), &args, &f.root, &[], None);
    assert_eq!(output.status.code(), Some(23));
    assert_eq!(runs(&verified), 1);
}
