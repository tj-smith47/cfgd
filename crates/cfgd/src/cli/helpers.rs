use super::*;
use cfgd_core::PathDisplayExt;
use cfgd_core::output::{Printer, Role};
use cfgd_core::reconciler::DeploySources;

/// An env var or alias as the `name="value"` cfgd renders it.
///
/// The value is quoted unconditionally, through the same
/// [`cfgd_core::posix_double_quoted`] the generated env file's `export EDITOR="nvim"`
/// and `alias catn="cat -n"` lines are written with, so the line that confirms
/// a write and the file it wrote spell one assignment one way. Unquoted, a
/// value holding a space is a different value to the eye: `catn=cat -n` reads
/// as the alias `cat` with a stray `-n` beside it, which is exactly the
/// ambiguity the user's own `--alias catn='cat -n'` quoting existed to remove.
/// Conditional quoting would trade that for a shape the reader has to decode
/// before knowing which rule produced it.
pub(in crate::cli) fn quoted_assignment(name: &str, value: &str) -> String {
    format!("{name}={}", cfgd_core::posix_double_quoted(value))
}

/// Write a freshly scaffolded manifest: prepend the editor schema modeline and
/// write atomically.
///
/// Lives in the binary crate on purpose — the modeline's schema version comes
/// from `env!("CARGO_PKG_VERSION")` evaluated HERE, so it is always the cfgd
/// binary's version (the one the vendored SchemaStore schemas are published
/// under), never cfgd-core's independently-versioned one (which would 404).
/// Scaffold-only: rewrite paths of user-owned files must never inject a
/// modeline and must not use this.
pub(in crate::cli) fn write_scaffold(
    kind: cfgd_core::config::SchemaDocKind,
    path: &Path,
    body: &str,
) -> anyhow::Result<()> {
    let content = cfgd_core::config::with_schema_modeline(kind, env!("CARGO_PKG_VERSION"), body);
    cfgd_core::write_recorded(path, &content)?;
    Ok(())
}

/// Rewrite a user-owned YAML document, re-prepending the file's existing
/// leading comment block (banner comments and the schema modeline).
///
/// Counterpart to `write_scaffold`: scaffolds inject a modeline; rewrites only
/// preserve what the file already had — never inject. Mid-document comments
/// cannot survive the serde round-trip and remain lost.
pub(in crate::cli) fn rewrite_user_yaml<T: serde::Serialize + serde::de::DeserializeOwned>(
    path: &Path,
    value: &T,
) -> anyhow::Result<()> {
    // A missing original is a legitimate first write (comment-free); any
    // other read failure on an EXISTING file must abort the rewrite —
    // atomic_write_str renames over the target regardless of its
    // readability, which would silently strip the comments this helper
    // exists to preserve.
    let original = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    rewrite_user_yaml_with_original(path, &original, value)
}

/// [`rewrite_user_yaml`] for callers that already hold the file's pre-read
/// content, avoiding a second read of the same file.
pub(in crate::cli) fn rewrite_user_yaml_with_original<
    T: serde::Serialize + serde::de::DeserializeOwned,
>(
    path: &Path,
    original: &str,
    value: &T,
) -> anyhow::Result<()> {
    let mut tree = serde_yaml::to_value(value)?;
    prune_absent_sections(&mut tree, 0);
    // An original that does not parse declared nothing; every default is then
    // undeclared, and dropping one changes nothing a reader gets back.
    let declared = serde_yaml::from_str(original).unwrap_or(serde_yaml::Value::Null);
    prune_undeclared_defaults::<T>(&mut tree, &declared);
    let yaml = serde_yaml::to_string(&tree)?;
    cfgd_core::write_recorded(
        path,
        &cfgd_core::config::with_leading_comments(original, &yaml),
    )?;
    Ok(())
}

/// Drop every mapping entry whose value is `null`, `[]` or `{}` — what a
/// typed config's `None` and empty-collection fields serialize as. A serde
/// round-trip of a user's `cfgd.yaml` otherwise writes `daemon: null`,
/// `origin: []`, `secrets: null`, … for every section they never declared,
/// and a `daemon: null` is also what `config set daemon.…` used to refuse to
/// traverse. Pruning here, at the one write every doc rewrite funnels through,
/// covers every doc type and every field added later without a per-field
/// `skip_serializing_if`. Deserialization is unaffected: every one of those
/// fields is `#[serde(default)]`, so an absent key reads back as the same
/// `None`/empty value that was written. The document's own top-level keys
/// (`spec`, `metadata`) are never dropped, and a sequence element is data and
/// is never dropped either.
fn prune_absent_sections(value: &mut serde_yaml::Value, depth: usize) {
    match value {
        // section-write-ok: a remover; it drops only entries that hold nothing
        serde_yaml::Value::Mapping(map) => {
            for entry in map.values_mut() {
                prune_absent_sections(entry, depth + 1);
            }
            if depth > 0 {
                map.retain(|_, v| !is_absent_section(v));
            }
        }
        // section-write-ok: descends into list elements, which it never drops
        serde_yaml::Value::Sequence(seq) => {
            for entry in seq.iter_mut() {
                prune_absent_sections(entry, depth + 1);
            }
        }
        _ => {}
    }
}

fn is_absent_section(value: &serde_yaml::Value) -> bool {
    match value {
        serde_yaml::Value::Null => true,
        serde_yaml::Value::Sequence(seq) => seq.is_empty(),
        serde_yaml::Value::Mapping(map) => map.is_empty(),
        _ => false,
    }
}

/// One step of a path into a YAML tree: a mapping key or a sequence index.
#[derive(Clone)]
enum YamlStep {
    Key(serde_yaml::Value),
    Index(usize),
}

/// Drop every scalar the author never declared whose value is the field's own
/// default (`fileStrategy: Symlink` on a config that never named a strategy).
/// The null/empty prune above cannot see one, and a per-field
/// `skip_serializing_if` would drop it from every `-o json` payload the same
/// struct serializes into, not just from the user's file. The default is
/// detected without naming any type's fields: the tree is re-parsed as `T`
/// with the key removed, and when it re-serializes to the same tree the key
/// carried nothing but what an absent key reads back as. A key the original
/// file declares is kept whatever its value, so a user who wrote the default
/// out on purpose keeps it. Only scalars are candidates: a mapping or sequence
/// is either data or already pruned as an absent section.
///
/// Both sides of the comparison are re-parsed from the tree as it stands, so
/// a key already dropped in this loop cannot make the next candidate look
/// load-bearing: comparing a candidate's round trip against the raw tree made
/// the second of two defaulted keys survive whenever the first was pruned.
fn prune_undeclared_defaults<T: serde::Serialize + serde::de::DeserializeOwned>(
    tree: &mut serde_yaml::Value,
    declared: &serde_yaml::Value,
) {
    let mut candidates = Vec::new();
    collect_undeclared_scalars(
        tree,
        declared,
        Sequences::Descend,
        &mut Vec::new(),
        &mut candidates,
    );
    for path in candidates {
        let mut probe = tree.clone();
        remove_at(&mut probe, &path);
        let (Ok(with), Ok(without)) = (
            serde_yaml::from_value::<T>(tree.clone()),
            serde_yaml::from_value::<T>(probe),
        ) else {
            continue;
        };
        let (Ok(with), Ok(without)) = (serde_yaml::to_value(&with), serde_yaml::to_value(&without))
        else {
            continue;
        };
        if with == without {
            remove_at(tree, &path);
        }
    }
}

/// Whether a traversal enters a declared list. The prune DESCENDS: a scalar
/// carrying nothing but its default inside a declared element is droppable
/// like any other. The report SKIPS: an element of a declared list is data,
/// and neither key walker addresses a sequence, so a path through an index
/// would be a key no writer could ever set.
#[derive(Clone, Copy, PartialEq)]
enum Sequences {
    Descend,
    Skip,
}

fn collect_undeclared_scalars(
    tree: &serde_yaml::Value,
    declared: &serde_yaml::Value,
    sequences: Sequences,
    path: &mut Vec<YamlStep>,
    out: &mut Vec<Vec<YamlStep>>,
) {
    match tree {
        serde_yaml::Value::Mapping(map) => {
            for (key, value) in map {
                path.push(YamlStep::Key(key.clone()));
                // The document's own top-level keys are never candidates.
                if is_scalar(value) {
                    if path.len() > 1
                        && lookup(declared, path).is_none()
                        && !legacy_output_key_declared(declared, path)
                    {
                        out.push(path.clone());
                    }
                } else {
                    collect_undeclared_scalars(value, declared, sequences, path, out);
                }
                path.pop();
            }
        }
        serde_yaml::Value::Sequence(seq) if sequences == Sequences::Descend => {
            for (index, value) in seq.iter().enumerate() {
                path.push(YamlStep::Index(index));
                collect_undeclared_scalars(value, declared, sequences, path, out);
                path.pop();
            }
        }
        _ => {}
    }
}

fn is_scalar(value: &serde_yaml::Value) -> bool {
    matches!(
        value,
        serde_yaml::Value::Bool(_) | serde_yaml::Value::Number(_) | serde_yaml::Value::String(_)
    )
}

/// Every scalar key `value` serializes that `declared` does not name, as
/// dotted paths.
///
/// The read half of the prune above: [`prune_undeclared_defaults`] DELETES
/// these when they carry nothing but a default, and `cfgd config migrate`
/// MATERIALIZES them. One traversal answers both, so a field added to a config
/// struct later cannot be seen by one and missed by the other.
///
/// Every key reported is one the writer that materializes it can address:
/// [`crate::cli::config_cmd::walk_yaml_path_mut`] resolves no sequence
/// element, so the report walks with [`Sequences::Skip`] where the prune
/// descends, and a union's scalar arm reads as the mapping it stands for, so
/// a theme `cfgd init` scaffolded is not reported as a key the writer would
/// then refuse.
pub(in crate::cli) fn undeclared_scalar_keys<T: serde::Serialize>(
    value: &T,
    declared: &serde_yaml::Value,
) -> Vec<String> {
    let Ok(tree) = serde_yaml::to_value(value) else {
        return Vec::new();
    };
    undeclared_scalar_keys_in(tree, declared).0
}

/// [`undeclared_scalar_keys`] over a value already serialized to `tree`,
/// returning the keys with the tree they were read from. A writer that
/// materializes the keys reads each value off that same tree, so the value
/// is serialized once for both halves.
pub(in crate::cli) fn undeclared_scalar_keys_in(
    mut tree: serde_yaml::Value,
    declared: &serde_yaml::Value,
) -> (Vec<String>, serde_yaml::Value) {
    prune_absent_sections(&mut tree, 0);
    let mut out = Vec::new();
    collect_undeclared_scalars(&tree, declared, Sequences::Skip, &mut Vec::new(), &mut out);
    let mut keys: Vec<String> = out.iter().map(|path| dotted_path(path)).collect();
    keys.sort();
    (keys, tree)
}

fn dotted_path(path: &[YamlStep]) -> String {
    let mut out = String::new();
    for step in path {
        // A reported path is walked with [`Sequences::Skip`], so it holds
        // mapping keys alone.
        let YamlStep::Key(key) = step else { continue };
        if !out.is_empty() {
            out.push('.');
        }
        // A config struct serializes every mapping key as a string, so the
        // fallback stands for a shape no cfgd document can hold.
        out.push_str(key.as_str().unwrap_or("?"));
    }
    out
}

/// Where `path` lands in the declared document, or `None` where the document
/// declares nothing there.
///
/// A scalar written where the schema declares a union reads as that union's
/// mapping arm, which is [`crate::cli::config_cmd::walk_yaml_path`]'s own
/// reading: `theme: dracula` IS `theme: {name: dracula}`, so a document
/// scaffolded by `cfgd init` declares `spec.output.theme.name` and the key is
/// not reported as one the file is missing.
fn lookup<'a>(tree: &'a serde_yaml::Value, path: &[YamlStep]) -> Option<&'a serde_yaml::Value> {
    let mut node = tree;
    for (i, step) in path.iter().enumerate() {
        match step {
            YamlStep::Key(key) => match node.as_mapping() {
                Some(map) => node = map.get(key)?,
                None => {
                    let field = union_arm_field(node, &path[..i])?;
                    // The arm's one field answers from the scalar itself;
                    // every other key beneath it is absent.
                    return (i + 1 == path.len() && key.as_str() == Some(field)).then_some(node);
                }
            },
            YamlStep::Index(index) => node = node.as_sequence()?.get(*index)?,
        }
    }
    Some(node)
}

/// The union field a scalar standing at `walked` stands for, or `None` where
/// the scalar is a genuine leaf.
///
/// The table is the one both key walkers read, keyed relative to `spec`,
/// while these paths are rooted at the document, so the leading `spec` comes
/// off before asking it.
fn union_arm_field(scalar: &serde_yaml::Value, walked: &[YamlStep]) -> Option<&'static str> {
    if !super::config_cmd::is_union_scalar(scalar) {
        return None;
    }
    let segments: Vec<&str> = walked
        .iter()
        .map(|step| match step {
            YamlStep::Key(key) => key.as_str(),
            YamlStep::Index(_) => None,
        })
        .collect::<Option<_>>()?;
    let ["spec", relative @ ..] = segments.as_slice() else {
        return None;
    };
    super::config_cmd::scalar_union_field(relative)
}

/// Whether `path` (rooted at the document) falls under a
/// [`cfgd_core::config::LEGACY_OUTPUT_KEYS`] NEW spelling for which the
/// document already declares the OLD flat key. `spec.theme` folds into
/// `spec.output.theme` at parse time (`fold_legacy_output`), so a typed
/// value built from a legacy-only document carries `spec.output.theme`
/// whether or not the document itself names it — without this check that
/// reads as a field `cfgd config migrate` should materialize, and writing it
/// alongside a `spec.theme` the fold never clears is what put both keys on
/// disk and made the next load report them as conflicting.
fn legacy_output_key_declared(declared: &serde_yaml::Value, path: &[YamlStep]) -> bool {
    let dotted = dotted_path(path);
    cfgd_core::config::LEGACY_OUTPUT_KEYS
        .iter()
        .any(|(old, new)| {
            (dotted == *new || dotted.starts_with(&format!("{new}.")))
                && declared_flat_key(declared, old)
        })
}

/// Whether the dot-separated flat key `old` (e.g. `spec.theme`) is a mapping
/// key the document declares, whatever its value.
fn declared_flat_key(declared: &serde_yaml::Value, old: &str) -> bool {
    let mut node = declared;
    for segment in old.split('.') {
        let Some(next) = node
            .as_mapping()
            .and_then(|m| m.get(serde_yaml::Value::String(segment.to_string())))
        else {
            return false;
        };
        node = next;
    }
    true
}

fn remove_at(tree: &mut serde_yaml::Value, path: &[YamlStep]) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let parent = parents.iter().try_fold(tree, |node, step| match step {
        // section-write-ok: descends to what is removed, creating nothing
        YamlStep::Key(key) => node.as_mapping_mut()?.get_mut(key),
        // section-write-ok: descends to what is removed, creating nothing
        YamlStep::Index(index) => node.as_sequence_mut()?.get_mut(*index),
    });
    // section-write-ok: removes a key, and an absent parent holds none
    if let (Some(map), YamlStep::Key(key)) = (parent.and_then(|p| p.as_mapping_mut()), last) {
        map.remove(key);
    }
}

/// Surface every deprecation message `warn_on_legacy_theme_keys` collected
/// while parsing `cfg` (legacy `theme.overrides.*` keys today; any future
/// `parse_config`-time deprecation lands here too) — this is the one drain
/// point every command boundary that reads the user's real `cfgd.yaml` and
/// owns a `Printer` calls right after a successful load. A thin CLI-scoped
/// alias over `CfgdConfig::drain_deprecations`, kept so every existing
/// command-boundary call site can go on spelling this name; the daemon's own
/// startup / SIGHUP-reload sites call the core method directly, since they
/// parse config in cfgd-core and cannot reach a binary-crate helper.
pub(in crate::cli) fn drain_config_deprecations(printer: &Printer, cfg: &mut CfgdConfig) {
    cfg.drain_deprecations(printer);
}

/// The profile `cli` selects against an already-parsed `cfg` whose file is
/// `config_path`, reading the host binding from the run's `state.db` without
/// creating it. [`RunContext::selection`] is the one caller under a run.
pub(in crate::cli) fn profile_selection(
    cli: &Cli,
    cfg: &CfgdConfig,
    config_path: &Path,
) -> config::ProfileSelection {
    let db = run_state_db(cli.state_dir.as_deref(), cli.scope());
    config::read_selection(
        &cfg.spec,
        cli.profile_override().as_ref(),
        db.as_deref(),
        config_path,
    )
}

/// The row a surface printing the document's `spec.profile` adds for the
/// profile this machine runs, when something other than `spec.profile` chose
/// it: the name, annotated with what chose it.
pub(in crate::cli) fn selected_profile_row(
    selection: &config::ProfileSelection,
) -> Option<cfgd_core::output::KvPair> {
    match (selection.reason.header_note(), selection.name.as_deref()) {
        (Some(note), Some(name)) => Some(cfgd_core::output::KvPair::annotated(
            "Selected Profile",
            name,
            note,
        )),
        _ => None,
    }
}

/// The selected profile `profile_name` resolved through the profiles
/// directory, with the source-delivered-profile decoration on a miss.
///
/// [`RunContext::config_and_profile`] resolves through here, so every surface
/// answering "which profile is in force" applies the same rule.
pub(in crate::cli) fn resolve_profile_for(
    cli: &Cli,
    cfg: &CfgdConfig,
    profile_name: &str,
) -> anyhow::Result<(String, ResolvedProfile)> {
    match config::resolve_profile(profile_name, &profiles_dir(cli)) {
        Ok(resolved) => Ok((profile_name.to_string(), resolved)),
        Err(e) => Err(decorate_profile_not_found(cli, cfg, profile_name, e)),
    }
}

/// The config, the profile a run applies, the resolved profile's name (none
/// for an isolated `--module` run) and whether the config came from the
/// document (false when an isolated run fell back to an empty config).
pub(in crate::cli) type ModuleScopedLoad<'a> = (
    std::borrow::Cow<'a, CfgdConfig>,
    std::borrow::Cow<'a, ResolvedProfile>,
    Option<String>,
    bool,
);

/// Load config and resolve a profile, with the `--module` isolate mode
/// shared by `cmd_apply` and `cmd_plan`: when `module_filter` names one or
/// more modules and `with_profile` is false, the run is ISOLATED from the
/// active profile unconditionally — a profile is never even resolved, so a
/// profile that DOES resolve can no longer leak its packages/files/env/
/// aliases/system/scripts into a run the caller asked to isolate. `--module
/// --with-profile` (or no `--module` at all) behaves exactly like a normal
/// run: the active profile must resolve, same as `cfgd apply` with no flags.
///
/// Reads (and drains) the run's config EXACTLY ONCE regardless of which
/// branch is taken, so a legacy-key deprecation notice lands on the user's
/// terminal once for one `apply --module x` / `plan --module x` invocation.
pub(in crate::cli) fn load_config_and_profile_module_scoped<'a>(
    run: &'a RunContext<'_>,
    module_filter: &[String],
    with_profile: bool,
) -> anyhow::Result<ModuleScopedLoad<'a>> {
    use std::borrow::Cow;
    if module_filter.is_empty() || with_profile {
        let (cfg, profile_name, resolved) = run.config_and_profile()?;
        return Ok((
            Cow::Borrowed(cfg),
            Cow::Borrowed(resolved),
            Some(profile_name.to_string()),
            true,
        ));
    }
    let cli = run.cli();

    // `minimal_config()` subscribes to nothing, and that fabricated empty
    // list must never reach the decision sweep: it would read as "no
    // source is subscribed any more" and delete every decision row on the
    // machine, turning "awaiting your answer" into "applies silently" with
    // nothing to recover from.
    let (cfg, config_parsed) = match run.config() {
        Ok(cfg) => (Cow::Borrowed(cfg), true),
        Err(_) => (Cow::Owned(config::minimal_config()), false),
    };

    // Isolation skips composing the profile's CONTENT, but an explicit
    // `--profile` still names a real thing every module script reads back as
    // `CFGD_PROFILE`: a typo here must not silently become the literal
    // string a script trusts. A name the config selects stays best-effort:
    // it was never typed on THIS invocation, so there is no input to validate.
    if let Some(overriding) = cli.profile_override()
        && let Err(e) = config::resolve_profile(overriding.name(), &profiles_dir(cli))
    {
        return Err(decorate_profile_not_found(cli, &cfg, overriding.name(), e));
    }

    let resolved = empty_resolved_profile(module_filter, &run.active_profile_name());
    Ok((cfg, Cow::Owned(resolved), None, config_parsed))
}

/// Turn a bare `ProfileNotFound` into an actionable error when the requested
/// profile is actually delivered by a subscribed source. cfgd's composition
/// model requires the active/selected profile to be a LOCAL profile; a
/// source-delivered profile is a building block you wrap by setting that
/// source's `subscription.profile`. Without this, the user sees only "profile
/// not found" with no clue the name exists remotely.
///
/// Best-effort and side-effect-free: it scans each subscribed source's on-disk
/// profile cache (no network, no signature verification). Any failure to
/// classify — including a non-`ProfileNotFound` error or no providing source —
/// returns the original error unchanged, preserving the typed exit code.
fn decorate_profile_not_found(
    cli: &Cli,
    cfg: &CfgdConfig,
    profile_name: &str,
    original: cfgd_core::errors::CfgdError,
) -> anyhow::Error {
    use cfgd_core::errors::{CfgdError, ConfigError};

    // Only the not-found case (typo OR source-delivered) is decoratable; a
    // circular-inheritance or parse error must surface as-is.
    if !matches!(
        &original,
        CfgdError::Config(ConfigError::ProfileNotFound { .. })
    ) {
        return original.into();
    }

    let providers = sources_providing_profile(cli, cfg, profile_name);
    if providers.is_empty() {
        // A plain typo: no source delivers this name. Bare ProfileNotFound, exit 6.
        return original.into();
    }

    let providers_list = providers.join(", ");
    // `--config` may name a DIRECTORY (the default resolves a dir, then joins the
    // config filename); normalize to the concrete file the user must open.
    let config_file = cfgd_core::config::resolve_config_path(&cli.config);

    // Prose stays in hints (one `→` line each); the YAML wrap goes in a tight,
    // copy-pasteable code block. Schema: spec.sources[].subscription.profile
    // wires the source profile in (see docs/sources.md); spec.profile is the
    // local active profile.
    let hints = vec![
        cfgd_core::output::HintCommands::from(cfgd_core::output::collapse_to_subject_line(
            format!(
                "Profile '{profile_name}' is delivered by {}: {providers_list}. The active/selected profile must be a LOCAL profile; wrap the source profile in one.",
                cfgd_core::plural_noun(providers.len(), "source")
            ),
        )),
        cfgd_core::output::HintCommands::from(cfgd_core::output::collapse_to_subject_line(
            format!(
                "Set the source's subscription.profile in {}:",
                config_file.posix()
            ),
        )),
    ];

    let code_block = vec![
        "spec:".to_string(),
        "  sources:".to_string(),
        format!("    - name: {}", providers[0]),
        "      subscription:".to_string(),
        format!("        profile: {profile_name}"),
    ];

    let extras = serde_json::json!({
        "profile": profile_name,
        "sources": providers,
    });

    crate::cli::cli_error_ctx_with_hints_and_block(
        original.into(),
        profile_name,
        "profile_source_delivered",
        format!("profile not found: {profile_name}"),
        extras,
        hints,
        code_block,
    )
}

/// Names of subscribed sources whose on-disk profile cache contains a profile
/// named `profile_name`, in either manifest form (canonical bundle or legacy
/// flat). Best-effort: a source with no cache, an unreadable dir, or no match
/// is simply omitted (never an error). An ambiguous name still counts — the
/// source does deliver that profile, however malformed its layout.
fn sources_providing_profile(cli: &Cli, cfg: &CfgdConfig, profile_name: &str) -> Vec<String> {
    // home-optional-ok: a hint naming sources; a cache with no location holds none
    let Ok(cache_dir) = source_cache_dir(cli) else {
        return Vec::new();
    };
    let mgr = SourceManager::new(&cache_dir);
    cfg.spec
        .sources
        .iter()
        .filter(|spec| {
            // Membership probe of the three known manifest paths — a full
            // directory scan per source would stat every profile just to
            // answer "is this one name present?".
            let dir = mgr.cached_profiles_dir(&spec.name);
            matches!(
                cfgd_core::config::find_profile_path(&dir, profile_name),
                Ok(_) | Err(cfgd_core::errors::ConfigError::AmbiguousProfile { .. })
            )
        })
        .map(|spec| spec.name.clone())
        .collect()
}

/// One resolved `--package` token.
///
/// Three names, because three different surfaces need three different ones and
/// collapsing any two of them is how a token lands somewhere the user cannot
/// find it: `schema_path` is what the user typed and what a confirmation line
/// echoes back (`brew.taps`), `slot` is the key the package spec is written
/// through, and `manager` is the REGISTERED manager name — the only one of the
/// three that is ever persisted as a manager (a module entry's `prefer`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::cli) struct PackageRef {
    /// `None` for a bare name, which takes the platform's native manager.
    pub schema_path: Option<String>,
    pub slot: Option<String>,
    pub manager: Option<String>,
    pub name: String,
}

impl PackageRef {
    /// The key [`crate::packages::add_package`] / `remove_package` write through.
    pub(in crate::cli) fn slot_or<'a>(&'a self, native: &'a str) -> &'a str {
        self.slot.as_deref().unwrap_or(native)
    }

    /// The word a confirmation line calls this entry — `Added tap:` for
    /// `brew.taps`, `Added cask:` for `brew.casks`, `Added package:` for
    /// everything else including a bare name and a custom manager.
    ///
    /// Read off the schema table rather than decided here, so the add verb and
    /// the remove verb cannot disagree and a new sub-list gets its noun from
    /// one place.
    pub(in crate::cli) fn noun(&self) -> &'static str {
        self.schema_path
            .as_deref()
            .and_then(cfgd_core::config::package_schema_path)
            .map_or(cfgd_core::config::DEFAULT_PACKAGE_NOUN, |p| p.noun())
    }

    /// [`Self::noun`] opening a sentence (`Tap 'x' not found in brew.taps`).
    /// Every noun in the table is one plain ASCII word.
    pub(in crate::cli) fn noun_capitalized(&self) -> String {
        let noun = self.noun();
        let mut chars = noun.chars();
        match chars.next() {
            Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
            None => noun.to_string(),
        }
    }

    /// `tj-smith47/tap (brew.taps)` — the schema path the value was written
    /// to, so the confirmation names a path the user can go and look at.
    pub(in crate::cli) fn display(&self, native: &str) -> String {
        format!(
            "{} ({})",
            self.name,
            self.schema_path.as_deref().unwrap_or(native)
        )
    }
}

/// Parse a `--package` flag value into the schema path it names.
///
/// ```text
/// --package <manager>[.<list>]:<name>   brew:ripgrep  brew.taps:tj-smith47/tap  apt:libc6:amd64
/// --package <name>                      the platform's native manager
/// ```
///
/// A colon-carrying token whose prefix names nothing is an ERROR, never a bare
/// name: `--package brew.tap:tj-smith47/tap` used to be accepted as an apt
/// package literally called `brew.tap:tj-smith47/tap`, which installs
/// nothing and is discovered only when the apply fails. The name keeps every
/// colon after the first, so `apt:libc6:amd64` is the apt package `libc6:amd64`.
///
/// Both returns carry a name the config parser will judge on the next load, so
/// the same grammar refuses it here: a setter that writes a name the parser
/// then refuses leaves a document no command can read until it is hand-edited.
pub(in crate::cli) fn parse_package_flag(
    s: &str,
    custom_managers: &[String],
    native: &str,
) -> anyhow::Result<PackageRef> {
    let Some((prefix, name)) = s.split_once(':') else {
        validate_flag_package_name(s)?;
        return Ok(PackageRef {
            schema_path: None,
            slot: None,
            manager: None,
            name: s.to_string(),
        });
    };
    if prefix.is_empty() || name.is_empty() {
        return Err(crate::cli::invalid_argument(
            "--package",
            s,
            format!(
                "invalid package '--package {s}' — expected <manager>[.<list>]:<name> or a bare name"
            ),
        ));
    }
    validate_flag_package_name(name)?;
    if let Some(path) = cfgd_core::config::package_schema_path(prefix) {
        return Ok(PackageRef {
            schema_path: Some(path.path.to_string()),
            slot: Some(path.slot.to_string()),
            manager: Some(path.manager.to_string()),
            name: name.to_string(),
        });
    }
    if custom_managers.iter().any(|c| c == prefix) {
        return Ok(PackageRef {
            schema_path: Some(prefix.to_string()),
            slot: Some(prefix.to_string()),
            manager: Some(prefix.to_string()),
            name: name.to_string(),
        });
    }
    Err(unknown_package_prefix(
        s,
        prefix,
        name,
        custom_managers,
        native,
    ))
}

/// Judge a `--package` name against the grammar the config parser holds.
///
/// The removal direction takes the same check: a name the parser will not hold
/// cannot be present to remove, and refusing both keeps one answer for what a
/// package may be called.
fn validate_flag_package_name(name: &str) -> anyhow::Result<()> {
    cfgd_schema::validate_package_name("--package", name)
        .map_err(|e| crate::cli::invalid_argument("--package", name, e.to_string()))
}

/// The `--package` tokens that WOULD remove `name` from `packages`, for a bare
/// removal that resolved to the native manager and found nothing there.
///
/// A bare token means "the platform's native manager", so `--package -ripgrep`
/// on a Debian host looks in `apt` alone and reports a miss for a package
/// sitting in `brew.formulae`. Naming the token that works is the only useful
/// answer; one path per write SLOT, since two paths reaching the same list
/// (`apt` and `apt.packages`) would offer the same removal twice.
pub(in crate::cli) fn removal_tokens_for(
    name: &str,
    packages: &cfgd_core::config::PackagesSpec,
) -> Vec<String> {
    let mut seen: Vec<&str> = Vec::new();
    let mut tokens = Vec::new();
    for entry in cfgd_core::config::PACKAGE_SCHEMA_PATHS {
        if seen.contains(&entry.slot) {
            continue;
        }
        seen.push(entry.slot);
        if cfgd_core::config::desired_packages_for_spec(entry.slot, packages)
            .iter()
            .any(|p| p == name)
        {
            tokens.push(format!("--package -{}:{name}", entry.path));
        }
    }
    for custom in &packages.custom {
        if custom.packages.iter().any(|p| p == name) {
            tokens.push(format!("--package -{}:{name}", custom.name));
        }
    }
    tokens
}

/// The error a `--package` prefix that names nothing gets, with whichever hint
/// its shape earns.
fn unknown_package_prefix(
    token: &str,
    prefix: &str,
    name: &str,
    custom_managers: &[String],
    native: &str,
) -> anyhow::Error {
    // A REGISTERED manager name that is not a schema path is one of the two
    // virtual brew managers: the user reached for the wire spelling, and the
    // schema spells the same thing differently.
    if let Some(path) = cfgd_core::config::PACKAGE_SCHEMA_PATHS
        .iter()
        .find(|p| p.slot == prefix && p.path != prefix)
    {
        return crate::cli::invalid_argument(
            "--package",
            token,
            format!(
                "unknown package manager '{prefix}' in '--package {token}'; \
                 use {}:{name}",
                path.path
            ),
        );
    }
    let mut known: Vec<String> = cfgd_core::config::PACKAGE_SCHEMA_PATHS
        .iter()
        .map(|p| p.path.to_string())
        .collect();
    known.extend(custom_managers.iter().cloned());
    known.sort();
    let known = known.join(", ");
    // A prefix whose first dot-segment names no manager either is not a
    // mis-spelled schema path at all — it is part of the package's own name
    // (`libc6:amd64`), and what the user wants is the native manager in front.
    let manager_shaped = cfgd_core::config::package_schema_path(
        prefix
            .split_once('.')
            .map(|(head, _)| head)
            .unwrap_or(prefix),
    )
    .is_some();
    let message = if manager_shaped {
        format!("unknown package manager '{prefix}' in '--package {token}'; known: {known}")
    } else {
        format!(
            "unknown package manager '{prefix}' in '--package {token}'; \
             did you mean {native}:{token}? (known: {known})"
        )
    };
    crate::cli::invalid_argument("--package", token, message)
}

/// The `spec.backups[]` units an apply runs unconditionally.
///
/// A schedule-less unit has no timer to fire it, so every non-dry-run apply is
/// its trigger. `plan` and `apply` share this so the preview can never list work
/// the run then skips, or omit work the run then does.
pub(in crate::cli) fn pending_backups(
    merged: &cfgd_core::config::MergedProfile,
) -> Vec<&cfgd_core::config::BackupSpec> {
    merged
        .backups
        .iter()
        .filter(|b| cfgd_core::backup::runs_with_apply(b))
        .collect()
}

/// Build an empty ResolvedProfile for module-only operations that don't need
/// a real profile (status --module, verify --module, apply --module without profile).
pub(in crate::cli) fn empty_resolved_profile(
    module_names: &[String],
    profile_name: &str,
) -> ResolvedProfile {
    ResolvedProfile::of_modules(module_names, profile_name)
}

pub(in crate::cli) use cfgd_core::reconciler::{CFGD_BACKUP_SUFFIX, cfgd_backup_path};

/// Parse a `--file` value into (source_path, target_path).
/// - `<path>` without `:` → adopt in place: source=path, target=path
/// - `<source>:<target>` → explicit mapping
pub(in crate::cli) fn parse_file_spec(spec: &str) -> anyhow::Result<(PathBuf, PathBuf)> {
    // On Windows, paths like C:\foo contain colons that are NOT source:target separators.
    // A drive letter is a single ASCII letter followed by `:` and `\` or `/`.
    // The first colon is skipped when it's part of a drive letter prefix.
    let split_pos = spec.char_indices().find_map(|(i, c)| {
        if c == ':' {
            // Skip if this colon is at position 1 and preceded by a single ASCII letter
            // (i.e., a Windows drive letter like C: or D:)
            if i == 1 && spec.as_bytes()[0].is_ascii_alphabetic() {
                return None;
            }
            Some(i)
        } else {
            None
        }
    });

    if let Some(pos) = split_pos {
        let source = &spec[..pos];
        let target = &spec[pos + 1..];
        // Target may also start with a drive letter — handle C:\path after the separator
        if source.is_empty() {
            return Err(crate::cli::invalid_argument(
                "--file",
                spec,
                format!("empty source in file spec: {}", spec),
            ));
        }
        if target.is_empty() {
            return Err(crate::cli::invalid_argument(
                "--file",
                spec,
                format!("empty target in file spec: {}", spec),
            ));
        }
        Ok((
            // home-refusal-ok: a create verb's `--file` argument; no apply or plan path reaches it
            cfgd_core::expand_tilde(Path::new(source), "--file source")?,
            cfgd_core::expand_tilde(Path::new(target), cfgd_core::FILE_TARGET_ROLE)?,
        ))
    } else {
        // home-refusal-ok: a create verb's `--file` argument; no apply or plan path reaches it
        let expanded = cfgd_core::expand_tilde(Path::new(spec), "--file source")?;
        Ok((expanded.clone(), expanded))
    }
}

/// One `--file` that [`plan_file_adoption`] accepted and [`adopt_files`] moves
/// into the repository.
#[derive(Debug)]
pub(in crate::cli) struct FileAdoption {
    source: PathBuf,
    dest: PathBuf,
    /// The name the file takes in the repository directory.
    pub basename: String,
    /// Where the file is deployed on the machine.
    pub target: PathBuf,
}

/// The name a `--file` argument takes in a repository directory.
pub(in crate::cli) fn file_spec_basename(spec: &str) -> anyhow::Result<String> {
    let (source, _) = parse_file_spec(spec)?;
    let name = source.file_name().ok_or_else(|| {
        crate::cli::invalid_argument(
            "--file",
            spec,
            // absolute-path-ok: a returned error names the path the caller typed
            format!("Invalid file path: {}", source.posix()),
        )
    })?;
    Ok(name.to_string_lossy().to_string())
}

/// One entry of a module or profile already holding the name a `--file` takes.
pub(in crate::cli) struct ManagedName {
    pub target: PathBuf,
    /// The repository copy differs from the deployed file by design (it is
    /// encrypted, or a patch), so comparing the two says nothing.
    pub opaque: bool,
}

/// Accept a `--file` whose name `owner` already manages when it is the managed
/// file itself, and refuse it when it is another one. `kept` is the copy in
/// the repository and `entries` what declares it.
///
/// The managed file is the copy, a link to it, or what is deployed at a
/// declared target: gone, or holding the same content.
pub(in crate::cli) fn refuse_another_file_of_that_name(
    owner: &str,
    spec: &str,
    kept: &Path,
    entries: &[ManagedName],
) -> anyhow::Result<()> {
    let (source, target) = parse_file_spec(spec)?;
    if cfgd_core::names_the_same_path(&source, kept) {
        return Ok(());
    }
    let basename = file_spec_basename(spec)?;
    let refuse = |message: String| {
        crate::cli::cli_error(
            owner,
            "already_exists",
            message,
            serde_json::json!({ "flag": "--file", "basename": basename }),
        )
    };
    let missing = source.symlink_metadata().is_err();
    for entry in entries {
        let declared = cfgd_core::expand_tilde(&entry.target, cfgd_core::FILE_TARGET_ROLE)?;
        if source != declared && target != declared {
            continue;
        }
        if missing || (entry.opaque && source == declared) || same_content(&source, kept) {
            return Ok(());
        }
        return Err(refuse(format!(
            "'{}' differs from the copy '{owner}' manages at {}, so it was not imported; copy it over the managed one to keep it",
            source.posix(),
            kept.posix()
        )));
    }
    if missing {
        return Err(source_not_found(&source));
    }
    Err(refuse(format!(
        "'{owner}' already manages a file named '{basename}', so '{}' was not imported; rename it and run the command again",
        source.posix()
    )))
}

/// The target a `--file` naming a file `owner` already manages moves it to, or
/// `None` when it names no target or one the file already has.
pub(in crate::cli) fn moved_target(
    owner: &str,
    spec: &str,
    entries: &[ManagedName],
) -> anyhow::Result<Option<PathBuf>> {
    let (source, target) = parse_file_spec(spec)?;
    if source == target {
        return Ok(None);
    }
    for entry in entries {
        if cfgd_core::expand_tilde(&entry.target, cfgd_core::FILE_TARGET_ROLE)? == target {
            return Ok(None);
        }
    }
    if entries.len() > 1 {
        return Err(crate::cli::invalid_argument(
            "--file",
            spec,
            format!(
                "'{owner}' deploys '{}' to {} targets, so which one to move to '{}' is unclear; remove the one you no longer want with `--file=-<target>` first",
                file_spec_basename(spec)?,
                entries.len(),
                target.posix()
            ),
        ));
    }
    Ok(Some(target))
}

/// What a confirmation says of a managed file whose target moved.
pub(in crate::cli) fn moved_file_label(basename: &str, arrow: &str, target: &Path) -> String {
    format!(
        "{basename} {arrow} {}",
        cfgd_core::fold_home_in_text(&target.display_posix())
    )
}

/// Refuse a `--file` whose target one of `declared` already is: a document
/// deploying two files to one path deploys only one of them.
pub(in crate::cli) fn refuse_taken_target(
    owner: &str,
    target: &Path,
    declared: impl IntoIterator<Item = PathBuf>,
) -> anyhow::Result<()> {
    for held in declared {
        if cfgd_core::expand_tilde(&held, cfgd_core::FILE_TARGET_ROLE)? == target {
            return Err(crate::cli::cli_error(
                owner,
                "already_exists",
                format!(
                    "'{owner}' already deploys a file to {}; name another target",
                    target.posix()
                ),
                serde_json::json!({ "flag": "--file", "path": cfgd_core::to_posix_string(target) }),
            ));
        }
    }
    Ok(())
}

fn same_content(a: &Path, b: &Path) -> bool {
    if a.is_dir() && b.is_dir() {
        return cfgd_core::reconciler::dir_trees_equal(a, b)
            && cfgd_core::reconciler::dir_trees_equal(b, a);
    }
    matches!((std::fs::read(a), std::fs::read(b)), (Ok(a), Ok(b)) if a == b)
}

fn source_not_found(source: &Path) -> anyhow::Error {
    crate::cli::cli_error(
        cfgd_core::to_posix_string(source),
        "not_found",
        format!("File not found: {}", source.posix()),
        serde_json::json!({ "flag": "--file" }),
    )
}

/// Check every `--file` argument against `repo_dir`, touching nothing. `owner`
/// is the module or profile taking the files.
///
/// Adopting replaces the original with a symlink to the copy, so a copy written
/// over by a second file is content lost for good. A name given twice, or one
/// already present in `repo_dir`, is refused here for that reason.
pub(in crate::cli) fn plan_file_adoption(
    owner: &str,
    file_specs: &[String],
    repo_dir: &Path,
) -> anyhow::Result<Vec<FileAdoption>> {
    let mut results = Vec::with_capacity(file_specs.len());
    let mut names = std::collections::HashSet::with_capacity(file_specs.len());
    for spec in file_specs {
        let (source, target) = parse_file_spec(spec)?;
        if !source.exists() {
            return Err(source_not_found(&source));
        }

        // Reject sources in system directories to prevent path traversal attacks.
        // module create --file copies the source then replaces it with a symlink,
        // so importing /etc/passwd would delete it and replace with a symlink.
        let canonical_source = source
            .canonicalize()
            .unwrap_or_else(|_| source.to_path_buf());
        // These prefixes are checked against both the original and canonical path.
        // /var is omitted here because on macOS /var/folders is the user temp
        // directory — tempfile crates produce paths under /var/folders/… which
        // must remain importable.  /var on Linux is covered via canonical_source
        // (Linux does not redirect /var, so original == canonical there).
        let forbidden_prefixes: &[&str] = &[
            "/etc",
            "/usr",
            "/bin",
            "/sbin",
            "/boot",
            "/sys",
            "/proc",
            "/lib",
            "/lib64",
            "/dev",
            "/snap",
            // macOS symlinks /etc → /private/etc; check canonical to catch traversal.
            "/private/etc",
        ];
        for prefix in forbidden_prefixes {
            if source.starts_with(prefix) || canonical_source.starts_with(prefix) {
                return Err(crate::cli::invalid_argument(
                    "--file",
                    spec,
                    format!(
                        "Refusing to import '{}': source is in system directory {}",
                        source.posix(),
                        prefix
                    ),
                ));
            }
        }
        // Check /var against the canonical path only. On Linux canonical == original
        // so this catches system /var correctly. On macOS /var symlinks to
        // /private/var, so temp files (/var/folders/…) canonicalize to
        // /private/var/folders/… which does not start with /var — safe to allow.
        if canonical_source.starts_with("/var") {
            return Err(crate::cli::invalid_argument(
                "--file",
                spec,
                format!(
                    "Refusing to import '{}': source is in system directory /var",
                    source.posix()
                ),
            ));
        }

        let basename = file_spec_basename(spec)?;
        // Folded on every system: the repository may be checked out on a disk
        // that ignores case.
        if !names.insert(basename.to_lowercase()) {
            return Err(crate::cli::cli_error(
                owner,
                "duplicate_basename",
                format!(
                    "Duplicate file basename '{basename}': multiple files would overwrite each other in {}",
                    repo_dir.posix()
                ),
                serde_json::json!({ "basename": basename }),
            ));
        }
        let dest = repo_dir.join(&basename);
        if let Some(taken) = cfgd_core::taken_in_any_case(&dest) {
            return Err(crate::cli::cli_error(
                owner,
                "already_exists",
                format!(
                    "{} already exists, so '{}' was not imported; rename one of them or remove the file that is there",
                    taken.posix(),
                    source.posix()
                ),
                serde_json::json!({ "flag": "--file", "basename": basename }),
            ));
        }
        let planned = results.iter().map(|f: &FileAdoption| f.target.clone());
        refuse_taken_target(owner, &target, planned)?;
        results.push(FileAdoption {
            source,
            dest,
            basename,
            target,
        });
    }
    Ok(results)
}

/// Copy each planned file into the repository and leave a symlink to the copy
/// where it was. Called once nothing else can refuse the command. A failure
/// leaves every file where it was and no copy in the repository.
pub(in crate::cli) fn adopt_files(files: &[FileAdoption], printer: &Printer) -> anyhow::Result<()> {
    for left in adopt_files_with(files, &cfgd_core::create_symlink)? {
        printer.status_simple(
            Role::Warn,
            format!(
                "Could not remove the previous copy {}; delete it",
                cfgd_core::fold_home_in_text(&left.display_posix())
            ),
        );
    }
    Ok(())
}

/// Makes the link given second, pointing at the path given first.
type MakeLink<'a> = &'a dyn Fn(&Path, &Path) -> std::io::Result<()>;

/// Every link is made beside its file before any file gives way to one, since a
/// host may refuse to make links at all. Answers the directories holding an
/// original that could not be deleted afterwards.
fn adopt_files_with(files: &[FileAdoption], link: MakeLink) -> anyhow::Result<Vec<PathBuf>> {
    let mut staged = Vec::with_capacity(files.len());
    for (tried, file) in files.iter().enumerate() {
        match stage_adoption(file, link) {
            Ok(staging) => staged.push(staging),
            Err(e) => return Err(undo_adoption(files, staged, tried, 0, e)),
        }
    }
    for (tried, file) in files.iter().enumerate() {
        if let Some(staging) = &staged[tried]
            && let Err(e) = swap_for_link(&file.source, staging.path())
        {
            return Err(undo_adoption(files, staged, tried, tried + 1, e));
        }
    }
    Ok(staged
        .into_iter()
        .flatten()
        .filter_map(|staging| {
            let path = staging.path().to_path_buf();
            staging.close().is_err().then_some(path)
        })
        .collect())
}

const STAGED_LINK: &str = "link";
const STAGED_ORIGINAL: &str = "original";

/// Copy `file` into the repository and make its link in a new directory beside
/// the original. `None` for a source that is itself a link, which stays.
fn stage_adoption(
    file: &FileAdoption,
    link: MakeLink,
) -> anyhow::Result<Option<tempfile::TempDir>> {
    let FileAdoption { source, dest, .. } = file;
    cfgd_core::ensure_parent_dir(dest)?;
    if source.is_dir() {
        cfgd_core::copy_dir_recursive(source, dest)?;
    } else {
        // unrecorded-write-ok: the user's own file, adopted into their repository
        std::fs::copy(source, dest)?;
    }
    if source.is_symlink() {
        return Ok(None);
    }
    let staging = tempfile::Builder::new()
        .prefix(".cfgd-adopt-")
        .tempdir_in(source.parent().unwrap_or_else(|| Path::new(".")))?;
    link(dest, &staging.path().join(STAGED_LINK))?;
    Ok(Some(staging))
}

/// Put the staged link at `source`, keeping the original in `staging`.
fn swap_for_link(source: &Path, staging: &Path) -> anyhow::Result<()> {
    let original = staging.join(STAGED_ORIGINAL);
    // With a second name for the original, the rename replaces it in one move.
    // A directory, or a disk without hard links, has to be moved aside first.
    if source.is_dir() || std::fs::hard_link(source, &original).is_err() {
        // unrecorded-write-ok: moves the user's own original aside until its link is in place
        std::fs::rename(source, &original)?;
    }
    // unrecorded-write-ok: puts a link in place, which holds no content
    Ok(std::fs::rename(staging.join(STAGED_LINK), source)?)
}

/// Put the original of `source` back from `staging`, if it was taken away.
fn restore_original(source: &Path, staging: &Path) -> anyhow::Result<()> {
    let original = staging.join(STAGED_ORIGINAL);
    // One file under both names was never replaced: another program can hold it
    // open, and then neither this move nor the one that failed is possible.
    if original.symlink_metadata().is_err() || cfgd_core::names_the_same_path(source, &original) {
        return Ok(());
    }
    if source.is_symlink() {
        cfgd_core::reconciler::remove_deployed_entry(source)?;
    }
    // unrecorded-write-ok: puts the user's own original back
    Ok(std::fs::rename(original, source)?)
}

fn remove_copy(dest: &Path) -> std::io::Result<()> {
    match dest.symlink_metadata() {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(dest),
        Ok(_) => std::fs::remove_file(dest),
        Err(_) => Ok(()),
    }
}

/// Put back the first `swapped` files, remove every copy made up to and
/// including file `failed`, and word the refusal of `cause`. A file that cannot
/// be put back keeps its copy, and the refusal says where both are.
fn undo_adoption(
    files: &[FileAdoption],
    staged: Vec<Option<tempfile::TempDir>>,
    failed: usize,
    swapped: usize,
    cause: anyhow::Error,
) -> anyhow::Error {
    let mut held = Vec::new();
    let mut copies = Vec::new();
    let mut staged = staged.into_iter();
    for (i, file) in files.iter().enumerate().take(failed + 1) {
        if let Some(staging) = staged.next().flatten()
            && i < swapped
            && restore_original(&file.source, staging.path()).is_err()
        {
            held.push((file, staging.keep().join(STAGED_ORIGINAL)));
            continue;
        }
        if remove_copy(&file.dest).is_err() {
            copies.push(&file.dest);
        }
    }
    // Files staged after the one that failed have a copy and no swap.
    for file in files.iter().skip(failed + 1).take(staged.count()) {
        if remove_copy(&file.dest).is_err() {
            copies.push(&file.dest);
        }
    }

    let FileAdoption { source, dest, .. } = &files[failed];
    let mut message = format!(
        "Cannot move '{}' to '{}': {cause}; ",
        source.posix(),
        dest.posix()
    );
    if held.is_empty() {
        message.push_str("every file is still where it was");
    } else {
        let moves: Vec<String> = held
            .iter()
            .map(|(file, at)| {
                format!(
                    "move '{}' back to '{}', then delete the copy '{}'",
                    at.posix(),
                    file.source.posix(),
                    file.dest.posix()
                )
            })
            .collect();
        message.push_str(&moves.join("; "));
    }
    for copy in &copies {
        message.push_str(&format!("; delete the copy '{}'", copy.posix()));
    }
    crate::cli::cli_error_ctx(
        cause,
        cfgd_core::to_posix_string(source),
        "write_failed",
        message,
        serde_json::json!({
            "flag": "--file",
            "held": held
                .iter()
                .map(|(file, at)| serde_json::json!({
                    "file": cfgd_core::to_posix_string(&file.source),
                    "at": cfgd_core::to_posix_string(at),
                    "copy": cfgd_core::to_posix_string(&file.dest),
                }))
                .collect::<Vec<_>>(),
            "copies": copies
                .iter()
                .map(cfgd_core::to_posix_string)
                .collect::<Vec<_>>(),
        }),
    )
}

/// Plan and adopt in one call, answering `(basename, target)` pairs.
#[cfg(test)]
pub(in crate::cli) fn copy_files_to_dir(
    file_specs: &[String],
    repo_dir: &Path,
) -> anyhow::Result<Vec<(String, PathBuf)>> {
    let files = plan_file_adoption("test", file_specs, repo_dir)?;
    adopt_files_with(&files, &cfgd_core::create_symlink)?;
    Ok(files.into_iter().map(|f| (f.basename, f.target)).collect())
}

/// Add a path to `.gitignore` in `config_dir` if not already present.
pub(in crate::cli) fn add_to_gitignore(config_dir: &Path, path: &str) -> anyhow::Result<()> {
    let gitignore = config_dir.join(".gitignore");
    let existing = if gitignore.exists() {
        std::fs::read_to_string(&gitignore)?
    } else {
        String::new()
    };
    // Check if already listed (exact line match)
    if existing.lines().any(|line| line.trim() == path) {
        return Ok(());
    }
    let mut content = existing;
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(path);
    content.push('\n');
    cfgd_core::write_recorded(&gitignore, &content)?;
    Ok(())
}

// --- Validation helpers ---

/// One `--env KEY=VALUE` token, refused as the argument it came from.
pub(in crate::cli) fn env_flag(token: &str) -> anyhow::Result<cfgd_core::config::EnvVar> {
    cfgd_core::parse_env_var(token).map_err(|e| crate::cli::invalid_argument("--env", token, e))
}

/// One `--alias NAME=COMMAND` token, refused as the argument it came from.
pub(in crate::cli) fn alias_flag(token: &str) -> anyhow::Result<cfgd_core::config::ShellAlias> {
    cfgd_core::parse_alias(token).map_err(|e| crate::cli::invalid_argument("--alias", token, e))
}

/// One `--system KEY=VALUE` token split at its first `=`.
pub(in crate::cli) fn system_flag(token: &str) -> anyhow::Result<(&str, &str)> {
    token.split_once('=').ok_or_else(|| {
        crate::cli::invalid_argument(
            "--system",
            token,
            format!("Invalid system setting '{}' — expected key=value", token),
        )
    })
}

/// What is wrong with `name` as a resource (module or profile) name, or `None`
/// when it is safe on a filesystem: alphanumeric, hyphen, underscore and dot,
/// with no leading dot or hyphen.
pub(in crate::cli) fn resource_name_problem(name: &str, kind: &str) -> Option<String> {
    if name.is_empty() {
        Some(format!("{kind} name cannot be empty"))
    } else if name.len() > 128 {
        Some(format!("{kind} name too long (max 128 characters)"))
    } else if name.starts_with('.') || name.starts_with('-') {
        Some(format!("{kind} name cannot start with '.' or '-'"))
    } else if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        Some(format!(
            "{kind} name '{}' contains invalid characters — use only alphanumeric, hyphen, underscore, or dot",
            name
        ))
    } else {
        None
    }
}

/// Refuse a resource name [`resource_name_problem`] finds fault with, as the
/// argument `flag` it came from, spelled the way that command's `--help`
/// prints it (`<NAME>` for a required positional, `[NAME]` for an optional
/// one).
pub(in crate::cli) fn validate_resource_name(
    name: &str,
    kind: &str,
    flag: &str,
) -> anyhow::Result<()> {
    match resource_name_problem(name, kind) {
        None => Ok(()),
        Some(refusal) => Err(crate::cli::cli_error(
            name,
            "invalid_argument",
            refusal,
            serde_json::json!({ "flag": flag, "value": name, "resource": kind.to_ascii_lowercase() }),
        )),
    }
}

/// Best-effort workflow regeneration after a completed mutation: the
/// mutation already succeeded, so a regeneration failure (e.g. an unrelated
/// ambiguous profile on disk) warns instead of flipping the exit non-zero.
pub(in crate::cli) fn update_workflow_best_effort(cli: &Cli, printer: &Printer) {
    if let Err(e) = maybe_update_workflow(cli, printer) {
        printer.status_simple(
            Role::Warn,
            format!(
                "Workflow regeneration failed ({}); the on-disk workflow is stale until this is resolved and the workflow is regenerated",
                cfgd_core::output::collapse_to_subject_line(&*e)
            ),
        );
    }
}

// --- Scan helpers ---

/// Scan a profiles/ directory and return sorted profile names.
pub(in crate::cli) fn scan_profile_names(
    profiles_dir: &Path,
    printer: &Printer,
) -> anyhow::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in cfgd_core::config::scan_profiles_tolerant(profiles_dir)
        .map_err(cfgd_core::errors::CfgdError::Config)?
    {
        let found = match entry {
            cfgd_core::config::ProfileScanEntry::Found(found) => found,
            // Ambiguity fails closed only for direct operations on that
            // profile; here it gets the same warn-and-skip treatment as an
            // unparseable manifest so unrelated work can continue.
            cfgd_core::config::ProfileScanEntry::Ambiguous { name, error, .. } => {
                printer.status_simple(
                    Role::Warn,
                    format!(
                        "Skipping profile '{}': {}",
                        name,
                        cfgd_core::output::collapse_to_subject_line(&error)
                    ),
                );
                continue;
            }
        };
        // Scanned stems flow into generated-workflow grep patterns and bare
        // YAML matrix lines — an invalid on-disk name (quote, newline, …)
        // would corrupt the generated file silently, so gate it here.
        if let Some(problem) = resource_name_problem(&found.name, "profile") {
            printer.status_simple(
                Role::Warn,
                format!(
                    "Skipping profile '{}': {}",
                    found.name.escape_default(),
                    cfgd_core::output::collapse_to_subject_line(&problem)
                ),
            );
            continue;
        }
        match config::load_profile(&found.path) {
            // The scan-entry name (filename stem / bundle dir) is what
            // `find_profile_path` resolves, so it is the name consumers can
            // act on; a divergent metadata.name would later fail NotFound.
            Ok(doc) => {
                if doc.metadata.name != found.name {
                    printer.status_simple(
                        Role::Warn,
                        format!(
                            "Profile file '{}' has metadata.name '{}'; using '{}'",
                            cfgd_core::fold_home_in_text(&found.path.display_posix()),
                            doc.metadata.name,
                            found.name
                        ),
                    );
                }
                names.push(found.name);
            }
            // Surface unparseable profiles instead of silently dropping them —
            // a missing profile in generated output is otherwise invisible.
            Err(e) => printer.status_simple(
                Role::Warn,
                format!(
                    "Skipping profile '{}': {}",
                    cfgd_core::fold_home_in_text(&found.path.display_posix()),
                    cfgd_core::output::collapse_to_subject_line(&e)
                ),
            ),
        }
    }
    names.sort();
    Ok(names)
}

/// Scan a modules/ directory and return sorted module names.
pub(in crate::cli) fn scan_module_names(
    modules_dir: &Path,
    printer: &Printer,
) -> anyhow::Result<Vec<String>> {
    let mut names = Vec::new();
    if modules_dir.exists() {
        let unreadable = |e: std::io::Error| {
            cfgd_core::errors::CfgdError::from(cfgd_core::errors::ConfigError::Invalid {
                // absolute-path-ok: a human-facing error names the directory as the filesystem does
                message: format!("failed to read {}: {e}", modules_dir.posix()),
            })
        };
        for entry in std::fs::read_dir(modules_dir).map_err(unreadable)? {
            let entry = entry.map_err(unreadable)?;
            let path = entry.path();
            if path.is_dir()
                && path.join("module.yaml").exists()
                && let Some(n) = entry.file_name().to_str()
            {
                // Same gate as scan_profile_names: raw stems end up inside
                // generated-workflow grep patterns and YAML matrix lines.
                if let Some(problem) = resource_name_problem(n, "module") {
                    printer.status_simple(
                        Role::Warn,
                        format!(
                            "Skipping module '{}': {}",
                            n.escape_default(),
                            cfgd_core::output::collapse_to_subject_line(&problem)
                        ),
                    );
                    continue;
                }
                names.push(n.to_string());
            }
        }
        names.sort();
    }
    Ok(names)
}

// --- Registry / state / editor helpers ---

pub(in crate::cli) fn module_state_map(
    state: &cfgd_core::state::StateStore,
) -> std::collections::HashMap<String, cfgd_core::state::ModuleStateRecord> {
    state
        .module_states()
        .unwrap_or_default()
        .into_iter()
        .map(|s| (s.module_name.clone(), s))
        .collect()
}

pub(in crate::cli) fn open_in_editor(path: &Path, printer: &Printer) -> anyhow::Result<()> {
    let editor = std::env::var("EDITOR")
        .or_else(|_| std::env::var("VISUAL"))
        .unwrap_or_else(|_| "vi".to_string());

    let status = cfgd_core::command_status(
        std::process::Command::new(&editor)
            .arg(path)
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit()),
    )
    .map_err(|e| {
        crate::cli::cli_error(
            &editor,
            "edit_failed",
            format!("Failed to open editor '{}': {}", editor, e),
            serde_json::json!({ "path": cfgd_core::to_posix_string(path) }),
        )
    })?;

    if !status.success() {
        printer.status_simple(
            Role::Warn,
            format!("Editor '{}' exited with non-zero status", editor),
        );
    }
    Ok(())
}

pub(in crate::cli) fn config_dir(cli: &Cli) -> PathBuf {
    cli.config
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

pub(in crate::cli) fn profiles_dir(cli: &Cli) -> PathBuf {
    config_dir(cli).join("profiles")
}

/// The module cache directory honoring the `--cache-dir`/`CFGD_CACHE_DIR` override.
pub(in crate::cli) fn module_cache_dir(cli: &Cli) -> anyhow::Result<PathBuf> {
    module_cache_dir_for(cli.cache_dir.as_deref(), cli.scope())
}

/// Lower form for call sites that have the cache override but not the full `Cli`
/// (e.g. `cfgd init`, which threads the override through `InitArgs`).
pub(in crate::cli) fn module_cache_dir_for(
    cache_over: Option<&Path>,
    scope: cfgd_core::Scope,
) -> anyhow::Result<PathBuf> {
    Ok(cfgd_core::module_cache_root(cache_over, scope)?)
}

/// The module and source caches, which cfgd deploys from beside the config
/// directory.
pub(in crate::cli) fn caches_deployed_from(cli: &Cli) -> Vec<PathBuf> {
    // home-optional-ok: a cache with no location holds nothing to protect
    let caches = [module_cache_dir(cli).ok(), source_cache_dir(cli).ok()];
    caches.into_iter().flatten().collect()
}

/// What a restore or a removal must leave alone. The declared sources are those of
/// the config on disk; when it cannot be read, everything in the config directory
/// counts as one.
pub(in crate::cli) fn deploy_sources(run: &RunContext<'_>) -> DeploySources {
    let cli = run.cli();
    let config = config_dir(cli);
    let declared = declared_sources(run).unwrap_or_else(|_| vec![config.clone()]);
    DeploySources::of(
        &config,
        Some(&cli.config),
        &caches_deployed_from(cli),
        declared,
    )
}

/// Record what each file an earlier version deployed is held to, from the layer
/// it is recorded for: nothing for the local config, and the list in the cached
/// checkout for a source. A removal or rollback calls this first, because it leaves
/// a file of unknown origin below a link in place. A file of a source the config no
/// longer names stays unknown.
pub(in crate::cli) fn record_unknown_origins(
    run: &RunContext<'_>,
    state: &StateStore,
) -> anyhow::Result<()> {
    let files = state.files_without_limits()?;
    if files.is_empty() {
        return Ok(());
    }
    // The command reports a config that does not load where it needs one.
    let sources = subscribed_module_roots(run).unwrap_or_default();
    let limits: std::collections::HashMap<&str, _> = sources
        .iter()
        .map(|s| {
            let limits = composition::delivery_limits(&s.source_name, &s.constraints);
            (s.source_name.as_str(), limits)
        })
        .collect();
    let known: Vec<_> = files
        .into_iter()
        .filter_map(|(path, owner)| match limits.get(owner.as_str()) {
            _ if owner == config::LOCAL_LAYER => Some((path, None)),
            Some(limits) => Some((path, Some(limits))),
            None => None,
        })
        .collect();
    Ok(state.fill_in_delivery_limits(&known)?)
}

/// Every file and directory that the profile, with its sources, names as the
/// source of a file or a secret.
fn declared_sources(run: &RunContext<'_>) -> anyhow::Result<Vec<PathBuf>> {
    let quiet = run
        .printer()
        .at_verbosity(cfgd_core::output::Verbosity::Quiet);
    // The caller may have just saved the config it was started with.
    let ctx = RunContext::new(run.cli(), &quiet, run.startup());
    let (cfg, _, local) = ctx.config_and_profile()?;
    let mut cfg = cfg.clone();
    // Never composed, and only its removal gets as far as asking.
    cfg.spec.sources.retain(|s| s.name != config::LOCAL_LAYER);
    let mode = composition::ConstraintMode::Report;
    let merged = compose_from_cache(&ctx, &cfg, local, mode)?.resolved.merged;
    let files = merged.files.managed.iter().map(|file| &file.source);
    let secrets = merged.secrets.iter().map(|secret| &secret.source);
    Ok(files
        .chain(secrets)
        .filter_map(|source| cfgd_core::resolve_managed_file_source(source, ctx.config_dir()))
        .collect())
}

/// The ONE state directory a run uses — `state.db`, the apply mutex
/// (`apply.lock`), and everything else state-rooted resolve HERE.
///
/// The apply mutex serializes the only operation that mutates live system
/// state, so it co-locates with the `state.db` it guards — the same dir the
/// daemon reconcile loop locks — and every acquirer must resolve it identically
/// (`--state-dir` flag > `CFGD_STATE_DIR` env > `XDG_STATE_HOME` > platform
/// default, per the run's `--scope`) regardless of how the process was
/// launched, or the lock fails to mutually-exclude and concurrent applies
/// corrupt state. `open_state_store` resolves through the same call for the
/// same reason: a `--scope system` run that locked the system dir while
/// opening the user store would judge ownership against one store and sweep
/// another.
pub(crate) fn run_state_dir(
    state_over: Option<&Path>,
    scope: cfgd_core::Scope,
) -> anyhow::Result<PathBuf> {
    // The typed error stays in the chain, so the refusal's kind and exit code
    // are its own. A restated message would carry only its text.
    cfgd_core::resolve_state_dir(state_over, scope).map_err(|e| {
        let message = format!("cannot determine state directory: {e}");
        anyhow::Error::from(e).context(message)
    })
}

/// The `state.db` path under the run's state directory, or `None` when no
/// state directory resolves. Naming it creates nothing.
pub(crate) fn run_state_db(state_over: Option<&Path>, scope: cfgd_core::Scope) -> Option<PathBuf> {
    run_state_dir(state_over, scope)
        .ok()
        .map(|dir| dir.join(cfgd_core::state::STATE_DB_FILENAME))
}

/// `path` with a leading `~` expanded, or as written when no home directory
/// resolves: config discovery reports the unset home for the path the user
/// wrote (`ConfigError::HomeUnresolved`).
fn keep_tilde_without_home(path: &Path) -> PathBuf {
    // home-optional-ok: config discovery refuses the kept `~` with ConfigError::HomeUnresolved
    // home-refusal-ok: config discovery refuses the kept `~` before the verb loads or plans
    // anything
    cfgd_core::expand_tilde(path, "config document").unwrap_or_else(|_| path.to_path_buf())
}

/// The absolute path of the config document an invocation names, from the
/// `--config` value clap parsed (`CFGD_CONFIG` included), whether that value
/// was supplied, the `--config-dir` override and the scope.
///
/// The startup path and the alias pass both settle the path through here, so
/// the aliases a run expands come from the document every later reader reads.
pub fn settle_config_path(
    config: PathBuf,
    config_is_explicit: bool,
    config_dir: Option<&Path>,
    scope: cfgd_core::Scope,
) -> PathBuf {
    // The alias pass reads the raw `--config-dir` off clap, so the `~` is
    // expanded here, where both callers meet. With no home it stays, for the
    // loader to refuse as an unset home.
    let config_dir = config_dir.map(keep_tilde_without_home);
    let config_dir = config_dir.as_deref();
    // Under `--scope system` only the bare default moves to the system config
    // root, before the `--config-dir` fold, so an explicit `--config` or
    // `--config-dir` (or their env twins) still wins.
    let config = if scope.is_system() && !config_is_explicit && config_dir.is_none() {
        cfgd_core::config::config_document_in(&cfgd_core::default_config_dir_spelling(
            cfgd_core::Scope::System,
        ))
    } else {
        config
    };
    let config = effective_config_file(&config, config_is_explicit, config_dir);
    // No shell expands a `~` read from an environment file or a quoted
    // argument, so cfgd expands it itself, before the directory inference
    // below looks at the path.
    let config = keep_tilde_without_home(&config);
    // A directory names the document inside it. Inferred once, here, so every
    // consumer (theme load, profiles-dir derivation, dispatch) agrees on the
    // file, where `load_config` inferring alone would leave `config_dir()`
    // deriving `profiles/` from the wrong parent.
    let config = cfgd_core::config::resolve_config_path(&config);
    // A `~` still leading here found no home directory. Joined to the working
    // directory it would name a file nobody meant, and the loader reports the
    // unset home only for the path as written.
    if config.starts_with("~") {
        return config;
    }
    // A relative path would otherwise reach every derivation of the config
    // directory verbatim, and a script hook resolves against that directory
    // while its process runs in the home directory.
    cfgd_core::absolutize_path(&config)
}

/// Resolve the effective config-file path honoring `--config` > `--config-dir` > default.
/// `config_is_explicit` is true when the user supplied `--config`/`CFGD_CONFIG`
/// (not the clap default). When the config arg is the default and a `config_dir`
/// override is present, the config file is the document that directory holds
/// ([`cfgd_core::config::config_document_in`]).
pub fn effective_config_file(
    config_value: &Path,
    config_is_explicit: bool,
    config_dir: Option<&Path>,
) -> PathBuf {
    match (config_is_explicit, config_dir) {
        (false, Some(dir)) => cfgd_core::config::config_document_in(dir),
        _ => config_value.to_path_buf(),
    }
}

/// Build the no-config error so every command's missing-config path exits with
/// the same code (3) and names the path, matching plan/status/apply. Wraps the
/// typed `ConfigError::NotFound` with `CliErrorMeta` via `cli_error_ctx` so the
/// central sink renders one consistent payload while `main.rs` still downcasts
/// the inner `CfgdError` onto `ExitCode::NoConfig`. The returned error must be
/// propagated (`return Err(no_config_error(printer, path))`); it emits nothing.
///
/// A path still leading with `~` is missing because no home directory resolved,
/// so it is the loader's own `ConfigError::HomeUnresolved`, as every verb
/// reading through the run reports it.
pub(in crate::cli) fn no_config_error(_printer: &Printer, config_path: &Path) -> anyhow::Error {
    if config_path.starts_with("~") {
        return cfgd_core::errors::CfgdError::Config(
            cfgd_core::errors::ConfigError::HomeUnresolved {
                path: config_path.to_path_buf(),
            },
        )
        .into();
    }
    crate::cli::cli_error_ctx(
        cfgd_core::errors::CfgdError::Config(cfgd_core::errors::ConfigError::NotFound {
            path: config_path.to_path_buf(),
        })
        .into(),
        cfgd_core::to_posix_string(config_path),
        "no_config",
        format!("config file not found: {}", config_path.display_posix()),
        serde_json::json!({ "path": cfgd_core::to_posix_string(config_path) }),
    )
}

/// Resolve profile name from explicit name or default to active profile.
pub(in crate::cli) fn resolve_profile_name(
    run: &RunContext<'_>,
    name: Option<&str>,
) -> anyhow::Result<String> {
    let cli = run.cli();
    let printer = run.printer();
    if let Some(n) = name {
        return Ok(n.to_string());
    }
    // Default to active profile
    let config_path = &cli.config;
    if !config_path.exists() {
        return Err(no_config_error(printer, config_path));
    }
    run.config()?;
    Ok(run.selection()?.required()?.to_string())
}

pub(in crate::cli) fn default_device_id() -> String {
    cfgd_core::hostname_string()
}

/// Write `value` at the dot-separated `path` under `root`, where `at` is how a
/// refusal names `root` itself.
///
/// Every section on the way (and `root`) takes the rule
/// [`section_mapping_mut`](super::config_cmd::section_mapping_mut) applies:
/// absent or bare is an empty mapping, and any other shape is refused naming
/// what it holds, so the write either lands or says why it could not.
pub(in crate::cli) fn set_nested_yaml_value(
    root: &mut serde_yaml::Value,
    path: &str,
    value: &serde_yaml::Value,
    config_path: &Path,
    at: &str,
) -> anyhow::Result<()> {
    use super::config_cmd::{
        SHAPE_MAPPING, blocking_shape, section_mapping_mut, section_shape_refusal,
    };
    let (parents, leaf) = match path.rsplit_once('.') {
        Some((parents, leaf)) => (Some(parents), leaf),
        None => (None, path),
    };
    let mut here = at.to_string();
    let found = blocking_shape(root);
    let mut current = section_mapping_mut(root)
        .ok_or_else(|| section_shape_refusal(config_path, &here, found, SHAPE_MAPPING))?;
    for part in parents.into_iter().flat_map(|p| p.split('.')) {
        here = format!("{here}.{part}");
        let slot = current
            .entry(serde_yaml::Value::String(part.to_string()))
            .or_insert(serde_yaml::Value::Null);
        let found = blocking_shape(slot);
        current = section_mapping_mut(slot)
            .ok_or_else(|| section_shape_refusal(config_path, &here, found, SHAPE_MAPPING))?;
    }
    current.insert(serde_yaml::Value::String(leaf.to_string()), value.clone());
    Ok(())
}

// --- Plan integration with sources ---

/// Effective desired state every command resolves through.
///
/// `resolved` is the effective profile (local ⊕ sources), `modules` are resolved
/// against both the local module cache and source-delivered module roots, and
/// the two source maps carry per-source env (for template sandboxing) and commit
/// hashes (for apply provenance). Built by [`resolve_desired_state`].
pub(in crate::cli) struct DesiredState {
    pub resolved: ResolvedProfile,
    pub modules: Vec<cfgd_core::modules::ResolvedModule>,
    /// The config-aware provider registry that maps module packages onto
    /// managers — the ONE registry a composing run needs, handed back rather
    /// than rebuilt by the caller. Reached through [`Self::take_registry`],
    /// which builds it if the resolution did not already need it, so a command
    /// that never asks (`decide` classifies sources and reads no manager) pays
    /// nothing. `set_system_config_dir` is the caller's to apply: the read paths
    /// that never set it must keep not setting it.
    registry: std::cell::OnceCell<ProviderRegistry>,
    /// The `spec.sources[]` subscriptions the config declares
    /// ([`cfgd_core::reconciler::ComposedSource::from_declared`]), in
    /// declaration order; present whether or not this machine has synced. Read
    /// off the declaration rather than off the composed layers, which compose
    /// from the source CACHE alone — derived from the layers, the row vanished
    /// on a machine that had not synced yet and silently answered "has this
    /// machine run `cfgd sync`" instead of what the config subscribes to.
    pub sources: Vec<cfgd_core::reconciler::ComposedSource>,
    pub source_commits: std::collections::HashMap<String, String>,
    /// Source security-constraint violations surfaced when the caller composed in
    /// [`cfgd_core::composition::ConstraintMode::Report`] (read paths). Empty for `Enforce` callers
    /// (apply/plan), which abort on the first violation instead.
    pub constraint_violations: Vec<cfgd_core::composition::ConstraintViolation>,
}

impl DesiredState {
    /// Whether the resolution itself already built the registry.
    #[cfg(test)]
    pub(in crate::cli) fn registry_built(&self) -> bool {
        self.registry.get().is_some()
    }

    /// Take the run's config-aware registry, building it on first ask.
    ///
    /// `cfg` is a parameter rather than a field because the registry's other
    /// input is `self.resolved.merged.packages` — a sibling field, which no
    /// `OnceCell` initializer stored beside it could borrow. Owned, because
    /// every caller mutates what it gets (`set_system_config_dir`) or hands it
    /// to a `Reconciler` that wants it by value.
    pub(in crate::cli) fn take_registry(&mut self, cfg: &config::CfgdConfig) -> ProviderRegistry {
        self.registry.take().unwrap_or_else(|| {
            build_registry_with_config_and_packages(Some(cfg), Some(&self.resolved.merged.packages))
        })
    }
}

/// Compose the local profile with configured sources into an effective profile.
///
/// `refresh = true` fetches each source over the network (write paths:
/// `apply`/`plan`); `refresh = false` loads sources from their on-disk cache and
/// never touches the network (read paths). Delegates the actual merge to the
/// single composition code path in [`SourceManager::compose`], then displays and
/// persists any conflicts.
pub(in crate::cli) fn compose_with_sources(
    ctx: &RunContext<'_>,
    cfg: &config::CfgdConfig,
    local_resolved: &ResolvedProfile,
    printer: &Printer,
    refresh: bool,
    mode: composition::ConstraintMode,
) -> anyhow::Result<composition::CompositionResult> {
    let result = compose_undisclosed(ctx, cfg, local_resolved, printer, refresh, mode)?;
    disclose_permitted_scripts(ctx, cfg, &result, &[], true, &[], printer);
    Ok(result)
}

/// [`compose_with_sources`] without the `allowScripts` notice, for a caller that
/// knows which modules the run is limited to, or prints the notice on another
/// printer. It owes the run a [`disclose_permitted_scripts`].
pub(in crate::cli) fn compose_undisclosed(
    ctx: &RunContext<'_>,
    cfg: &config::CfgdConfig,
    local_resolved: &ResolvedProfile,
    printer: &Printer,
    refresh: bool,
    mode: composition::ConstraintMode,
) -> anyhow::Result<composition::CompositionResult> {
    compose_for_run(ctx, cfg, local_resolved, printer, refresh, mode, false)
}

/// [`compose_undisclosed`] for a run that may leave the composed profile out
/// (`apply --module` without `--with-profile`). What a source's profile delivers
/// cannot stop such a run; the modules it does take are judged as they resolve.
fn compose_for_run(
    ctx: &RunContext<'_>,
    cfg: &config::CfgdConfig,
    local_resolved: &ResolvedProfile,
    printer: &Printer,
    refresh: bool,
    mode: composition::ConstraintMode,
    leaves_profile_out: bool,
) -> anyhow::Result<composition::CompositionResult> {
    let mode = if leaves_profile_out {
        composition::ConstraintMode::Report
    } else {
        mode
    };
    let cli = ctx.cli();
    if cfg.spec.sources.is_empty() {
        // No sources, return local profile as-is
        return Ok(composition::CompositionResult {
            resolved: local_resolved.clone(),
            conflicts: Vec::new(),
            source_commits: std::collections::HashMap::new(),
            source_module_roots: Vec::new(),
            constraint_violations: Vec::new(),
        });
    }

    let cache_dir = source_cache_dir(cli)?;
    let mut mgr = SourceManager::new(&cache_dir);
    mgr.set_allow_unsigned(cfg.spec.security_effective().allow_unsigned);
    mgr.set_config_dir(ctx.config_dir());
    mgr.set_announce_cache_skips(ctx.announce_cache_skips());
    if refresh {
        mgr.load_sources(&cfg.spec.sources, printer)?;
    } else {
        // Read paths stay offline: load from cache, warn+skip never-synced sources.
        mgr.load_sources_cached(&cfg.spec.sources, printer)?;
    }

    let mut result = mgr.compose(&cfg.spec.sources, local_resolved, mode)?;
    ctx.hold_loaded_commits(mgr.loaded_commits(&cfg.spec.sources));
    if leaves_profile_out {
        result.constraint_violations.clear();
    } else if mode == composition::ConstraintMode::Report {
        result = judged(ctx, result);
    }
    display_and_persist_conflicts(ctx, &result, printer);

    // Report mode accumulates violations instead of aborting; without this the
    // only surface that ever showed them was a compliance snapshot, so an
    // operator running `diff` saw a source's contribution rendered with no sign
    // that it breaks the source's own constraints.
    for violation in &result.constraint_violations {
        printer
            .status(
                Role::Warn,
                constraint_violation_title(&violation.source_name),
            )
            .detail(&violation.detail);
    }

    Ok(result)
}

/// Every surface through which `source` would run code: the ones its profile
/// `layers` and policy tiers declare, then the ones in the `modules` it delivers.
pub(in crate::cli) fn source_script_surfaces(
    source: &str,
    layers: &[config::ProfileLayer],
    modules: &[modules::LoadedModule],
) -> Vec<String> {
    let mut surfaces: Vec<String> = layers
        .iter()
        .filter(|layer| layer.source == source)
        .flat_map(|layer| composition::script_surfaces(&layer.spec))
        .collect();
    for module in modules
        .iter()
        .filter(|module| module.origin.as_deref() == Some(source))
    {
        surfaces.extend(
            modules::module_script_surfaces(module)
                .into_iter()
                .map(|surface| format!("{surface} in module '{}'", module.name)),
        );
    }
    surfaces
}

/// Warn, once per source, that code the source delivers will run because the
/// subscription's `allowScripts: true` overrides its `constraints.noScripts`,
/// naming every script in its profile layers and in the modules the run reaches.
/// Naming them matters because some do not look like lifecycle scripts from the
/// outside: a backup hook runs on the daemon's timer, and a patch filter runs on
/// read-only commands too.
///
/// `module_filter` and `with_profile` limit the run the way
/// [`resolve_desired_from_composition`] does: an isolated `--module` run has no
/// profile layers and only the modules it names, plus `backups`, the units it
/// takes from the profile it leaves out.
///
/// A `Warn` status, because a note renders only at `-v`, which is not a place to
/// put the one line telling an operator that third-party code is about to run on
/// their machine. Non-fatal: the opt-in already permitted it.
pub(in crate::cli) fn disclose_permitted_scripts(
    ctx: &RunContext<'_>,
    cfg: &config::CfgdConfig,
    composed: &composition::CompositionResult,
    module_filter: &[String],
    with_profile: bool,
    backups: &[config::BackupSpec],
    printer: &Printer,
) {
    let roots = &composed.source_module_roots;
    let overridden: Vec<&str> = cfg
        .spec
        .sources
        .iter()
        .map(|spec| spec.name.as_str())
        .filter(|name| {
            roots.iter().any(|root| {
                root.source_name == *name && root.scripts_permitted && root.constraints.no_scripts
            })
        })
        .collect();
    if overridden.is_empty() {
        return;
    }
    let isolated = !module_filter.is_empty() && !with_profile;
    let (layers, profile_modules) = if isolated {
        (&[][..], &[][..])
    } else {
        let resolved = &composed.resolved;
        (&resolved.layers[..], &resolved.merged.modules[..])
    };
    let modules = applicable_modules(ctx, roots, profile_modules.iter().chain(module_filter));
    for source in overridden {
        let mut surfaces = composition::script_surfaces(&config::ProfileSpec {
            backups: backups
                .iter()
                .filter(|spec| cfgd_core::backup::runs_with_apply(spec))
                .filter(|spec| {
                    spec.limits
                        .as_ref()
                        .is_some_and(|limits| limits.source_name == source)
                })
                .cloned()
                .collect(),
            ..Default::default()
        });
        surfaces.extend(source_script_surfaces(source, layers, &modules));
        // A source that ships no script surface has nothing to disclose;
        // announcing that its scripts "will run" would name a risk the
        // subscriber does not actually carry.
        if surfaces.is_empty() {
            continue;
        }
        printer
            .status(
                Role::Warn,
                format!("Source '{source}' scripts will run because `allowScripts` is set"),
            )
            .detail(format!(
                "constraints.noScripts is overridden by your subscription; it carries {}",
                surfaces.join(", ")
            ));
    }
}

/// Reword `conflict.details`'s persisted `" <- "` arrow to `" from "` for
/// terminal display. `conflict.details` is `composition::record`'s
/// persisted string and keeps its own `<-` shape in storage (see that
/// module's doc comment); this is the ONE display-side reword, shared by
/// `display_and_persist_conflicts` below and `source::helpers::format_conflict_preview_lines`,
/// so a raw ASCII arrow reaches the terminal from neither surface.
pub(in crate::cli) fn reword_conflict_arrow_for_display(details: &str) -> String {
    details.replace(" <- ", " from ")
}

/// Render composition conflicts under a section and record them in the state
/// store for `status`/history ([`RunContext::record_source_conflicts`]).
fn display_and_persist_conflicts(
    ctx: &RunContext<'_>,
    result: &composition::CompositionResult,
    printer: &Printer,
) {
    if result.conflicts.is_empty() {
        return;
    }
    let guard = printer.section("Source Conflicts");
    for conflict in &result.conflicts {
        let role = match conflict.resolution_type {
            composition::ResolutionType::Locked => Role::Warn,
            composition::ResolutionType::Required
            | composition::ResolutionType::Rejected
            | composition::ResolutionType::Override => Role::Info,
            // A default resolution settled itself; nothing to tell the operator.
            composition::ResolutionType::Default => continue,
        };
        guard.status_simple(role, reword_conflict_arrow_for_display(&conflict.details));
    }
    drop(guard);

    ctx.record_source_conflicts(&result.conflicts);
}

/// The single desired-state resolver every command flows through.
///
/// Composes the local profile with configured sources (network fetch when
/// `refresh = true`, cache-only otherwise), then resolves the effective
/// module set against both the local module cache and the source-delivered
/// module roots. With no sources configured this collapses to resolving the
/// local profile's own modules with empty source maps — identical to the old
/// per-command path, so the no-sources case is a pure regression.
///
/// `module_filter` scopes module resolution to the named modules
/// (apply/plan `--module`, repeatable); empty resolves the whole effective
/// profile. A non-empty `module_filter` with `with_profile = false`
/// ISOLATES: the returned `resolved` is replaced outright by a zeroed
/// profile carrying only those module names, so every profile-owned
/// contribution is zeroed, not just packages/files. Under
/// [`composition::ConstraintMode::Enforce`] it then carries the backups
/// [`active_profile_backups`] composes, which the apply takes before it writes.
/// `with_profile = true` instead UNIONS the named modules into the full composed
/// profile's own module list, so an out-of-profile module can be added without
/// dropping anything the profile already declares.
///
/// Errors from `compose` (constraint violations, malformed cached manifest,
/// failed signature) propagate so an invalid source config fails every command
/// consistently — a command that reports state must not silently report empty
/// when the desired state is broken. Module-resolution errors (including a
/// genuinely unknown `--module` name, or a source's `ScriptsNotAllowed`
/// constraint) propagate the same way — atomically over the whole requested
/// list, never swallowed to an empty result.
#[allow(clippy::too_many_arguments)]
pub(in crate::cli) fn resolve_desired_state(
    ctx: &RunContext<'_>,
    cfg: &config::CfgdConfig,
    local_resolved: &ResolvedProfile,
    module_filter: &[String],
    with_profile: bool,
    printer: &Printer,
    refresh: bool,
    mode: composition::ConstraintMode,
    confirm: &modules::FloorConfirm<'_>,
) -> anyhow::Result<DesiredState> {
    // An apply (or its preview) of named modules alone: it writes files like any
    // other, so it takes the backups the profile it leaves out declares.
    let leaves_profile_out =
        mode == composition::ConstraintMode::Enforce && !module_filter.is_empty() && !with_profile;
    let composition = compose_for_run(
        ctx,
        cfg,
        local_resolved,
        printer,
        refresh,
        mode,
        leaves_profile_out,
    )?;
    let left_out = match leaves_profile_out {
        true => active_profile_backups(ctx),
        false => None,
    };
    let backups = left_out
        .as_ref()
        .map(|composed| &composed.resolved.merged.backups);
    disclose_permitted_scripts(
        ctx,
        cfg,
        &composition,
        module_filter,
        with_profile,
        backups.map_or(&[], Vec::as_slice),
        printer,
    );
    let mut desired = resolve_desired_from_composition(
        ctx,
        cfg,
        composition,
        module_filter,
        with_profile,
        printer,
        confirm,
    )?;
    if leaves_profile_out {
        let left_out = left_out_of(ctx, left_out, module_filter);
        desired.resolved.take_backups_of(left_out);
    }
    Ok(desired)
}

/// What says that a run of named modules goes on without the active profile, because
/// `unread` (that profile, or the config that names it) did not load: it takes none of
/// its backups and leaves its variables in the env files alone.
pub(in crate::cli) fn unread_profile_notice(
    unread: &str,
    error: &impl std::fmt::Display,
) -> String {
    format!(
        "{unread} could not be read ({}). No backup runs before this run, and the \
         profile's variables stay in the env files as they are",
        cfgd_core::output::collapse_to_subject_line(error)
    )
}

/// The name of every source `cfg` subscribes to: what a profile read without them
/// is missing.
pub(in crate::cli) fn declared_source_names(cfg: &config::CfgdConfig) -> Vec<String> {
    cfg.spec.sources.iter().map(|s| s.name.clone()).collect()
}

/// The active profile composed for its `spec.backups[]`, which a run that names
/// its modules and leaves the profile out still takes before it writes. `None`
/// when no profile is selected, and when the selected one or the config that selects
/// it does not load, which the run says and goes on from.
///
/// Composed as `cfgd backup run` composes it, from the cached checkouts, so no
/// hook a source may not run is among them. Where a source is refused, the
/// backups are the local profile's own, as the daemon takes them, and the run
/// goes on.
pub(in crate::cli) fn active_profile_backups(
    run: &RunContext<'_>,
) -> Option<composition::CompositionResult> {
    let config = &run.cli().config;
    let name = match run.selection() {
        Ok(selection) => selection.name.as_ref()?,
        Err(e) => {
            // With no config document there is no profile to go without.
            if config.exists() {
                run.printer()
                    .alert(unread_profile_notice(&config.posix().to_string(), &e));
            }
            return None;
        }
    };
    let (cfg, _, local) = match run.config_and_profile() {
        Ok(loaded) => loaded,
        Err(e) => {
            run.printer()
                .alert(unread_profile_notice(&format!("Profile '{name}'"), &e));
            return None;
        }
    };
    let alone = || {
        let mut resolved = local.clone();
        resolved.merged.skipped_sources = declared_source_names(cfg);
        without_sources(resolved)
    };
    if cfg.spec.sources.is_empty() {
        return Some(alone());
    }
    let compose = |mode| compose_from_cache(run, cfg, local, mode);
    let refused = match compose(composition::ConstraintMode::Enforce) {
        Ok(composed) => match source_judge(run).refuse((&composed).into()) {
            Ok(()) => return Some(composed),
            Err(e) => anyhow::Error::from(e),
        },
        Err(e) => e,
    };
    // A refused source that delivers no backup takes none away.
    let loses_one = compose(composition::ConstraintMode::Report).map_or(true, |composed| {
        pending_backups(&composed.resolved.merged)
            .iter()
            .any(|spec| spec.limits.is_some())
    });
    if loses_one {
        run.printer().alert(format!(
            "Only the backups the profile itself declares run before this run: {}",
            cfgd_core::output::collapse_to_subject_line(&refused)
        ));
    }
    Some(alone())
}

/// `resolved` as composing it with no source leaves it.
fn without_sources(resolved: ResolvedProfile) -> composition::CompositionResult {
    composition::CompositionResult {
        resolved,
        conflicts: Vec::new(),
        source_commits: std::collections::HashMap::new(),
        source_module_roots: Vec::new(),
        constraint_violations: Vec::new(),
    }
}

/// `composed`, the active profile, as a run of the modules `named` holds it: with
/// the modules it lists and the ones applied by name beside it
/// ([`cfgd_core::reconciler::left_out_of_run`]). Where no profile is selected the
/// profile is an empty one, and where the selected one did not load it is one that was
/// not read ([`cfgd_core::reconciler::left_out_unread`]).
pub(in crate::cli) fn left_out_of(
    run: &RunContext<'_>,
    composed: Option<composition::CompositionResult>,
    named: &[String],
) -> config::LeftOut {
    let Some(composed) = composed.or_else(|| no_profile_selected(run)) else {
        return cfgd_core::reconciler::left_out_unread(&run.active_profile_name());
    };
    let cli = run.cli();
    // home-optional-ok: without a cache only the locked modules go unread
    let cache_base = module_cache_dir(cli).ok();
    cfgd_core::reconciler::left_out_of_run(
        composed.resolved,
        named,
        run.config_dir(),
        cache_base.as_deref(),
        &composed.source_module_roots,
        run_state_db(cli.state_dir.as_deref(), cli.scope()).as_deref(),
    )
}

/// An empty profile and the modules the cached sources offer, for a machine that
/// selects no profile or has no config document. `None` when a profile is selected
/// and when the document does not load, which leaves the question open.
fn no_profile_selected(run: &RunContext<'_>) -> Option<composition::CompositionResult> {
    let mut empty = empty_resolved_profile(&[], config::UNKNOWN_PROFILE);
    let cfg = match (run.selection(), run.config_unannounced()) {
        (Ok(selection), Ok(cfg)) if selection.name.is_none() => cfg,
        (Err(_), Err(_)) if !run.cli().config.exists() => return Some(without_sources(empty)),
        _ => return None,
    };
    if cfg.spec.sources.is_empty() {
        return Some(without_sources(empty));
    }
    let mode = composition::ConstraintMode::Report;
    // A source delivers its profile's entries to a selected profile alone, so only
    // the modules it offers are taken.
    let roots = match compose_from_cache(run, cfg, &empty, mode) {
        Ok(composed) => {
            empty.merged.skipped_sources = composed.resolved.merged.skipped_sources;
            composed.source_module_roots
        }
        Err(_) => {
            empty.merged.skipped_sources = declared_source_names(cfg);
            Vec::new()
        }
    };
    Some(composition::CompositionResult {
        source_module_roots: roots,
        ..without_sources(empty)
    })
}

/// An empty profile naming `module`, for a command that reads that module alone
/// and compares its files with what the rest of the active config does to them.
/// It says nothing of a profile that does not load.
pub(in crate::cli) fn profile_for_module(run: &RunContext<'_>, module: &str) -> ResolvedProfile {
    let mut resolved = empty_resolved_profile(&[module.to_string()], &run.active_profile_name());
    let selected = run
        .selection()
        .is_ok_and(|selection| selection.name.is_some());
    let loaded = selected.then(|| run.config_and_profile().ok()).flatten();
    let composed = loaded.and_then(|(cfg, _, local)| {
        compose_from_cache(run, cfg, local, composition::ConstraintMode::Report).ok()
    });
    resolved.take_backups_of(left_out_of(run, composed, &[module.to_string()]));
    resolved
}

/// The row title of a source that delivers what its own constraints forbid.
pub(in crate::cli) fn constraint_violation_title(source: &str) -> String {
    format!("Source '{source}' violates its constraints")
}

/// Compose the local profile with the sources' cached checkouts, saying nothing
/// and recording nothing, for a command that reports sources in rows of its own
/// or has composed them once already. Everything else composes through
/// [`compose_with_sources`].
pub(in crate::cli) fn compose_from_cache(
    ctx: &RunContext<'_>,
    cfg: &config::CfgdConfig,
    local_resolved: &ResolvedProfile,
    mode: composition::ConstraintMode,
) -> anyhow::Result<composition::CompositionResult> {
    let quiet = ctx
        .printer()
        .at_verbosity(cfgd_core::output::Verbosity::Quiet);
    let mut mgr = SourceManager::new(&source_cache_dir(ctx.cli())?);
    mgr.set_allow_unsigned(cfg.spec.security_effective().allow_unsigned);
    mgr.set_config_dir(ctx.config_dir());
    mgr.set_announce_cache_skips(false);
    mgr.load_sources_cached(&cfg.spec.sources, &quiet)?;
    Ok(mgr.compose(&cfg.spec.sources, local_resolved, mode)?)
}

/// The module roots of every source the config subscribes to, read from their
/// cached checkouts. Empty when the config names no source or does not load.
pub(in crate::cli) fn subscribed_module_roots(
    run: &RunContext<'_>,
) -> anyhow::Result<Vec<modules::SourceModuleRoot>> {
    match run.config() {
        Ok(cfg) if !cfg.spec.sources.is_empty() => {
            let local = empty_resolved_profile(&[], config::UNKNOWN_PROFILE);
            let mode = composition::ConstraintMode::Report;
            Ok(compose_from_cache(run, cfg, &local, mode)?.source_module_roots)
        }
        _ => Ok(Vec::new()),
    }
}

/// What judges the sources of this run. It reads the recorded links from the
/// `state.db` on disk and creates none.
pub(in crate::cli) fn source_judge<'r>(
    run: &'r RunContext<'_>,
) -> cfgd_core::source_judge::SourceJudge<'r> {
    let cli = run.cli();
    let default_strategy = run.file_strategy();
    cfgd_core::source_judge::SourceJudge {
        config_dir: run.config_dir(),
        // home-optional-ok: without a cache only the locked modules go unread, and
        // no source delivers one
        module_cache: module_cache_dir(cli).ok(),
        default_strategy,
        links: cfgd_core::state::DeliveryChecks::recorded_at(run_state_db(
            cli.state_dir.as_deref(),
            cli.scope(),
        )),
        content: Box::new(move |delivered| {
            super::registry::barred_secrets(run.config_dir(), default_strategy, delivered)
        }),
    }
}

/// `composed` with the violations that composing in `Report` mode does not see:
/// a module's body, a link on disk, a deployed file's content.
pub(in crate::cli) fn judged(
    run: &RunContext<'_>,
    mut composed: composition::CompositionResult,
) -> composition::CompositionResult {
    let mut violations = std::mem::take(&mut composed.constraint_violations);
    source_judge(run).report((&composed).into(), &mut violations);
    composed.constraint_violations = violations;
    composed
}

/// [`modules::applicable_modules`] over this run's config directory and cache.
pub(in crate::cli) fn applicable_modules<'n>(
    ctx: &RunContext<'_>,
    source_roots: &[modules::SourceModuleRoot],
    requested: impl Iterator<Item = &'n String>,
) -> Vec<modules::LoadedModule> {
    // home-optional-ok: without a cache only the locked modules go unread, and
    // no source delivers one
    let cache_base = module_cache_dir(ctx.cli()).ok();
    modules::applicable_modules(
        ctx.config_dir(),
        cache_base.as_deref(),
        source_roots,
        requested,
    )
}

/// The refusal a run over `cfg` meets for want of a home directory, or `None`
/// when a home resolves or nothing the run would do writes under one.
///
/// Asked before the run writes anything, so it reads only what is already on
/// disk: each source's cached checkout composed in
/// [`composition::ConstraintMode::Report`], the local modules, the locked
/// modules the cache already holds and the modules sources offer, followed
/// through `depends:` from every module the run names. `module_filter` and
/// `with_profile` select the run's modules the way
/// [`resolve_desired_from_composition`] does: an isolated `--module` run's
/// `local_resolved` is already the empty profile carrying the names, and no
/// source layers into it. `state` is the store when one is open, so the
/// manager `PATH` entries it recorded count too. `doctor` asks it; `apply`
/// and `plan` resolve first and ask [`unresolved_home_after_resolution`].
pub(in crate::cli) fn unresolved_home_before_run(
    ctx: &RunContext<'_>,
    cfg: &config::CfgdConfig,
    local_resolved: &ResolvedProfile,
    module_filter: &[String],
    with_profile: bool,
    state: Option<&StateStore>,
) -> Option<cfgd_core::errors::ConfigError> {
    // home-optional-ok: the question asked is what a missing home refuses
    if cfgd_core::home_dir().is_ok() {
        return None;
    }
    let cli = ctx.cli();
    let isolated = !module_filter.is_empty() && !with_profile;
    // A source that cannot be read from its cache contributes nothing here;
    // the run's own composition reports why when it reaches it.
    let composed = (!cfg.spec.sources.is_empty())
        .then(|| {
            let mode = composition::ConstraintMode::Report;
            compose_from_cache(ctx, cfg, local_resolved, mode).ok()
        })
        .flatten();
    let source_roots = composed
        .as_ref()
        .map_or(&[][..], |c| c.source_module_roots.as_slice());
    let profile = match &composed {
        Some(c) if !isolated => &c.resolved.merged,
        _ => &local_resolved.merged,
    };

    let config_dir = ctx.config_dir();
    // home-optional-ok: a cache with no location refuses the run when its store opens
    let cache_base = module_cache_dir(cli).ok();
    // A `modules/` or a lockfile that cannot be read is the run's to report.
    let declared =
        modules::DeclaredModules::open(config_dir, cache_base.as_deref(), source_roots).ok();

    let reached = declared.map_or_else(Vec::new, |declared| {
        declared.reached(profile.modules.iter().chain(module_filter))
    });

    let platform = Platform::current();
    home_refusal_with_config_providers(
        cfg,
        state,
        profile,
        reached
            .iter()
            .map(|m| cfgd_core::reconciler::ModuleHomeUse::of_loaded(m, platform)),
    )
}

/// The refusal a run over `profile` and the `modules` it resolved and
/// fetched meets for want of a home directory, or `None` when a home
/// resolves or nothing in them writes under one.
///
/// `apply`, `plan`, `module create --apply` and `init --apply` ask it between
/// the resolution and the state store's open
/// ([`super::run_context::StoreHold::open_for`]), so every source and locked
/// module the run fetched counts, whether or not the cache held it before.
/// `state` is the recorded store read without opening it for writing, so the
/// manager `PATH` entries it recorded count too.
pub(in crate::cli) fn unresolved_home_after_resolution(
    cfg: &config::CfgdConfig,
    profile: &cfgd_core::config::MergedProfile,
    modules: &[cfgd_core::modules::ResolvedModule],
    state: Option<&StateStore>,
) -> Option<cfgd_core::errors::ConfigError> {
    // home-optional-ok: the question asked is what a missing home refuses
    if cfgd_core::home_dir().is_ok() {
        return None;
    }
    home_refusal_with_config_providers(
        cfg,
        state,
        profile,
        modules
            .iter()
            .map(cfgd_core::reconciler::ModuleHomeUse::from),
    )
}

/// [`cfgd_core::reconciler::unresolved_home_refusal`] with the providers `cfg`
/// builds: the secret backend, whose decrypt key may itself live under the
/// home, and the system configurators, whose paths may.
fn home_refusal_with_config_providers<'m>(
    cfg: &config::CfgdConfig,
    state: Option<&StateStore>,
    profile: &cfgd_core::config::MergedProfile,
    modules: impl IntoIterator<Item = cfgd_core::reconciler::ModuleHomeUse<'m>>,
) -> Option<cfgd_core::errors::ConfigError> {
    let registry = super::registry::build_registry_with_config(Some(cfg));
    cfgd_core::reconciler::unresolved_home_refusal(
        state,
        profile,
        cfgd_core::reconciler::ReconcileContext::Apply,
        modules,
        Some(&registry),
    )
}

/// Who may answer a floor bootstrap question: `--yes` / `CFGD_YES` outright,
/// otherwise a human at a terminal.
///
/// [`Printer::can_prompt`] is the ONE interactivity probe — false under
/// `-o json` / `-o yaml` as well as off a TTY, read once at printer
/// construction, so a capture printer answers "nobody" whatever terminal the
/// suite ran from. A prompt that is interrupted is an error, since the reader
/// gave no answer.
pub(in crate::cli) fn floor_bootstrap_confirm<'a>(
    yes: bool,
    printer: &'a Printer,
) -> impl Fn(&modules::FloorBootstrap) -> cfgd_core::errors::Result<modules::FloorAnswer> + 'a {
    move |route| {
        if yes {
            return Ok(modules::FloorAnswer::Yes);
        }
        if !printer.can_prompt() {
            return Ok(modules::FloorAnswer::NobodyToAsk);
        }
        printer.status_simple(Role::Warn, route.asking_clause());
        let taken = printer.prompt_confirm(&format!(
            "Provision {} via {} instead?",
            route.package, route.via
        ))?;
        Ok(if taken {
            modules::FloorAnswer::Yes
        } else {
            modules::FloorAnswer::Declined
        })
    }
}

/// The resolution half of [`resolve_desired_state`], over a composition the
/// caller already holds.
///
/// The split is for a caller that has to tell a COMPOSITION failure from a
/// MODULE-RESOLUTION one — `cfgd backup restore` and `cfgd backup rollback`
/// degrade the second and refuse the first. Composing a second time to answer
/// that question is not free: `compose_with_sources` renders the
/// `Source Conflicts` section and records every conflict it found, so a retry
/// prints the section twice and doubles the conflict history.
#[allow(clippy::too_many_arguments)]
pub(in crate::cli) fn resolve_desired_from_composition(
    ctx: &RunContext<'_>,
    cfg: &config::CfgdConfig,
    composition: composition::CompositionResult,
    module_filter: &[String],
    with_profile: bool,
    printer: &Printer,
    confirm: &modules::FloorConfirm<'_>,
) -> anyhow::Result<DesiredState> {
    let cli = ctx.cli();
    let composition::CompositionResult {
        resolved,
        source_commits,
        source_module_roots,
        constraint_violations,
        ..
    } = composition;

    let sources = cfgd_core::reconciler::ComposedSource::from_declared(&cfg.spec.sources);

    let config_dir = ctx.config_dir();

    // `--module` without `--with-profile` isolates: only the named modules
    // (plus their dependencies) plan. `--with-profile` keeps the fully
    // composed profile and UNIONS the named modules into its own module
    // list instead of replacing it, so an out-of-profile module can be
    // added without dropping any module the profile already declares.
    let module_names: Vec<String> = if module_filter.is_empty() {
        resolved.merged.modules.clone()
    } else if with_profile {
        let mut names = resolved.merged.modules.clone();
        for name in module_filter {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        names
    } else {
        module_filter.to_vec()
    };

    // The isolation itself: replace the whole composed profile with a zeroed
    // one carrying only the requested module names, so every profile-owned
    // contribution — packages, files, env, aliases, system, scripts,
    // secrets, backups — is zeroed regardless of whether a profile resolved
    // or a source layered its own content into the composition above. A
    // half-isolation that zeroed only packages/files (leaving env/aliases/
    // system/scripts to flow through from `resolved.merged`) is exactly the
    // bug this replaces: `Reconciler::plan` derives ALL of those from
    // `resolved.merged`, not just packages/files.
    // `desired.modules` (built from `module_names` below) is what
    // `Reconciler::plan` actually resolves against — `resolved.merged.modules`
    // itself is never read there. It IS read by callers outside the plan/apply
    // path that take a `ResolvedProfile` at face value (the daemon's own
    // resolution, `cfgd doctor`, `cfgd module list/show`, `cfgd init`), so it
    // must still agree with what this run resolved: a `--with-profile` caller
    // reading it back would otherwise see the profile's ORIGINAL module list
    // with the named module silently missing from it, even though that module
    // is what `desired.modules` — and therefore the plan — actually carries.
    let mut resolved = if !module_filter.is_empty() && !with_profile {
        empty_resolved_profile(module_filter, &ctx.active_profile_name())
    } else {
        resolved
    };
    if !module_filter.is_empty() && with_profile {
        resolved.merged.modules = module_names.clone();
    }

    // Config-aware registry so a module that references a custom package manager
    // (declared in cfg / composed packages) resolves identically on every
    // command — matching the apply path's registry. Filled HERE when the module
    // walk needs it and handed back on `DesiredState` either way, so the caller
    // reuses it: every command that composes a desired state then built a
    // second, identical registry of its own, and a registry build constructs
    // every package manager and every configurator this host supports.
    //
    // `build_registry_with_config_and_packages` already registers the spec's
    // custom managers; the second `extend_package_managers` this replaced added
    // each of them a SECOND time, so `package_managers()` answered with two
    // entries per custom manager.
    let registry: std::cell::OnceCell<ProviderRegistry> = std::cell::OnceCell::new();

    let modules = if module_names.is_empty() {
        Vec::new()
    } else {
        let platform = Platform::current();
        let mgr_map = registry
            .get_or_init(|| {
                build_registry_with_config_and_packages(Some(cfg), Some(&resolved.merged.packages))
            })
            .manager_map();
        let cache_base = module_cache_dir(cli)?;
        // The run's own installed-state memo: a bare entry resolves to the
        // manager that already holds it, and the plan's elision then reads
        // the same enumeration. A run with no state to open keeps the
        // platform default.
        let pkg_cx = ctx.package_context().ok();
        // Resolution is atomic over the whole requested-name list: any
        // failure — including a genuinely unknown module name, or a source
        // constraint (`ScriptsNotAllowed`) — propagates as the error it is.
        // "Not found" is reserved for a name that truly does not resolve;
        // swallowing every error here as a silent empty Vec previously made
        // a source-constraint violation on `--module x` report as "module
        // not found" instead of the constraint failure it actually was.
        modules::resolve_modules(
            &module_names,
            config_dir,
            &cache_base,
            &source_module_roots,
            platform,
            &mgr_map,
            pkg_cx.as_ref(),
            printer,
            confirm,
        )?
    };

    Ok(DesiredState {
        resolved,
        modules,
        registry,
        sources,
        source_commits,
        constraint_violations,
    })
}

/// Outcome of the shared cosign sign + SLSA-attest tail.
#[derive(Debug)]
pub(in crate::cli) struct SignAttestOutcome {
    pub signed: bool,
    pub attested: bool,
}

/// Cosign-sign and/or attach SLSA provenance to an already-pushed OCI artifact.
///
/// Shared by `cfgd module push`, `cfgd module build` and `cfgd image pack`:
/// each pushes an artifact, then optionally signs it and attaches provenance
/// derived from the local git `origin`/`HEAD`. `digests` names every document
/// the push wrote: first what `artifact`'s tag resolves to after it, then,
/// when that is an index, each platform manifest the push put under it,
/// which its `<tag>-<os>-<arch>` tag resolves to. Each is signed and attested
/// as `artifact` pinned to its digest, so the signatures land on the
/// documents this push wrote even if another push moves a tag first. Errors
/// route through `collapse_to_subject_line` so a multi-line cosign stderr
/// can't trip the renderer's single-line invariant.
pub(in crate::cli) fn sign_and_attest(
    printer: &Printer,
    artifact: &str,
    digests: &[&str],
    key: Option<&str>,
    sign: bool,
    attest: bool,
) -> anyhow::Result<SignAttestOutcome> {
    if !sign && !attest {
        return Ok(SignAttestOutcome {
            signed: false,
            attested: false,
        });
    }
    let oci_ref = cfgd_core::oci::OciReference::parse(artifact).map_err(|e| {
        cli_error(
            artifact,
            if sign { "sign_failed" } else { "attest_failed" },
            cfgd_core::output::collapse_to_subject_line(&e),
            serde_json::json!({ "artifact": artifact, "digest": digests.first() }),
        )
    })?;
    let subjects: Vec<(&str, String)> = digests
        .iter()
        .map(|d| (*d, oci_ref.at_digest(d).to_string()))
        .collect();
    if sign {
        for (digest, subject) in &subjects {
            cfgd_core::oci::sign_artifact(subject, key).map_err(|e| {
                cli_error(
                    artifact,
                    "sign_failed",
                    cfgd_core::output::collapse_to_subject_line(&e),
                    serde_json::json!({ "artifact": artifact, "digest": digest }),
                )
            })?;
        }
        printer.status_simple(Role::Ok, "Signed artifact with cosign");
    }

    let mut attested = false;
    if attest {
        let repo = cfgd_core::detect_git_remote();
        let commit = cfgd_core::detect_git_head();
        if repo.is_none() || commit.is_none() {
            printer
                .status(Role::Warn, "No git remote/HEAD detected")
                .detail("SLSA provenance will record source as \"unknown\"");
        }
        let repo = repo.unwrap_or_else(|| "unknown".to_string());
        let commit = commit.unwrap_or_else(|| "unknown".to_string());

        let provenance = cfgd_core::oci::generate_slsa_provenance(&repo, &commit).map_err(|e| {
            cli_error(
                artifact,
                "attest_failed",
                cfgd_core::output::collapse_to_subject_line(&e),
                serde_json::json!({ "artifact": artifact, "digest": digests.first(), "step": "provenance" }),
            )
        })?;
        // Write the predicate into a fresh temp DIR rather than a NamedTempFile:
        // atomic_write_str renames a sibling over the target, and on Windows you
        // cannot replace a file that still has an open handle (NamedTempFile keeps
        // one) → ERROR_ACCESS_DENIED. A dir-joined path carries no open handle.
        let pred_dir = tempfile::tempdir()?;
        let pred_path = pred_dir.path().join("provenance.json");
        // unrecorded-write-ok: a temporary file for cosign
        cfgd_core::atomic_write_str(&pred_path, &provenance)?;
        // native-ok: local predicate path for the co-located cosign subprocess
        // absolute-path-ok: cosign opens the predicate, so it is handed the real path
        let predicate = pred_path.display().to_string();
        for (digest, subject) in &subjects {
            cfgd_core::oci::attach_attestation(subject, &predicate, key).map_err(|e| {
                cli_error(
                    artifact,
                    "attest_failed",
                    cfgd_core::output::collapse_to_subject_line(&e),
                    serde_json::json!({ "artifact": artifact, "digest": digest, "step": "attach" }),
                )
            })?;
        }
        // pred_dir must outlive attach_attestation so the subprocess can read it.
        drop(pred_dir);
        printer.status_simple(Role::Ok, "Attached SLSA provenance attestation");
        attested = true;
    }

    Ok(SignAttestOutcome {
        signed: sign,
        attested,
    })
}

/// Get a tool a one-shot verb needs, through the managers this host already
/// has, and answer why not when no manager packages it here.
///
/// The wrapper over [`cfgd_core::providers::provision_tool`] every verb outside
/// a plan takes: those verbs hold no `PackageContext`, and the install records
/// nothing about a package cfgd needed for itself, so it runs under the null
/// store. `seam_env` is the tool's own `CFGD_*_BIN` override, `""` for a tool
/// with none.
///
/// **Every precondition that can refuse the verb is checked BEFORE this call.**
/// An install puts a package manager to work on the host, which is the most
/// expensive thing the verb does and the one thing it cannot take back, so a
/// run that was always going to refuse must refuse first: `module keys rotate`
/// asks whether there is a key to rotate, `init` settles where it would write
/// and answers every refusal that destination earns, and `doctor --fix`
/// provisions only the tools its own probes reported missing. A verb whose
/// whole work IS the tool (`module keys generate`) has no such precondition and
/// provisions straight away.
pub(in crate::cli) fn provision_tool(
    printer: &Printer,
    registry: &cfgd_core::providers::ProviderRegistry,
    tool: &str,
    seam_env: &str,
) -> std::result::Result<(), String> {
    let state = cfgd_core::providers::NoOpPackageState;
    // own-context-ok: the verbs reaching here run outside a plan and hold no
    // RunContext to borrow one from.
    let cx = cfgd_core::providers::PackageContext::new(printer, &state);
    cfgd_core::providers::provision_tool(tool, seam_env, registry, &cx)
}

pub(in crate::cli) use cfgd_core::short_commit;

#[cfg(test)]
pub(crate) mod tests;
