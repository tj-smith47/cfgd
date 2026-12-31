use super::*;
use anyhow::Context;
use cfgd_core::PathDisplayExt;
use cfgd_core::output::{Doc, OwnerLabel, Printer, Role, section_guard::SectionGuard};

pub fn cmd_module_add_from_registry(
    run: &RunContext<'_>,
    reference: &str,
    yes: bool,
    allow_unsigned: bool,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    let reg_ref = match modules::parse_registry_ref(reference) {
        Some(r) => r,
        None => {
            return Err(crate::cli::cli_error(
                reference,
                "invalid_reference",
                format!(
                    "Invalid registry reference '{}' — expected registry/module[@tag]",
                    reference
                ),
                serde_json::json!({}),
            ));
        }
    };

    // Load config to find the registry
    if !cli.config.exists() {
        return Err(no_config_error(printer, &cli.config));
    }
    let cfg = run.config()?;

    let registries = &cfg.spec.modules_effective().registries[..];
    let registry_entry = match registries.iter().find(|s| s.name == reg_ref.registry) {
        Some(r) => r,
        None => {
            return Err(crate::cli::cli_error(
                &reg_ref.registry,
                "registry_not_found",
                format!(
                    "Registry '{}' not configured — run `cfgd module registry add <url>` first",
                    reg_ref.registry
                ),
                serde_json::json!({}),
            ));
        }
    };

    // Resolve the tag — use explicit tag or find latest
    let cache_base = module_cache_dir(cli)?;
    let tag = match reg_ref.tag {
        Some(t) => t,
        None => {
            printer
                .status(Role::Info, "No tag specified")
                .detail(format!("looking up latest for '{}'", reg_ref.module));
            // Fetch the registry repo to read tags. The lib call
            // takes a Printer; the Quiet sink suppresses the lib's
            // progress emissions so this command's status surface above
            // owns the user-facing line (inversion of control).
            let lib_printer = null_lib_printer(printer);
            modules::fetch_registry_modules(registry_entry, &cache_base, &lib_printer)?;
            match modules::latest_module_version(registry_entry, &reg_ref.module, &cache_base)? {
                Some(t) => t,
                None => {
                    return Err(crate::cli::cli_error(
                        &reg_ref.module,
                        "version_not_found",
                        format!(
                            "No tags found for module '{}' in registry '{}'",
                            reg_ref.module, reg_ref.registry
                        ),
                        serde_json::json!({ "registry": &reg_ref.registry }),
                    ));
                }
            }
        }
    };

    // Build the full git URL with subdir and delegate to cmd_module_add_remote
    let full_url = build_registry_module_url(&registry_entry.url, &reg_ref.module, &tag);
    printer.status_simple(
        Role::Info,
        format!(
            "Resolved: {}/{} {} {}",
            reg_ref.registry,
            reg_ref.module,
            printer.arrow(),
            full_url
        ),
    );

    cmd_module_add_remote(run, &full_url, Some(&reg_ref.registry), yes, allow_unsigned)
}

pub fn cmd_module_add_remote(
    run: &RunContext<'_>,
    url: &str,
    source_name: Option<&str>,
    yes: bool,
    allow_unsigned: bool,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    let config_dir = config_dir(cli);
    let cache_base = module_cache_dir(cli)?;

    // The clone is this command's first wait, and it narrates with nothing
    // else on the screen: the title lands with the result, the shape every
    // long-waiting verb keeps. The lib call takes a Printer; the Quiet sink
    // suppresses the lib's progress emissions so the bar owns the user-facing
    // surface (inversion of control).
    let lib_printer = null_lib_printer(printer);
    let shown_url = cfgd_core::display_url(url);
    let fetch_result = printer.narrate_silent(format!("Fetching {shown_url}"), |_| {
        modules::fetch_remote_module(url, &cache_base, &lib_printer)
    });

    printer.heading("Add Remote Module");

    // The fetch outcome settles under its own "Fetch" section — one
    // identifiable step of the multi-step add flow below (review, signature
    // check, confirm, lockfile write) rather than a bare depth-0 line with
    // nothing marking which phase it belongs to.
    let fetched = {
        let fetch_sec = printer.section("Fetch");
        match fetch_result {
            Ok(f) => {
                fetch_sec.status(Role::Ok, format!("Fetched {shown_url}"));
                f
            }
            Err(e) => {
                fetch_sec
                    .status(Role::Fail, format!("Failed to fetch {shown_url}"))
                    .detail(cfgd_core::output::collapse_to_subject_line(&e));
                return Err(crate::cli::cli_error(
                    url,
                    "clone_failed",
                    e.to_string(),
                    serde_json::json!({}),
                ));
            }
        }
    };
    let module_name = fetched.module.name.clone();
    let module = fetched.module;
    let commit = fetched.commit;
    let integrity = fetched.integrity;

    // Check if already in lockfile
    let mut lockfile = modules::load_lockfile(&config_dir)?;
    if lockfile.modules.iter().any(|e| e.name == module_name) {
        printer.emit(
            Doc::new()
                .status(
                    Role::Info,
                    format!(
                        "Module '{}' is already in the lockfile — use `cfgd module upgrade {}` to change versions",
                        module_name, module_name
                    ),
                )
                .with_data(serde_json::json!({
                    "name": module_name,
                    "alreadyLocked": true,
                })),
        );
        return Ok(());
    }

    // Check if a local module with the same name exists
    let local_modules = modules::declared_module_dirs(&config_dir)?;
    if local_modules.contains_key(&module_name) {
        return Err(crate::cli::cli_error(
            &module_name,
            "already_exists",
            format!(
                "Local module '{}' already exists in {}/modules/ — local modules take precedence over remote",
                module_name,
                config_dir.posix()
            ),
            serde_json::json!({ "configDir": cfgd_core::to_posix_string(&config_dir) }),
        ));
    }

    print_module_review_summary(printer, &module_name, &module, &commit, &integrity);

    // Check for GPG/SSH signature on the tag
    let git_src = modules::parse_git_source(url)?;
    super::enforce_signature_policy(
        run,
        git_src.tag.as_deref(),
        &module_name,
        allow_unsigned,
        &cache_base,
        &git_src.repo_url,
    )?;

    // Confirm
    if !yes
        && !crate::cli::error::confirm_or_refuse(
            printer,
            "Add this remote module?",
            &module_name,
            &format!("Adding remote module '{module_name}'"),
            "add it",
        )?
    {
        printer.emit(
            Doc::new()
                .status(Role::Info, "Cancelled")
                .with_data(serde_json::json!({
                    "name": module_name,
                    "url": shown_url,
                    "cancelled": true,
                })),
        );
        return Ok(());
    }

    // Build clean lockfile URL: repo@tag (no //subdir — subdir is a separate field)
    let lock_url = compute_lock_url(url, &git_src);

    let pinned_ref = compute_pinned_ref(&git_src, &commit);

    let lock_entry = cfgd_core::config::ModuleLockEntry {
        name: module_name.clone(),
        url: lock_url,
        pinned_ref: pinned_ref.clone(),
        commit: commit.clone(),
        integrity: integrity.clone(),
        subdir: git_src.subdir,
    };
    lockfile.modules.push(lock_entry);
    modules::save_lockfile(&config_dir, &lockfile)?;

    // Add to profile if config exists — use registry/module format for registry-backed modules
    let profile_module_ref = match source_name {
        Some(src) => format!("{}/{}", src, module_name),
        None => module_name.clone(),
    };
    let mut added_to_profile: Option<String> = None;
    if cli.config.exists() {
        run.config()?;
        let profile_name = run.selection()?.required()?;
        if add_module_to_profile(
            printer,
            &profiles_dir(cli),
            profile_name,
            &profile_module_ref,
        )? {
            added_to_profile = Some(profile_name.to_string());
        }
    }

    printer.emit(
        Doc::new()
            .status(
                Role::Ok,
                format!("Locked remote module '{}' in modules.lock", module_name),
            )
            .hint(super::success_next_step(super::Mutation::ModuleLocked))
            .with_data(serde_json::json!({
                "name": module_name,
                "url": shown_url,
                "commit": commit,
                "integrity": integrity,
                "pinnedRef": pinned_ref,
                "addedToProfile": added_to_profile,
            })),
    );

    Ok(())
}

pub fn cmd_module_upgrade(
    run: &RunContext<'_>,
    name: &str,
    new_ref: Option<&str>,
    yes: bool,
    allow_unsigned: bool,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    let config_dir = config_dir(cli);
    let cache_base = module_cache_dir(cli)?;
    let lib_printer = null_lib_printer(printer);

    // Find the lockfile entry
    let mut lockfile = modules::load_lockfile(&config_dir)?;
    let entry_idx = lockfile.modules.iter().position(|e| e.name == name);

    let entry_idx = match entry_idx {
        Some(idx) => idx,
        None => {
            // heading-first-ok: a refusal reaching no fetch narrates nothing,
            // so the title has no wait to land with; it heads the error line
            // below it
            printer.heading_owner_prefixed("Update", &OwnerLabel::new("module", name));
            let local_modules = modules::declared_module_dirs(&config_dir)?;
            if local_modules.contains_key(name) {
                return Err(crate::cli::cli_error(
                    name,
                    "local_module",
                    format!(
                        "Module '{}' is a local module — edit it directly in {}/modules/{}/",
                        name,
                        config_dir.posix(),
                        name
                    ),
                    serde_json::json!({}),
                ));
            } else {
                // Carry the typed ModuleError::NotFound so the exit-code downcast
                // resolves to ExitCode::NotFound (6), uniform with other misses.
                return Err(crate::cli::cli_error_ctx(
                    cfgd_core::errors::CfgdError::Module(
                        cfgd_core::errors::ModuleError::NotFound {
                            name: name.to_string(),
                        },
                    )
                    .into(),
                    name,
                    "not_found",
                    format!("Module '{}' {}", name, cfgd_core::Absence::NotFound),
                    serde_json::json!({}),
                ));
            }
        }
    };

    let old_entry = lockfile.modules[entry_idx].clone();

    // Load the current module for diffing
    let old_git_src = modules::parse_git_source(&old_entry.url)?;
    let old_pinned_src = modules::GitSource {
        repo_url: old_git_src.repo_url.clone(),
        tag: Some(old_entry.pinned_ref.clone()),
        git_ref: None,
        subdir: old_entry.subdir.clone(),
    };
    // Every fetch runs BEFORE the title: they are this verb's wait, and the
    // frame they fill reports their RESULT (the two commits), not the fetches
    // themselves. The lib printer stays Quiet so the clone transcript does not
    // commit lines above a title this run has not printed yet.
    let old_local_path = printer.narrate_silent(
        format!("Fetching module:{name} @ {}", old_entry.pinned_ref),
        |_| modules::fetch_git_source(&old_pinned_src, &cache_base, name, &lib_printer),
    )?;
    let old_module = modules::load_module_as(name, &old_local_path)?;

    // Build the new URL with the updated ref
    let mut resolved_ref = false;
    let new_ref = match new_ref {
        Some(r) => r.to_string(),
        None => {
            // "latest" means the highest published version tag, not the
            // default-branch HEAD. Module versions are git tags named
            // `<module>/<version>`; resolve the highest over the remote so a
            // shallow install-time cache doesn't hide newer tags.
            let latest = printer.narrate_silent(
                format!("Resolving the latest published version of module:{name}"),
                |_| modules::latest_module_version_remote(&old_git_src.repo_url, name),
            )?;
            match latest {
                Some(version) => {
                    resolved_ref = true;
                    format!("{}/{}", name, version)
                }
                None => {
                    // heading-first-ok: a run that resolved no version fetches
                    // nothing more, so the title has no result to land with; it
                    // heads the error line below it
                    printer.heading_owner_prefixed("Update", &OwnerLabel::new("module", name));
                    return Err(crate::cli::cli_error(
                        name,
                        "no_versions",
                        format!(
                            "No published versions found for module '{}' — the registry exposes no '{}/v*' tags",
                            name, name
                        ),
                        serde_json::json!({ "url": cfgd_core::display_url(&old_git_src.repo_url) }),
                    ));
                }
            }
        }
    };

    // Fetch the new version
    let new_src = modules::GitSource {
        repo_url: old_git_src.repo_url.clone(),
        tag: Some(new_ref.clone()),
        git_ref: None,
        subdir: old_entry.subdir.clone(),
    };
    let new_local_path = printer
        .narrate_silent(format!("Fetching module:{name} @ {new_ref}"), |_| {
            modules::fetch_git_source(&new_src, &cache_base, name, &lib_printer)
        })?;
    let new_module = modules::load_module_as(name, &new_local_path)?;
    let new_commit = modules::checked_out_commit(&cache_base, &new_src)?;
    let new_integrity = modules::hash_module_contents(&new_local_path)?;

    if new_commit == old_entry.commit {
        printer.heading_owner_prefixed("Update", &OwnerLabel::new("module", name));
        printer.emit(
            Doc::new()
                .status(Role::Info, "Module is already at this version")
                .with_data(serde_json::json!({
                    "name": name,
                    "commit": new_commit,
                    "noChange": true,
                })),
        );
        return Ok(());
    }

    // What is being compared heads the comparison: the two commits are the
    // run's INPUT facts, so they open the screen as one block rather than
    // sitting between the diff's rows and the signature verdict under them.
    printer.heading_owner_prefixed("Update", &OwnerLabel::new("module", name));
    let mut rows = vec![("Old Commit", old_entry.commit.as_str())];
    // Only when the run RESOLVED it: a ref the invocation named is already on
    // the screen the reader typed it into.
    if resolved_ref {
        rows.push(("New Ref", new_ref.as_str()));
    }
    rows.push(("New Commit", new_commit.as_str()));
    rows.push(("New Integrity", new_integrity.as_str()));
    printer.kv_block(rows);

    // Show diff
    let changes = modules::diff_module_specs(&old_module, &new_module, printer.arrow());
    print_spec_changes(printer, &changes);

    // Check for signature on new ref
    super::enforce_signature_policy(
        run,
        Some(&new_ref),
        name,
        allow_unsigned,
        &cache_base,
        &old_git_src.repo_url,
    )?;

    // Confirm
    if !yes
        && !crate::cli::error::confirm_or_refuse(
            printer,
            "Update this module?",
            name,
            &format!("Upgrading module '{name}'"),
            "upgrade it",
        )?
    {
        printer.emit(
            Doc::new()
                .status(Role::Info, "Cancelled")
                .with_data(serde_json::json!({
                    "name": name,
                    "cancelled": true,
                })),
        );
        return Ok(());
    }

    // Update lockfile entry
    lockfile.modules[entry_idx] = cfgd_core::config::ModuleLockEntry {
        name: name.to_string(),
        url: compute_lock_url(&format!("{}@{new_ref}", old_git_src.repo_url), &new_src),
        pinned_ref: new_ref.clone(),
        commit: new_commit.clone(),
        integrity: new_integrity.clone(),
        subdir: old_entry.subdir.clone(),
    };
    modules::save_lockfile(&config_dir, &lockfile)?;

    printer.emit(
        Doc::new()
            .status(Role::Ok, "Updated in modules.lock")
            .hint(super::success_next_step(super::Mutation::ModuleLocked))
            .with_data(serde_json::json!({
                "name": name,
                "oldCommit": old_entry.commit,
                "newCommit": new_commit,
                "pinnedRef": new_ref,
                "integrity": new_integrity,
            })),
    );

    Ok(())
}

/// The `Changes` section of a module upgrade's pre-approval review: one row per
/// change, each carrying the role's own add/remove/change glyph.
///
/// A row naming a post-apply script states the change alone, and the script's
/// body renders under it through the Scripts composer, in the same shape the
/// add-time review and `cfgd module show --show-scripts` give it: the marker
/// line, then the whole body highlighted and nothing condensed. Every other
/// change states itself on its own row (or as a code block, for a declared
/// value carrying a newline).
pub(super) fn print_spec_changes(printer: &Printer, changes: &[modules::SpecChange]) {
    let changes_sec = printer.section("Changes");
    for change in changes {
        match &change.script {
            Some(script) => {
                changes_sec.status_simple(change.role, change.subject.clone());
                cfgd_core::modules::post_apply_change_body(
                    &changes_sec,
                    &script.entry,
                    script.position,
                    script.total,
                );
            }
            None => review_entry(&changes_sec, Some(change.role), &change.subject),
        }
    }
}

/// True when `body` has a second non-empty logical line — the gate for
/// rendering a review entry (an alias command, an env value, an upgrade diff
/// row) as a multi-line `code_block()` instead of a single `bullet()`.
/// Deciding on LINE COUNT alone (rather than raw `contains('\n')`) is
/// necessary because a YAML block scalar's trailing newline survives into the
/// declared value even for a single logical line: a raw `contains('\n')` check
/// flips such a value into a code block on one surface while the identical
/// value renders as a bullet on another.
pub(super) fn has_second_non_empty_line(body: &str) -> bool {
    let mut non_empty = body.lines().filter(|l| !l.trim().is_empty());
    non_empty.next();
    non_empty.next().is_some()
}

/// Render one review entry in full: an alias command, an env value, or an
/// upgrade diff row that names no script.
///
/// No script body reaches here. Both approval screens hand their bodies to the
/// Scripts composer: the add-time review through
/// `cfgd_core::modules::post_apply_scripts_section`, a changed step on the
/// upgrade diff through `post_apply_change_body`, each rendering the marker and
/// the highlighted body `cfgd module show --show-scripts` renders.
///
/// `bullet()` cannot carry a body containing `\n` (the `write_line`
/// debug_assert), and this is the pre-install security review of a remote
/// module — dropping the tail of a multi-line value would hide the part of it
/// the user most needs to see before approving it. A single logical line stays
/// a bullet; anything longer becomes a `code_block` showing every line
/// verbatim.
///
/// Lines are shown byte-for-byte apart from control characters, which are
/// escaped: the operator is deciding on the exact text that will be written, so
/// trimming or reflowing it would put a different value on screen than the one
/// being approved, while a raw `\r` or `\x1b[` sequence would let the value
/// repaint the lines describing it.
///
/// The escaping stays HERE rather than being left to the renderer's own
/// `cursor_safe` fold, which every slot below applies and which would make it
/// redundant everywhere else. The fold STRIPS an ANSI sequence; this surface
/// has to SHOW it. A value carrying `\x1b[2K` is approved and then written to
/// disk with those bytes in it, so an operator who never saw them on the
/// review screen approved something other than what they read. The fold sees
/// no control character left to act on afterwards, so the two agree.
///
/// Renders nothing when `body` holds no non-empty line; a caller whose section
/// header has already promised an entry handles that case itself.
///
/// `role` is the add/remove/change marker for a single-logical-line entry —
/// its icon renders in place of a hand-typed `+`/`-`/`~` glyph, via
/// `status_simple` instead of a plain `bullet`. `None` keeps the bare bullet
/// (a caller with nothing to mark, e.g. a fresh `add`'s env/alias listing). A
/// multi-line body always renders as a `code_block`, which carries no
/// per-line icon, so a caller whose entry can be several lines long spells
/// "added"/"removed" into the text rather than relying on `role` to carry it.
fn review_entry(section: &SectionGuard<'_>, role: Option<Role>, body: &str) {
    // Split by hand rather than with `lines()`, which silently drops a `\r`
    // sitting before a `\n` — on a surface whose contract is "this is exactly
    // what will be written", a byte may not disappear just because it happens
    // to be invisible in that position.
    let raw = body.strip_suffix('\n').unwrap_or(body).split('\n');
    if has_second_non_empty_line(body) {
        section.code_block(raw.map(cfgd_core::escape_control_chars));
    } else if let Some(line) = raw.into_iter().find(|l| !l.trim().is_empty()) {
        let line = cfgd_core::escape_control_chars(line);
        match role {
            Some(role) => section.status_simple(role, line),
            None => section.bullet(line),
        };
    }
}

/// Print the module-review summary shown before the user confirms an
/// `add` or `upgrade`: commit + integrity, dependencies, packages, files,
/// aliases, environment, then post-apply script warnings. Split out so the
/// side-effect-free output shape is testable against a captured Printer buffer
/// without running the full cmd_module_add_remote orchestration.
pub(super) fn print_module_review_summary(
    printer: &Printer,
    module_name: &str,
    module: &modules::LoadedModule,
    commit: &str,
    integrity: &str,
) {
    // The review heads the module with the same token its actions carry in an
    // apply tree, so the thing being approved is named once, one way. The name
    // is the remote document's own `metadata.name`, escaped here for the same
    // reason every row below is: this is the row that NAMES the thing being
    // approved, so it is the last one that may hide an escape.
    let heading = cfgd_core::escape_control_chars(module_name);
    let mod_sec = printer.section_owner(&cfgd_core::output::OwnerLabel::new("module", &heading));

    // The heading above and every row below carry text the remote module
    // wrote, and escape it rather than leaving it to the renderer's
    // `cursor_safe` fold, for the reason spelled out on `review_entry`: the
    // fold STRIPS an ANSI sequence and this screen has to SHOW it. One screen,
    // one answer — a `\x1b[2K` that is visible in the Aliases list and
    // invisible in the Files list tells the operator two different stories
    // about the same module.
    //
    // The commit and integrity are the INPUT facts of the review — what is
    // being approved — so they open the block; cfgd derives both itself, so
    // neither is a likely carrier, but "every row on this screen escapes" is
    // a rule an operator can check by looking.
    mod_sec.kv("Commit", cfgd_core::escape_control_chars(commit));
    mod_sec.kv("Integrity", cfgd_core::escape_control_chars(integrity));

    if !module.spec.depends.is_empty() {
        mod_sec.kv(
            "Dependencies",
            cfgd_core::escape_control_chars(&module.spec.depends.join(", ")),
        );
    }

    if !module.spec.packages.is_empty() {
        let pkgs_sec = mod_sec.section("Packages");
        for pkg in &module.spec.packages {
            let ver = pkg
                .min_version
                .as_ref()
                .map(|v| format!(" (min: {})", v))
                .unwrap_or_default();
            pkgs_sec.bullet(cfgd_core::escape_control_chars(&format!(
                "{}{}",
                pkg.name, ver
            )));
        }
    }

    if !module.spec.files.is_empty() {
        let files_sec = mod_sec.section("Files");
        for file in &module.spec.files {
            files_sec.bullet(cfgd_core::escape_control_chars(&format!(
                "{} {} {}",
                cfgd_core::display_url(&file.source),
                printer.arrow(),
                file.target
            )));
        }
    }

    // Env values and alias commands reach the user's login shell on every new
    // shell, so they belong on the same review surface as a post-apply script.
    // Rendered in full: a truncated value is exactly where a payload hides.
    // Aliases lead the pair, the order every surface naming both renders them
    // in.
    if !module.spec.aliases.is_empty() {
        let alias_sec = mod_sec.section("Aliases");
        for alias in &module.spec.aliases {
            review_entry(
                &alias_sec,
                None,
                &format!("{}={}", alias.name, alias.command),
            );
        }
    }

    if !module.spec.env.is_empty() {
        let env_sec = mod_sec.section("Environment");
        for ev in &module.spec.env {
            review_entry(&env_sec, None, &format!("{}={}", ev.name, ev.value));
        }
    }

    if let Some(ref scripts) = module.spec.scripts
        && !scripts.post_apply.is_empty()
    {
        mod_sec
            .status(
                Role::Warn,
                format!("Post-apply scripts ({})", scripts.post_apply.len()),
            )
            .detail("these will execute on your machine:");
        // The same render `cfgd module show --show-scripts` gives these steps: the
        // hook heading, each step's knobs, then its whole body highlighted. A
        // reader who inspected the module before approving it sees one shape,
        // and the composer escapes every body for this screen's sake, so the
        // bytes on it are the bytes that will run.
        cfgd_core::modules::post_apply_scripts_section(&mod_sec, scripts);
    }
}

/// Filter a registry-module list by case-insensitive substring match on
/// the module name, and project each hit into the user-facing
/// `ModuleSearchResult` shape. Pure helper — split out so the
/// filter+projection logic is unit-testable against synthetic
/// `RegistryModule` slices without standing up a git registry.
pub(super) fn filter_and_build_search_results(
    registry_modules: &[modules::RegistryModule],
    query: &str,
) -> Vec<super::ModuleSearchResult> {
    let query_lower = query.to_lowercase();
    registry_modules
        .iter()
        .filter(|m| m.name.to_lowercase().contains(&query_lower))
        .map(|m| {
            let latest = m.tags.last().cloned();
            let desc = if m.description.is_empty() {
                None
            } else {
                Some(m.description.clone())
            };
            super::ModuleSearchResult {
                name: format!("{}/{}", m.registry, m.name),
                registry: m.registry.clone(),
                description: desc,
                version: latest,
            }
        })
        .collect()
}

pub fn cmd_module_search(run: &RunContext<'_>, query: &str) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    let cache_base = module_cache_dir(cli)?;
    let lib_printer = null_lib_printer(printer);

    if !cli.config.exists() {
        return Err(no_config_error(printer, &cli.config));
    }

    let cfg = run.config()?;
    let registries = &cfg.spec.modules_effective().registries[..];
    if registries.is_empty() {
        // The same element type a found listing serializes, so one payload shape
        // answers both outcomes.
        let no_results: Vec<super::ModuleSearchResult> = Vec::new();
        printer.emit(
            Doc::new()
                // heading-first-ok: an early return with nothing to search and
                // no wait of its own; the searching path builds its own Doc
                // after the loop below
                .heading_title("Search Modules", query)
                .status(Role::Info, NO_REGISTRIES_MSG)
                .hint_commands("Add a registry:", &["cfgd module registry add <git-url>"])
                .with_data(&no_results),
        );
        return Ok(());
    }

    let mut all_results: Vec<super::ModuleSearchResult> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    for source in registries {
        // One `registry:<name>` owner group per source searched — the same
        // idiom `cli/sync.rs` uses per source, and what gives each spinner
        // an owner to nest under instead of a bare depth-0 line.
        let owner = printer.section_owner(&cfgd_core::output::OwnerLabel::new(
            "registry",
            source.name.clone(),
        ));
        let sp = owner.spinner(format!(
            "Searching {} ({})",
            source.name,
            cfgd_core::display_url(&source.url)
        ));
        match modules::fetch_registry_modules(source, &cache_base, &lib_printer) {
            Ok(registry_modules) => {
                sp.finish_ok(format!("Searched {}", source.name));
                all_results.extend(filter_and_build_search_results(&registry_modules, query));
            }
            Err(e) => {
                sp.finish_fail(format!("Failed to fetch source: {}", source.name))
                    .detail(cfgd_core::output::collapse_to_subject_line(&e));
                errors.push(format!("{}: {}", source.name, e));
            }
        }
    }

    let mut doc = Doc::new().heading_title("Search Modules", query);

    if !errors.is_empty() {
        let mut errs_doc = doc;
        errs_doc = errs_doc.section_if_nonempty("Errors", &errors, |sec, errs| {
            errs.iter().fold(sec, |s, e| {
                s.status(Role::Warn, cfgd_core::output::collapse_to_subject_line(e))
            })
        });
        doc = errs_doc;
    }

    if all_results.is_empty() {
        doc = doc.status(Role::Info, "No modules found matching your query");
    } else if printer.is_wide() {
        let mut t = cfgd_core::output::renderer::Table::new([
            "Module",
            "Registry",
            "Description",
            "Latest",
        ]);
        for m in &all_results {
            t = t.row([
                m.name.clone(),
                m.registry.clone(),
                m.description.clone().unwrap_or_default(),
                m.version
                    .clone()
                    .unwrap_or_else(|| cfgd_core::ABSENT.into()),
            ]);
        }
        doc = doc.table(t.without_unfillable_columns());
    } else {
        let mut t = cfgd_core::output::renderer::Table::new(["Module", "Description", "Latest"]);
        for m in &all_results {
            t = t.row([
                m.name.clone(),
                m.description.clone().unwrap_or_default(),
                m.version
                    .clone()
                    .unwrap_or_else(|| cfgd_core::ABSENT.into()),
            ]);
        }
        doc = doc.table(t.without_unfillable_columns());
    }

    printer.emit(doc.with_data(&all_results));
    Ok(())
}

pub fn cmd_module_registry_add(
    cli: &Cli,
    printer: &Printer,
    url: &str,
    name: Option<&str>,
) -> anyhow::Result<()> {
    printer.heading("Add Module Registry");

    // Resolve the reference before the name is derived and before the URL is
    // persisted, so `extract_registry_name` sees the same string a later fetch
    // will clone. An existing local path stays itself rather than becoming a
    // same-named GitHub repository; a GitHub `owner/repo` shorthand expands;
    // any other shape passes through.
    let url = &*cfgd_core::resolve_repo_reference(url)?;

    let registry_name = match name {
        Some(n) => n.to_string(),
        None => match modules::extract_registry_name(url) {
            Some(n) => n,
            None => {
                return Err(crate::cli::cli_error(
                    url,
                    "invalid_url",
                    "Cannot extract registry name from URL — use --name to specify one".to_string(),
                    serde_json::json!({}),
                ));
            }
        },
    };

    if !cli.config.exists() {
        return Err(no_config_error(printer, &cli.config));
    }

    let new_entry = serde_yaml::to_value(cfgd_core::config::ModuleRegistryEntry {
        name: registry_name.clone(),
        url: url.to_string(),
    })?;

    // `already_present` short-circuits the "added" success message after the
    // helper's write (still a harmless idempotent rewrite).
    let mut already_present = false;
    super::mutate_config_yaml(&cli.config, |doc| {
        use crate::cli::config_cmd;
        let spec = config_cmd::spec_mapping_mut(doc, &cli.config)?;
        let modules = spec
            .entry(serde_yaml::Value::from("modules"))
            .or_insert(serde_yaml::Value::Null);
        let found = config_cmd::blocking_shape(modules);
        let modules = config_cmd::section_mapping_mut(modules).ok_or_else(|| {
            config_cmd::section_shape_refusal(
                &cli.config,
                "modules",
                found,
                config_cmd::SHAPE_MAPPING,
            )
        })?;
        let registries = modules
            .entry(serde_yaml::Value::from("registries"))
            .or_insert(serde_yaml::Value::Null);
        let found = config_cmd::blocking_shape(registries);
        let registries = config_cmd::section_sequence_mut(registries).ok_or_else(|| {
            config_cmd::section_shape_refusal(
                &cli.config,
                "modules.registries",
                found,
                config_cmd::SHAPE_SEQUENCE,
            )
        })?;
        if registries
            .iter()
            .any(|s| s.get("name").and_then(|v| v.as_str()) == Some(&registry_name))
        {
            already_present = true;
            return Ok(());
        }
        registries.push(new_entry.clone());
        Ok(())
    })?;

    if already_present {
        printer.emit(
            Doc::new()
                .status(
                    Role::Info,
                    format!("Registry '{}' already configured", registry_name),
                )
                .with_data(serde_json::json!({
                    "name": registry_name,
                    "url": cfgd_core::display_url(url),
                    "alreadyConfigured": true,
                })),
        );
        return Ok(());
    }

    printer.emit(
        Doc::new()
            .status(
                Role::Ok,
                format!(
                    "Added module registry '{registry_name}' ({})",
                    cfgd_core::display_url(url)
                ),
            )
            .hint(super::success_next_step(super::Mutation::RegistryAdded))
            .with_data(serde_json::json!({
                "name": registry_name,
                "url": cfgd_core::display_url(url),
                "alreadyConfigured": false,
            })),
    );

    Ok(())
}

pub fn cmd_module_registry_remove(
    cli: &Cli,
    printer: &Printer,
    name: &str,
    ignore_not_found: bool,
) -> anyhow::Result<()> {
    printer.heading("Remove Module Registry");

    if !cli.config.exists() {
        return Err(no_config_error(printer, &cli.config));
    }

    let mut outcome = RegistryRemoveOutcome::NoRegistries;
    super::mutate_config_yaml(&cli.config, |doc| {
        let registries = doc
            .get_mut("spec")
            .and_then(|s| s.get_mut("modules"))
            .and_then(|m| m.get_mut("registries"))
            // section-write-ok: a remover; an absent list is reported as holding no registries
            .and_then(|v| v.as_sequence_mut());
        match registries {
            None => outcome = RegistryRemoveOutcome::NoRegistries,
            Some(registries) => {
                let before = registries.len();
                registries.retain(|s| s.get("name").and_then(|v| v.as_str()) != Some(name));
                outcome = if registries.len() < before {
                    RegistryRemoveOutcome::Removed
                } else {
                    RegistryRemoveOutcome::NotFound
                };
            }
        }
        Ok(())
    })?;

    match outcome {
        RegistryRemoveOutcome::Removed => {
            // Warn about profile references that now point to a removed registry
            let config_dir = cli.config.parent().unwrap_or_else(|| Path::new("."));
            let profiles_dir = config_dir.join("profiles");
            let old_prefix = format!("{}/", name);
            let mut affected_profiles: Vec<String> = Vec::new();
            for prof in cfgd_core::config::scan_profile_manifests(&profiles_dir)
                .map_err(cfgd_core::errors::CfgdError::Config)?
            {
                // For an ambiguous name the winning form is unknowable, so
                // every candidate manifest is scanned; the warning is
                // advisory, and a reference in ANY candidate must fire it —
                // never silently under-warn.
                let referenced = prof.paths.iter().any(|path| {
                    std::fs::read_to_string(path)
                        .map(|contents| contents.contains(&old_prefix))
                        .unwrap_or(false)
                });
                if referenced {
                    affected_profiles.push(prof.name);
                }
            }

            if !affected_profiles.is_empty() {
                let warn_sec = printer.section("Profile References");
                for profile_name in &affected_profiles {
                    warn_sec
                        .status(
                            Role::Warn,
                            format!("Profile '{}' still references '{}/...'", profile_name, name),
                        )
                        .detail("those modules will fail to resolve");
                }
            }

            printer.emit(
                Doc::new()
                    .status(Role::Ok, format!("Removed module registry '{}'", name))
                    .with_data(serde_json::json!({
                        "name": name,
                        "outcome": "removed",
                        "affectedProfiles": affected_profiles,
                    })),
            );
        }
        // Removing a registry that is not present is a strict not-found error,
        // uniform with every other named-resource miss (no idempotent exit-0
        // no-op). The retain above was a no-op, so the rewritten config is
        // byte-identical — nothing was actually removed.
        RegistryRemoveOutcome::NotFound | RegistryRemoveOutcome::NoRegistries => {
            if ignore_not_found {
                return crate::cli::emit_not_found_ignored(printer, "registry", name);
            }
            return Err(registry_not_found_error(name));
        }
    }

    Ok(())
}

/// Build the registry not-found error. Carries the typed
/// [`cfgd_core::errors::ModuleError::RegistryNotFound`] so the exit-code downcast
/// in `main.rs` resolves to `ExitCode::NotFound` (6); the attached `CliErrorMeta`
/// drives the stable `{"error":"registry_not_found",...}` payload.
fn registry_not_found_error(name: &str) -> anyhow::Error {
    crate::cli::cli_error_ctx(
        cfgd_core::errors::CfgdError::Module(cfgd_core::errors::ModuleError::RegistryNotFound {
            name: name.to_string(),
        })
        .into(),
        name,
        "registry_not_found",
        format!("Registry '{}' {}", name, cfgd_core::Absence::NotFound),
        serde_json::json!({}),
    )
}

enum RegistryRemoveOutcome {
    Removed,
    NotFound,
    NoRegistries,
}

pub fn cmd_module_registry_rename(
    run: &RunContext<'_>,
    name: &str,
    new_name: &str,
) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    if !cli.config.exists() {
        return Err(no_config_error(printer, &cli.config));
    }

    let cfg = run.config()?;
    let registries = &cfg.spec.modules_effective().registries[..];

    if !registries.iter().any(|s| s.name == name) {
        // Carry the typed RegistryNotFound so the exit-code downcast resolves to
        // ExitCode::NotFound (6), uniform with every other named-resource miss.
        return Err(crate::cli::cli_error_ctx(
            cfgd_core::errors::CfgdError::Module(
                cfgd_core::errors::ModuleError::RegistryNotFound {
                    name: name.to_string(),
                },
            )
            .into(),
            name,
            "registry_not_found",
            format!("Registry '{}' {}", name, cfgd_core::Absence::NotFound),
            serde_json::json!({}),
        ));
    }
    if registries.iter().any(|s| s.name == new_name) {
        return Err(crate::cli::cli_error(
            new_name,
            "already_exists",
            format!("A registry named '{}' already exists", new_name),
            serde_json::json!({}),
        ));
    }

    let profiles_dir = cli
        .config
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("profiles");
    // Listed and read before cfgd.yaml is written: a profile that cannot be
    // read leaves the registry under the name the profiles still use.
    let profiles = cfgd_core::config::scan_profile_manifests(&profiles_dir)
        .map_err(cfgd_core::errors::CfgdError::Config)?;

    // old_name/module → new_name/module
    let old_prefix = format!("{}/", name);
    let new_prefix = format!("{}/", new_name);
    let mut rewrites: Vec<(&Path, String, config::ProfileDocument)> = Vec::new();
    // A silent skip would leave dangling '<old>/...' refs behind the rename.
    let mut skipped: Vec<(&str, String)> = Vec::new();
    for prof in &profiles {
        if let Some(error) = &prof.ambiguity {
            // Which candidate wins is unknowable, so no rewrite happens.
            skipped.push((
                &prof.name,
                cfgd_core::output::collapse_to_subject_line(error),
            ));
            continue;
        }
        for path in &prof.paths {
            let contents = std::fs::read_to_string(path).with_context(|| {
                format!(
                    "cannot read profile {}",
                    cfgd_core::fold_home_in_text(&path.posix().to_string())
                )
            })?;
            let mut profile: config::ProfileDocument = match serde_yaml::from_str(&contents) {
                Ok(p) => p,
                Err(e) => {
                    skipped.push((&prof.name, cfgd_core::output::collapse_to_subject_line(&e)));
                    continue;
                }
            };
            let mut changed = false;
            for module_ref in &mut profile.spec.modules {
                if let Some(module) = module_ref.strip_prefix(&old_prefix) {
                    *module_ref = format!("{new_prefix}{module}");
                    changed = true;
                }
            }
            if changed {
                rewrites.push((path, contents, profile));
            }
        }
    }

    // Update registry name in cfgd.yaml via the shared mutate-write helper.
    super::mutate_config_yaml(&cli.config, |doc| {
        if let Some(registries) = doc
            .get_mut("spec")
            .and_then(|s| s.get_mut("modules"))
            .and_then(|m| m.get_mut("registries"))
            // section-write-ok: renames an entry the typed load above already found
            .and_then(|v| v.as_sequence_mut())
        {
            for entry in registries.iter_mut() {
                if entry.get("name").and_then(|v| v.as_str()) == Some(name) {
                    // section-write-ok: the entry matched by name is a mapping
                    entry["name"] = serde_yaml::Value::String(new_name.to_string());
                    break;
                }
            }
        }
        Ok(())
    })?;

    for (path, contents, profile) in &rewrites {
        crate::cli::helpers::rewrite_user_yaml_with_original(path, contents, profile)?;
    }
    let mut not_rewritten: Vec<&str> = Vec::new();
    for (profile, cause) in skipped {
        printer
            .status(Role::Warn, format!("Profile '{profile}' not rewritten"))
            .detail(format!("'{name}/...' references left as-is: {cause}"));
        if !not_rewritten.contains(&profile) {
            not_rewritten.push(profile);
        }
    }

    printer.emit(
        Doc::new()
            .status(
                Role::Ok,
                format!("Renamed registry '{}' to '{}'", name, new_name),
            )
            .with_data(serde_json::json!({
                "from": name,
                "to": new_name,
                "profilesNotRewritten": not_rewritten,
            })),
    );
    Ok(())
}

pub fn cmd_module_registry_list(run: &RunContext<'_>) -> anyhow::Result<()> {
    let cli = run.cli();
    let printer = run.printer();
    // An empty listing serializes the same element type a populated one does, so a
    // consumer reading the payload sees one shape whether or not a registry exists.
    let no_registries: Vec<super::RegistryListEntry> = Vec::new();
    if !cli.config.exists() {
        printer.emit(
            Doc::new()
                .heading("Module Registries")
                .status(Role::Info, "No config found")
                .with_data(&no_registries),
        );
        return Ok(());
    }

    let cfg = run.config()?;
    let registries = &cfg.spec.modules_effective().registries[..];
    if registries.is_empty() {
        printer.emit(
            Doc::new()
                .heading("Module Registries")
                .status(Role::Info, NO_REGISTRIES_MSG)
                .hint_commands("Add one:", &["cfgd module registry add <git-url>"])
                .with_data(&no_registries),
        );
        return Ok(());
    }

    let entries: Vec<super::RegistryListEntry> = registries
        .iter()
        .map(|s| super::RegistryListEntry {
            name: s.name.clone(),
            url: cfgd_core::display_url(&s.url),
        })
        .collect();

    // acronym-ok: URL is an acronym, which Title Case keeps capitalized.
    let mut t = cfgd_core::output::renderer::Table::new(["Name", "URL"]);
    for e in &entries {
        t = t.row([e.name.clone(), cfgd_core::display_url(&e.url)]);
    }

    printer.emit(
        Doc::new()
            .heading("Module Registries")
            .table(t.without_unfillable_columns())
            .with_data(&entries),
    );

    Ok(())
}

/// Construct the git source URL the registry resolver feeds into
/// `cmd_module_add_remote`. The format is
/// `<registry_base_url>//modules/<module>@<module>/<tag>` — `parse_git_source`
/// treats the segment after `//` as a subdirectory and the segment after `@`
/// as the git tag, so this assembles a single URL that pins
/// `modules/<module>` at the per-module tag `<module>/<tag>` (the prefix lets
/// a single registry repo carry independently versioned modules).
pub(crate) fn build_registry_module_url(base_url: &str, module: &str, tag: &str) -> String {
    let subdir = format!("modules/{}", module);
    format!("{}//{}@{}/{}", base_url, subdir, module, tag)
}

/// Compute the URL string stored in the lockfile entry for a remote module.
///
/// When `git_src.subdir` is `None`, the raw URL the user supplied is preserved
/// verbatim. When a subdir is present the //subdir suffix is stripped (subdir
/// rides in its own `ModuleLockEntry::subdir` field) but tag/ref are
/// re-attached in the canonical `repo@tag` / `repo?ref=branch` shapes — so
/// `cmd_module_upgrade` can later `parse_git_source(url)` and recover the
/// same source coordinates.
pub(super) fn compute_lock_url(raw_url: &str, git_src: &modules::GitSource) -> String {
    if git_src.subdir.is_some() {
        let mut clean = git_src.repo_url.clone();
        if let Some(ref t) = git_src.tag {
            clean = format!("{}@{}", clean, t);
        } else if let Some(ref r) = git_src.git_ref {
            clean = format!("{}?ref={}", clean, r);
        }
        clean
    } else {
        raw_url.to_string()
    }
}

/// Compute the `pinned_ref` field for a `ModuleLockEntry`.
///
/// Precedence: explicit tag > explicit branch ref > commit SHA fallback. The
/// commit SHA fallback is what `cfgd module apply` checks against the remote
/// when the user pinned `@HEAD` or omitted the ref — the lockfile always
/// stores *something* so the reconciler has a deterministic target.
pub(super) fn compute_pinned_ref(git_src: &modules::GitSource, commit: &str) -> String {
    git_src
        .tag
        .clone()
        .or_else(|| git_src.git_ref.clone())
        .unwrap_or_else(|| commit.to_string())
}

/// Append `module_ref` to the named profile's manifest on disk, resolving the
/// manifest through the dual-form lookup so canonical `<name>/profile.yaml`
/// profiles are written back in place (found form, never a new flat twin).
///
/// Returns `true` when the manifest was mutated and rewritten. A missing
/// profile is a silent skip (`false` — the module is still locked); ambiguity
/// and other lookup failures propagate as typed errors.
pub(super) fn add_module_to_profile(
    printer: &Printer,
    profiles_dir: &Path,
    profile_name: &str,
    module_ref: &str,
) -> anyhow::Result<bool> {
    let profile_path = match cfgd_core::config::find_profile_path(profiles_dir, profile_name) {
        Ok(p) => p,
        Err(cfgd_core::errors::ConfigError::ProfileNotFound { .. }) => return Ok(false),
        Err(e) => return Err(cfgd_core::errors::CfgdError::Config(e).into()),
    };
    let contents = std::fs::read_to_string(&profile_path)?;
    let mut doc: config::ProfileDocument = serde_yaml::from_str(&contents)?;
    if !ensure_module_in_profile_doc(&mut doc, module_ref) {
        return Ok(false);
    }
    crate::cli::helpers::rewrite_user_yaml(&profile_path, &doc)?;
    printer.status_simple(
        Role::Ok,
        format!(
            "Added module '{}' to profile '{}'",
            module_ref, profile_name
        ),
    );
    Ok(true)
}

/// Append `module_ref` to a profile's `spec.modules` if not already listed.
///
/// Returns `true` if the document was mutated (so the caller should rewrite
/// it to disk), `false` if `module_ref` was already present (no I/O needed).
/// Idempotent — repeated calls with the same `module_ref` are no-ops after
/// the first.
pub(super) fn ensure_module_in_profile_doc(
    doc: &mut config::ProfileDocument,
    module_ref: &str,
) -> bool {
    if doc.spec.modules.iter().any(|m| m == module_ref) {
        return false;
    }
    doc.spec.modules.push(module_ref.to_string());
    true
}

/// Construct a Quiet Printer for outbound `cfgd_core::modules::*` library
/// calls. The lib owns its own progress surface; this CLI module already
/// drives the user-facing spinner / status above the call, so the lib's
/// emissions are suppressed (inversion of control — the CLI owns the
/// user-facing surface, the lib gets a non-emitting sink).
///
/// Derived from the command's own printer rather than built fresh: a sink
/// built from nothing re-resolves colour and theme, and a lib call that does
/// emit — a warning survives Quiet — would answer to the terminal instead of
/// to `--no-color` and `spec.output.theme`.
fn null_lib_printer(printer: &Printer) -> cfgd_core::output::Printer {
    printer.at_verbosity(cfgd_core::output::Verbosity::Quiet)
}
