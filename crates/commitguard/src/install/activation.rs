//! Transactional writes: skills, instruction blocks, then (unless skills-only) the Git guard.
use super::{
    assets::{AGENT_YAML, HOOKS, LEGACY_NAME, NAME, REFERENCES, SIGNERS, SKILL},
    blocks::{self, Eol, Markers},
    instructions::mandate,
    paths::{io, mode, quote, set_mode},
    preflight::Context,
    transaction::Transaction,
};
use crate::{CLI, Config, LEGACY_CLI, Result, managed::ManagedPaths, util};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

pub(super) fn activate(ctx: &Context, tx: &mut Transaction) -> Result<()> {
    install_skills(ctx, tx)?;
    mandate(tx, &ctx.mandate_files[0], &ctx.codex_skill.join("SKILL.md"))?;
    mandate(
        tx,
        &ctx.mandate_files[1],
        &ctx.claude_skill.join("SKILL.md"),
    )?;
    if ctx.skills_only {
        ctx.setup.command(
            &ctx.codex_skill.join("bin").join(CLI),
            &["--strict", "account"],
            false,
            false,
        )?;
        return Ok(());
    }
    install_guard(ctx, tx)
}

fn install_skills(ctx: &Context, tx: &mut Transaction) -> Result<()> {
    let skills: BTreeSet<PathBuf> = [ctx.codex_skill.clone(), ctx.claude_skill.clone()]
        .into_iter()
        .collect();
    for skill in skills {
        tx.write(&skill.join("SKILL.md"), SKILL.as_bytes(), 0o644)?;
        for (file, text) in REFERENCES {
            tx.write(&skill.join("references").join(file), text.as_bytes(), 0o644)?;
        }
        let launcher = format!(
            "#!/bin/sh\nexec {} \"$@\"\n",
            quote(&skill.join("bin").join(CLI))?
        );
        tx.write(&skill.join("scripts/check"), launcher.as_bytes(), 0o755)?;
        tx.write(&skill.join("bin").join(CLI), &ctx.binary, 0o755)?;
        tx.write(&skill.join("bin").join(LEGACY_CLI), &ctx.binary, 0o755)?;
        tx.write(&skill.join("agents/openai.yaml"), AGENT_YAML, 0o644)?;
    }
    Ok(())
}

/// Reads one optional Git value; empty when unset.
fn git_value(ctx: &Context, args: &[&str]) -> Result<String> {
    Ok(
        String::from_utf8_lossy(&ctx.setup.command(&ctx.git, args, false, true)?)
            .trim()
            .to_owned(),
    )
}

fn guard_config(ctx: &Context) -> Result<Value> {
    let (root, previous) = (&ctx.root, &ctx.previous);
    // Saved records may already name a guard, for example after a manual edit
    // or an interrupted upgrade. Carrying those over would chain into a guard.
    let managed = ManagedPaths::new(Some(ctx.home.clone()), root);
    let old_hooks = git_value(
        ctx,
        &["config", "--global", "--path", "--get", "core.hooksPath"],
    )?;
    let mut verifiers: BTreeMap<String, String> = previous
        .as_ref()
        .and_then(|v| v.get("verify_programs"))
        .map(|v| serde_json::from_value(v.clone()).map_err(|_| "invalid verifier records"))
        .transpose()?
        .unwrap_or_default();
    verifiers.retain(|_, program| !managed.contains(Path::new(program)));
    for (kind, key, fallback) in [
        ("openpgp", "gpg.program", "gpg"),
        ("ssh", "gpg.ssh.program", "ssh-keygen"),
        ("x509", "gpg.x509.program", "gpgsm"),
    ] {
        if !verifiers.contains_key(kind) {
            let configured = git_value(ctx, &["config", "--global", "--get", key])?;
            let value = if configured.is_empty() || managed.contains(Path::new(&configured)) {
                util::find_tool_excluding(fallback, |path| managed.contains(path))
                    .map(|v| v.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| fallback.into())
            } else {
                configured
            };
            verifiers.insert(kind.into(), value);
        }
    }
    let names_guard = |value: &Value| {
        value
            .as_str()
            .is_some_and(|path| managed.contains(Path::new(path)))
    };
    let saved_previous = previous
        .as_ref()
        .and_then(|v| v.get("previous_hooks"))
        .filter(|v| !names_guard(v))
        .cloned()
        .unwrap_or(Value::Null);
    let mut repo_hooks = previous
        .as_ref()
        .and_then(|v| v.get("repo_hooks"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let Some(records) = repo_hooks.as_object_mut() {
        records.retain(|_, path| !names_guard(path));
    }
    let prev = if !old_hooks.is_empty() && !managed.contains(Path::new(&old_hooks)) {
        Value::String(old_hooks)
    } else {
        saved_previous
    };
    let protected_branches = previous
        .as_ref()
        .and_then(|v| v.get("protected_branches"))
        .cloned()
        .unwrap_or_else(|| json!(crate::default_protected_branches()));
    let (git, gh) = (&ctx.git, &ctx.gh);
    let updated_config = json!({"schema_version":crate::SCHEMA_VERSION,"git":git,"gh":gh,"root":root,"previous_hooks":prev,"repo_hooks":repo_hooks,"verify_programs":verifiers,"protected_branches":protected_branches});
    let mut config_value = previous.clone().unwrap_or_else(|| json!({}));
    let existing = config_value
        .as_object_mut()
        .ok_or("existing guard configuration is not an object")?;
    for obsolete in ["bun", "python", "commitlint_script", "hooks"] {
        existing.remove(obsolete);
    }
    for (key, value) in updated_config
        .as_object()
        .ok_or("invalid updated guard configuration")?
    {
        existing.insert(key.clone(), value.clone());
    }
    let parsed: Config = serde_json::from_value(config_value.clone())
        .map_err(|_| "invalid native guard configuration")?;
    crate::validate_protected_branches(&parsed.protected_branches)?;
    Ok(config_value)
}

fn configure_git(ctx: &Context, tx: &mut Transaction, hooks: &Path) -> Result<()> {
    let (root, setup, git) = (&ctx.root, &ctx.setup, &ctx.git);
    let global_mode = mode(&setup.global);
    tx.save(&setup.global)?;
    for (key, value) in [
        ("core.hooksPath", hooks.to_string_lossy().into_owned()),
        ("commit.gpgsign", "false".into()),
        ("tag.gpgsign", "false".into()),
        (
            "gpg.program",
            root.join("sign-openpgp").to_string_lossy().into_owned(),
        ),
        (
            "gpg.openpgp.program",
            root.join("sign-openpgp").to_string_lossy().into_owned(),
        ),
        (
            "gpg.ssh.program",
            root.join("sign-ssh").to_string_lossy().into_owned(),
        ),
        (
            "gpg.x509.program",
            root.join("sign-x509").to_string_lossy().into_owned(),
        ),
        ("devflow.commit-policy", "strict".into()),
    ] {
        setup.command(git, &["config", "--global", key, &value], false, false)?;
    }
    set_mode(&setup.global, global_mode)?;
    if let Some(local) = &ctx.local_config {
        let local_mode = mode(local);
        tx.save(local)?;
        setup.command(
            git,
            &["config", "--local", "devflow.commit-policy", "strict"],
            true,
            false,
        )?;
        setup.command(
            git,
            &[
                "config",
                "--local",
                "devflow.commit-policy-root",
                ctx.codex_skill.to_str().ok_or("skill path is not UTF-8")?,
            ],
            true,
            false,
        )?;
        set_mode(local, local_mode)?;
    }
    Ok(())
}

/// Shell profile PATH block, superseding one that names the former install root.
fn shell_block(original: &str, root: &Path) -> Result<String> {
    let markers = |name: &str| Markers {
        begin: format!("# {name} PATH"),
        end: format!("# /{name} PATH"),
    };
    blocks::replace(
        original,
        &markers(NAME),
        &markers(LEGACY_NAME),
        &format!("export PATH={}:\"$PATH\"", quote(&root.join("bin"))?),
        Eol::Lf,
        "malformed managed shell block",
    )
}

fn install_guard(ctx: &Context, tx: &mut Transaction) -> Result<()> {
    let (root, config_path, binary) = (&ctx.root, &ctx.config_path, &ctx.binary);
    let hooks = root.join("hooks");
    let cli = root.join("bin").join(CLI);
    let config_value = guard_config(ctx)?;
    tx.write(&cli, binary, 0o755)?;
    tx.write(&root.join("bin").join(LEGACY_CLI), binary, 0o755)?;
    tx.write(&root.join("bin").join(ctx.git_exe), binary, 0o755)?;
    tx.write(
        config_path,
        &serde_json::to_vec_pretty(&config_value)
            .map_err(|_| "cannot serialize native guard configuration")?,
        0o600,
    )?;
    for hook in HOOKS {
        let script = format!(
            "#!/bin/sh\nexec {} --config {} hook {} \"$@\"\n",
            quote(&cli)?,
            quote(config_path)?,
            hook
        );
        tx.write(&hooks.join(hook), script.as_bytes(), 0o755)?;
    }
    for kind in SIGNERS {
        let script = format!(
            "#!/bin/sh\nexec {} --config {} sign {} \"$@\"\n",
            quote(&cli)?,
            quote(config_path)?,
            kind
        );
        tx.write(&root.join(format!("sign-{kind}")), script.as_bytes(), 0o755)?;
    }
    configure_git(ctx, tx, &hooks)?;
    for file in &ctx.shells {
        let path = ctx.home.join(file);
        let original = if path.exists() {
            io(fs::read_to_string(&path), "read shell configuration")?
        } else {
            String::new()
        };
        let text = shell_block(&original, root)?;
        tx.write(&path, text.as_bytes(), mode(&path))?;
    }
    let config_arg = config_path
        .to_str()
        .ok_or("configuration path is not UTF-8")?;
    ctx.setup
        .command(&cli, &["--config", config_arg, "version"], false, false)?;
    ctx.setup.command(
        &cli,
        &["--config", config_arg, "--strict", "account"],
        false,
        false,
    )?;
    Ok(())
}
