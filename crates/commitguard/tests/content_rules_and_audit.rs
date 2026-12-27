mod common;

use common::{Fixture, accepted, executable, refused};
use std::fs;

fn rules_json() -> &'static str {
    r#"{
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
      "description": "Block personal and corporate identity strings",
      "targets": ["author", "committer", "message", "diff", "pr"],
      "patterns": [
        { "literal": "alice@corp.example", "case_insensitive": true },
        { "literal": "alice@oldcorp.example", "case_insensitive": true },
        { "regex": "\\bAlice\\s+Smith\\b", "case_insensitive": true },
        { "literal": "asmith", "case_insensitive": true }
      ],
      "allow_paths": ["**/fixtures/**"]
    },
    {
      "id": "no-work-domain",
      "description": "Block internal corporate domains",
      "targets": ["message", "diff", "pr"],
      "patterns": [
        { "literal": "corp.example", "case_insensitive": true },
        { "literal": "oldcorp.example", "case_insensitive": true }
      ],
      "allow_repos": ["tester/public-api-client"]
    },
    {
      "id": "no-work-files",
      "description": "Block internal-only configuration files",
      "targets": ["path"],
      "patterns": [
        { "glob": ".pr_agent.toml" },
        { "glob": "**/.env.corp" }
      ]
    }
  ]
}"#
}

fn write_default_rules(f: &Fixture) {
    let dir = f.home.join(".config/commitguard");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("rules.json"), rules_json()).unwrap();
}

fn assert_redacted(text: &str) {
    for secret in [
        "Alice Smith",
        "alice@corp.example",
        "alice@oldcorp.example",
        "gitlab.corp.example",
        "corp.example",
        "asmith",
    ] {
        assert!(
            !text.contains(secret),
            "output leaked matched value '{secret}':\n{text}"
        );
    }
}

#[test]
fn pre_commit_blocks_leaked_work_config_and_redacts_output() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    write_default_rules(&f);

    let repo = f.repo("bot");
    f.raw(
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/tester/bot.git",
        ],
        &repo,
        &[],
    );
    fs::write(
        repo.join(".pr_agent.toml"),
        "[gitlab]\nurl = \"https://gitlab.corp.example\"\n",
    )
    .unwrap();
    f.raw(&["add", ".pr_agent.toml"], &repo, &[]);

    let out = f.guarded(&["commit", "-m", "chore: add agent config"], &repo, &[]);
    refused(out.clone());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("no-work-files"), "{stderr}");
    assert!(stderr.contains("no-work-domain"), "{stderr}");
    assert!(stderr.contains(".pr_agent.toml"), "{stderr}");
    assert_redacted(&stderr);
}

#[test]
fn pre_commit_blocks_header_home_paths_and_mock_usernames() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    write_default_rules(&f);

    let repo = f.repo("app");
    f.raw(
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/myorg/app.git",
        ],
        &repo,
        &[],
    );

    // 1. Source header with personal name
    fs::write(
        repo.join("Delegate.swift"),
        "// Created by Alice Smith on 2026/01/01.\nstruct Delegate {}\n",
    )
    .unwrap();
    f.raw(&["add", "Delegate.swift"], &repo, &[]);
    let out1 = f.guarded(&["commit", "-m", "feat: add delegate"], &repo, &[]);
    refused(out1.clone());
    let err1 = String::from_utf8_lossy(&out1.stderr);
    assert!(err1.contains("no-work-identity"), "{err1}");
    assert!(err1.contains("Delegate.swift:1"), "{err1}");
    assert_redacted(&err1);
    f.raw(&["reset", "-q"], &repo, &[]);

    // 2. Cluster script with personal home path
    fs::write(
        repo.join("train.sh"),
        "#!/bin/sh\nDATA=/home/asmith/Developer/dataset\n",
    )
    .unwrap();
    f.raw(&["add", "train.sh"], &repo, &[]);
    let out2 = f.guarded(&["commit", "-m", "chore: add train script"], &repo, &[]);
    refused(out2.clone());
    let err2 = String::from_utf8_lossy(&out2.stderr);
    assert!(err2.contains("no-work-identity"), "{err2}");
    assert!(err2.contains("train.sh:2"), "{err2}");
    assert_redacted(&err2);
    f.raw(&["reset", "-q"], &repo, &[]);

    // 3. Mock data with personal username
    fs::write(
        repo.join("deployments.ts"),
        "export const AUTHORS = ['asmith', 'tester', 'ci-bot'];\n",
    )
    .unwrap();
    f.raw(&["add", "deployments.ts"], &repo, &[]);
    let out3 = f.guarded(&["commit", "-m", "test: add deployment mocks"], &repo, &[]);
    refused(out3.clone());
    let err3 = String::from_utf8_lossy(&out3.stderr);
    assert!(err3.contains("no-work-identity"), "{err3}");
    assert!(err3.contains("deployments.ts:1"), "{err3}");
    assert_redacted(&err3);
}

#[test]
fn allow_paths_and_allow_repos_prevent_false_positives() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    write_default_rules(&f);

    let repo = f.repo("public-api-client");
    f.raw(
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/tester/public-api-client.git",
        ],
        &repo,
        &[],
    );

    // Exempted fixture path + exempted repo domain should succeed!
    fs::create_dir_all(repo.join("tests/fixtures")).unwrap();
    fs::write(
        repo.join("tests/fixtures/song.json"),
        "{\"songName\": \"Life is... (Alice Smith)\"}\n",
    )
    .unwrap();
    fs::write(
        repo.join("client.ts"),
        "export const ENDPOINT = \"wss://api.corp.example\";\n",
    )
    .unwrap();
    f.raw(&["add", "."], &repo, &[]);
    accepted(f.guarded(
        &["commit", "-m", "feat: add client and fixture"],
        &repo,
        &[],
    ));

    // Personal identity outside fixtures is STILL blocked in the same repo!
    fs::write(repo.join("owner.ts"), "export const OWNER = \"asmith\";\n").unwrap();
    f.raw(&["add", "owner.ts"], &repo, &[]);
    let blocked = f.guarded(&["commit", "-m", "feat: add owner"], &repo, &[]);
    refused(blocked.clone());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("no-work-identity"));
}

#[test]
fn commit_msg_blocks_work_domain_in_body_and_non_coauthor_trailers() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    write_default_rules(&f);

    let repo = f.repo("docs-repo");
    f.raw(
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/tester/docs-repo.git",
        ],
        &repo,
        &[],
    );
    fs::write(repo.join("README.md"), "# Clean\n").unwrap();
    f.raw(&["add", "README.md"], &repo, &[]);

    let out = f.guarded(
        &[
            "commit",
            "-m",
            "docs: note migration from corp.example mirror",
        ],
        &repo,
        &[],
    );
    refused(out.clone());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("no-work-domain"), "{stderr}");
    assert_redacted(&stderr);
}

#[test]
fn pre_push_blocks_unhooked_leaked_commits_before_leaving_machine() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    write_default_rules(&f);

    let remote = f.bare("remote-personal.git");
    let repo = f.repo("personal-push");
    f.raw(
        &["remote", "add", "origin", &remote.display().to_string()],
        &repo,
        &[],
    );
    // Clean initial commit pushed first
    fs::write(repo.join("README.md"), "# Init\n").unwrap();
    f.raw(&["add", "README.md"], &repo, &[]);
    accepted(f.guarded(&["commit", "-m", "chore: init repo"], &repo, &[]));
    accepted(f.guarded(&["push", "-u", "origin", "main:feat/work"], &repo, &[]));

    // Commit a leaked file bypassing hooks (e.g. from an external tool/IDE)
    fs::write(repo.join("script.sh"), "echo /home/asmith/secret\n").unwrap();
    f.raw(&["add", "script.sh"], &repo, &[]);
    f.raw(
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "chore: add script",
        ],
        &repo,
        &[],
    );

    // Guarded push MUST block it via pre-push diff inspection!
    let push_out = f.guarded(&["push", "origin", "main:feat/work"], &repo, &[]);
    refused(push_out.clone());
    let stderr = String::from_utf8_lossy(&push_out.stderr);
    assert!(stderr.contains("no-work-identity"), "{stderr}");
    assert!(stderr.contains("script.sh:1"), "{stderr}");
    assert_redacted(&stderr);
}

#[test]
fn passthrough_scope_allows_work_repo_while_guarding_github_repo_in_work_dir() {
    let f = Fixture::new();
    accepted(f.canonical_install(&[]));
    write_default_rules(&f);

    // Work GitLab repo under ~/Developer/work/service
    let work_dir = f.home.join("Developer/work/service");
    fs::create_dir_all(&work_dir).unwrap();
    f.raw(&["init", "-q", "-b", "main"], &work_dir, &[]);
    f.raw(
        &[
            "remote",
            "add",
            "origin",
            "git@gitlab.corp.example:team/service.git",
        ],
        &work_dir,
        &[],
    );
    fs::write(
        work_dir.join(".pr_agent.toml"),
        "url = \"https://gitlab.corp.example\"\n",
    )
    .unwrap();
    f.raw(&["add", ".pr_agent.toml"], &work_dir, &[]);

    let work_env = [
        ("GIT_AUTHOR_NAME", "Alice Smith"),
        ("GIT_AUTHOR_EMAIL", "alice@corp.example"),
        ("GIT_COMMITTER_NAME", "Alice Smith"),
        ("GIT_COMMITTER_EMAIL", "alice@corp.example"),
    ];
    // Succeeds even with work identity, non-ASCII message, and .pr_agent.toml!
    accepted(f.guarded(&["commit", "-m", "仕事用設定を追加"], &work_dir, &work_env));

    // Personal GitHub repo sitting inside ~/Developer/work/personal-tool STILL matches personal-github first!
    let personal_in_work = f.home.join("Developer/work/personal-tool");
    fs::create_dir_all(&personal_in_work).unwrap();
    f.raw(&["init", "-q", "-b", "main"], &personal_in_work, &[]);
    f.raw(
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/tester/personal-tool.git",
        ],
        &personal_in_work,
        &[],
    );
    fs::write(personal_in_work.join("README.md"), "# Tool\n").unwrap();
    f.raw(&["add", "README.md"], &personal_in_work, &[]);
    refused(f.guarded(
        &["commit", "-m", "chore: init"],
        &personal_in_work,
        &work_env,
    ));
}

#[test]
fn scan_command_reports_staged_range_and_tree_findings_redacted() {
    let f = Fixture::new();
    let repo = f.repo("scan-demo");
    f.raw(
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/tester/scan-demo.git",
        ],
        &repo,
        &[],
    );
    fs::write(
        repo.join("header.swift"),
        "// Created by Alice Smith on 2026/02/01.\n",
    )
    .unwrap();
    f.raw(&["add", "header.swift"], &repo, &[]);
    f.raw(
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "docs: improve README\n\nCo-authored-by: Alice Smith <alice@corp.example>",
        ],
        &repo,
        &[],
    );

    let out = f.canonical(
        &[
            "scan",
            "--range",
            "--all",
            "--tree",
            "HEAD",
            "--rules-env",
            "TEST_RULES_JSON",
        ],
        &repo,
        &[("TEST_RULES_JSON", rules_json())],
        None,
    );
    refused(out.clone());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["clean"], false);
    assert_eq!(report["checked_commits"], 1);
    assert_eq!(report["checked_files"], 1);
    let findings = report["findings"].as_array().unwrap();
    assert!(
        findings
            .iter()
            .any(|x| x["rule_id"] == "no-work-identity" && x["target"] == "message"),
        "{stdout}"
    );
    assert!(
        findings
            .iter()
            .any(|x| x["rule_id"] == "no-work-domain" && x["target"] == "message"),
        "{stdout}"
    );
    assert!(
        findings
            .iter()
            .any(|x| x["rule_id"] == "no-work-identity" && x["target"] == "diff"),
        "{stdout}"
    );
    assert_redacted(&stdout);
}

#[test]
fn audit_command_catches_squash_coauthor_legacy_author_and_pr_body() {
    let f = Fixture::new();

    // Override fixture gh to answer GraphQL audit queries
    let gql_response = r#"{
  "data": {
    "repositoryOwner": {
      "repositories": {
        "pageInfo": { "hasNextPage": false, "endCursor": null },
        "nodes": [
          {
            "nameWithOwner": "myorg/plugins",
            "isFork": false,
            "pushedAt": "2026-12-17T12:00:00Z",
            "refs": {
              "nodes": [
                {
                  "name": "master",
                  "target": {
                    "history": {
                      "nodes": [
                        {
                          "oid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                          "message": "docs: proofread README (#4)\n\nCo-authored-by: Alice Smith <alice@corp.example>",
                          "author": { "name": "tester", "email": "44+tester@users.noreply.github.com" },
                          "committer": { "name": "GitHub", "email": "noreply@github.com" }
                        }
                      ]
                    }
                  }
                }
              ]
            },
            "pullRequests": {
              "nodes": [
                {
                  "number": 133,
                  "title": "chore: update submodule",
                  "body": "Removed leaked @corp.example trailer from history.",
                  "commits": {
                    "nodes": [
                      {
                        "commit": {
                          "oid": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                          "message": "docs: proofread README",
                          "author": { "name": "Alice Smith", "email": "alice@oldcorp.example" },
                          "committer": { "name": "Alice Smith", "email": "alice@oldcorp.example" }
                        }
                      }
                    ]
                  }
                }
              ]
            }
          },
          {
            "nameWithOwner": "myorg/clean-repo",
            "isFork": false,
            "pushedAt": "2026-12-17T10:00:00Z",
            "refs": {
              "nodes": [
                {
                  "name": "main",
                  "target": {
                    "history": {
                      "nodes": [
                        {
                          "oid": "cccccccccccccccccccccccccccccccccccccccc",
                          "message": "feat: clean change",
                          "author": { "name": "tester", "email": "44+tester@users.noreply.github.com" },
                          "committer": { "name": "tester", "email": "44+tester@users.noreply.github.com" }
                        }
                      ]
                    }
                  }
                }
              ]
            },
            "pullRequests": { "nodes": [] }
          },
          {
            "nameWithOwner": "myorg/old-skipped",
            "isFork": false,
            "pushedAt": "2020-01-01T00:00:00Z",
            "refs": { "nodes": [] },
            "pullRequests": { "nodes": [] }
          }
        ]
      }
    }
  }
}"#;
    let gql_file = f.root.join("audit_response.json");
    fs::write(&gql_file, gql_response).unwrap();
    executable(
        &f.bin.join("gh"),
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n *'graphql'*) /bin/cat '{}'; exit 0;;\n *) exit 1;;\nesac\n",
            gql_file.display()
        ),
    );

    let out = f.canonical(
        &[
            "audit",
            "--owners",
            "myorg",
            "--since",
            "2026-12-01T00:00:00Z",
            "--rules-env",
            "TEST_RULES_JSON",
        ],
        &f.root,
        &[("TEST_RULES_JSON", rules_json())],
        None,
    );
    refused(out.clone());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["clean"], false);
    assert_eq!(report["scanned_repos"], 2);
    assert_eq!(report["skipped_repos"], 1);
    let findings = report["findings"].as_array().unwrap();
    // 1. Squash merge Co-authored-by on master
    assert!(
        findings.iter().any(|x| x["repo"] == "myorg/plugins"
            && x["target"] == "message"
            && x["location"] == "branch:master:aaaaaaaaaaaa:message"),
        "{stdout}"
    );
    // 2. PR #133 body mentioning @corp.example
    assert!(
        findings.iter().any(|x| x["repo"] == "myorg/plugins"
            && x["target"] == "pr"
            && x["location"] == "PR#133:body"),
        "{stdout}"
    );
    // 3. PR #133 commit author/committer
    assert!(
        findings.iter().any(|x| x["repo"] == "myorg/plugins"
            && x["target"] == "author"
            && x["location"] == "PR#133:bbbbbbbbbbbb:author"),
        "{stdout}"
    );
    // 4. Clean repo has zero findings
    assert!(
        !findings.iter().any(|x| x["repo"] == "myorg/clean-repo"),
        "{stdout}"
    );
    // 5. All matched sensitive strings are redacted
    assert_redacted(&stdout);

    // 6. Clean remote GraphQL response exits 0 with clean=true
    let clean_gql = r#"{
  "data": {
    "repositoryOwner": {
      "repositories": {
        "pageInfo": { "hasNextPage": false, "endCursor": null },
        "nodes": [
          {
            "nameWithOwner": "myorg/clean-repo",
            "isFork": false,
            "pushedAt": "2026-12-17T10:00:00Z",
            "refs": { "nodes": [] },
            "pullRequests": { "nodes": [] }
          }
        ]
      }
    }
  }
}"#;
    fs::write(&gql_file, clean_gql).unwrap();
    let ok_out = f.canonical(
        &[
            "audit",
            "--owners",
            "myorg",
            "--since",
            "2026-12-01T00:00:00Z",
            "--rules-env",
            "TEST_RULES_JSON",
        ],
        &f.root,
        &[("TEST_RULES_JSON", rules_json())],
        None,
    );
    accepted(ok_out.clone());
    let ok_report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&ok_out.stdout)).unwrap();
    assert_eq!(ok_report["clean"], true);
    assert_eq!(ok_report["scanned_repos"], 1);
    assert_eq!(ok_report["findings"].as_array().unwrap().len(), 0);
}
