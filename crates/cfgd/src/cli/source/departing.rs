use std::collections::HashSet;
use std::path::Path;

use cfgd_core::config::{LOCAL_LAYER, ResolvedProfile, SourceSpec};
use cfgd_core::reconciler::{ALIAS_RESOURCE_TYPE, ENV_VAR_RESOURCE_TYPE, Owner, PackageLayers};
use cfgd_core::state::{ManagedResource, StateStore};

use super::*;

/// The layer a source named [`LOCAL_LAYER`] composes under while it is removed.
/// No source can be subscribed under a name holding a `:`, and the name sorts
/// where the source's own does, which settles a tie in priority the same way.
const ALIAS: &str = "local:source";

/// What the config declares with the source `name` in it, from the caches, and
/// the layer that source's own declarations are under.
pub(super) fn desired_with<'n>(
    ctx: &RunContext<'_>,
    cfg: &CfgdConfig,
    local: &ResolvedProfile,
    name: &'n str,
) -> anyhow::Result<(DesiredState, &'n str)> {
    if name != LOCAL_LAYER {
        let desired = resolve_desired_state(
            ctx,
            cfg,
            local,
            &[],
            false,
            ctx.printer(),
            false,
            composition::ConstraintMode::Report,
            &cfgd_core::modules::refuse_floor_bootstrap,
        )?;
        return Ok((desired, name));
    }
    let source = subscription(cfg, name)?;
    let mut mgr = checkout_as_alias(ctx, cfg, source)?;
    // The same repository under its new name would claim what this one delivered.
    let mut sources: Vec<SourceSpec> = cfg.spec.sources.clone();
    sources.retain(|s| !follows_the_same(s, source));
    mgr.load_sources_cached(&sources, ctx.printer())?;
    sources.push(SourceSpec {
        name: ALIAS.to_string(),
        ..source.clone()
    });
    // One that is not cached cannot be fetched while this source is subscribed.
    sources.iter_mut().for_each(|s| s.sync.required = false);
    let composition = mgr.compose(&sources, local, composition::ConstraintMode::Report)?;
    let desired = resolve_desired_from_composition(
        ctx,
        cfg,
        composition,
        &[],
        false,
        ctx.printer(),
        &cfgd_core::modules::refuse_floor_bootstrap,
    )?;
    Ok((desired, ALIAS))
}

fn subscription<'c>(cfg: &'c CfgdConfig, name: &str) -> anyhow::Result<&'c SourceSpec> {
    let found = cfg.spec.sources.iter().find(|s| s.name == name);
    found.ok_or_else(|| super::remove::source_not_in_config(name))
}

/// Whether two subscriptions follow the same content of the same repository: its
/// pin, or its branch where neither has one. URLs are compared as a refusal
/// prints them, so the one typed back from it matches one holding credentials.
fn follows_the_same(a: &SourceSpec, b: &SourceSpec) -> bool {
    let (pin_a, pin_b) = (&a.sync.pin_version, &b.sync.pin_version);
    cfgd_core::display_url(&a.origin.url) == cfgd_core::display_url(&b.origin.url)
        && pin_a == pin_b
        && (pin_a.is_some() || a.origin.branch == b.origin.branch)
}

/// The command subscribing to what `source` follows under a name of its own.
fn resubscribe_command(source: &SourceSpec) -> String {
    let url = cfgd_core::display_url(&source.origin.url);
    let default = SourceManager::build_source_spec(&source.name, &url, None);
    let (flag, value) = match &source.sync.pin_version {
        Some(pin) => ("--pin-version", pin),
        None => ("--branch", &source.origin.branch),
    };
    let add = format!("cfgd source add {url} --name <name>");
    if source.sync.pin_version.is_none() && *value == default.origin.branch {
        return add;
    }
    let plain = |c: char| c.is_ascii_alphanumeric() || "._/-".contains(c);
    match value.chars().all(plain) {
        true => format!("{add} {flag} {value}"),
        // A pin may be a range such as `~2`, which a shell expands.
        false => format!("{add} {flag} {}", cfgd_core::posix_single_quoted(value)),
    }
}

/// The cached checkout of `source` held under [`ALIAS`]. One named [`LOCAL_LAYER`]
/// cannot be fetched again, so with no usable checkout of its own it takes the one
/// of the same repository subscribed under another name.
fn checkout_as_alias(
    ctx: &RunContext<'_>,
    cfg: &CfgdConfig,
    source: &SourceSpec,
) -> anyhow::Result<SourceManager> {
    let mut mgr = SourceManager::new(&source_cache_dir(ctx.cli())?);
    mgr.set_allow_unsigned(cfg.spec.security_effective().allow_unsigned);
    mgr.set_config_dir(ctx.config_dir());
    mgr.set_announce_cache_skips(false);
    let own = mgr.load_cached_as(source, ALIAS, ctx.printer());
    if matches!(own, Ok(true)) {
        return Ok(mgr);
    }
    let mut others = cfg.spec.sources.iter().filter(|s| s.name != source.name);
    if source.name == LOCAL_LAYER
        && others.any(|s| {
            follows_the_same(s, source)
                && matches!(mgr.load_cached_as(s, ALIAS, ctx.printer()), Ok(true))
        })
    {
        return Ok(mgr);
    }
    own?;
    Err(
        cfgd_core::errors::CfgdError::from(cfgd_core::errors::SourceError::CacheError {
            message: format!("no checkout of '{}' is cached", source.name),
        })
        .into(),
    )
}

/// Refuse to remove the source `name`, or to replace it with the repository at
/// `new_url`, when no usable checkout of it is cached, naming the commands that
/// make it possible.
pub(super) fn require_checkout(
    run: &RunContext<'_>,
    name: &str,
    new_url: Option<&str>,
) -> anyhow::Result<()> {
    let quiet = run
        .printer()
        .at_verbosity(cfgd_core::output::Verbosity::Quiet);
    let ctx = RunContext::new(run.cli(), &quiet, run.startup());
    let cfg = ctx.config()?;
    let source = subscription(cfg, name)?;
    let Err(e) = checkout_as_alias(&ctx, cfg, source) else {
        return Ok(());
    };
    let why = cfgd_core::output::collapse_to_subject_line(e);
    let new_url = new_url.map(cfgd_core::display_url);
    let then = if name == LOCAL_LAYER {
        let then = match &new_url {
            Some(url) => format!(
                "drop this one with `cfgd source remove {name} --remove-all` and run \
                 `cfgd source replace <name> {url}`"
            ),
            None => "then run this command again".to_string(),
        };
        format!(
            "Without its checkout, what it delivered cannot be told from your own config. Subscribe \
             to the same repository under another name with `{}`, {then}",
            resubscribe_command(source)
        )
    } else if let Some(url) = &new_url {
        format!(
            "Without its checkout, the env vars and aliases it declares cannot be copied into \
             your profile. Run `cfgd sync`, then `cfgd source replace {name} {url}` again, or \
             remove everything it delivered with `cfgd source remove {name} --remove-all` and \
             subscribe with `cfgd source add {url} --name {name}`"
        )
    } else {
        format!(
            "Without its checkout, the env vars and aliases it declares cannot be copied into \
             your profile. Run `cfgd sync`, then `cfgd source remove {name} --keep-all` again, or \
             remove everything it delivered with `--remove-all`"
        )
    };
    let done = new_url.map_or("removed", |_| "replaced");
    Err(crate::cli::cli_error(
        name,
        "source_not_cached",
        format!("Source '{name}' was not {done} ({why}). {then}"),
        serde_json::json!({}),
    ))
}

/// The rows recording what the source `name` delivered.
///
/// A source named [`LOCAL_LAYER`] shares that name with every row of the user's
/// own, so its rows are the ones its checkout declares.
///
/// # Errors
///
/// Such a source has rows and no usable checkout to tell them apart by.
pub(super) fn resources_of_source(
    run: &RunContext<'_>,
    state: &StateStore,
    name: &str,
) -> anyhow::Result<Vec<ManagedResource>> {
    let mut rows = state.managed_resources_by_source(name)?;
    if name != LOCAL_LAYER || rows.is_empty() {
        return Ok(rows);
    }
    require_checkout(run, name, None)?;
    let quiet = run
        .printer()
        .at_verbosity(cfgd_core::output::Verbosity::Quiet);
    let ctx = RunContext::new(run.cli(), &quiet, run.startup());
    let (cfg, _, local) = ctx.config_and_profile()?;
    let (mut desired, layer) = desired_with(&ctx, cfg, local, name)?;
    let registry = desired.take_registry(cfg);
    let delivered = Delivered::by(&desired, layer, &registry)?;
    rows.retain(|row| delivered.names(row));
    Ok(rows)
}

/// What one layer of a composed config delivers, as the rows an apply records.
struct Delivered<'d> {
    layer: &'d str,
    files: HashSet<String>,
    modules: HashSet<&'d str>,
    packages: HashSet<String>,
    package_layers: PackageLayers<'d>,
    claims: cfgd_core::config::LayerSources,
    secrets: Vec<SecretRow>,
    entries: cfgd_core::config::EntryOwners,
    /// The owner tokens the layer's entries carry, its modules' included.
    tokens: HashSet<String>,
}

/// How the id of a secret's row reads, less the parts it does not take from the
/// declaration.
enum SecretRow {
    Reference(String),
    Target(String),
}

impl<'d> Delivered<'d> {
    fn by(
        desired: &'d DesiredState,
        layer: &'d str,
        registry: &'d ProviderRegistry,
    ) -> anyhow::Result<Self> {
        let merged = &desired.resolved.merged;
        let own_modules = || {
            let modules = desired.modules.iter();
            modules.filter(|m| m.origin.as_deref() == Some(layer))
        };
        let package_layers = PackageLayers::of(&desired.resolved, registry);
        let module_packages = |own: bool| -> HashSet<String> {
            let modules = desired.modules.iter();
            modules
                .filter(|m| (m.origin.as_deref() == Some(layer)) == own)
                .flat_map(|m| &m.packages)
                .map(|p| package_layers.row_id(&p.manager, &p.resolved_name))
                .collect()
        };
        let mut secrets = Vec::new();
        for secret in &merged.secrets {
            let sources = &merged.layer_sources;
            if sources.recording_layer("secret", &secret.source, LOCAL_LAYER) != layer {
                continue;
            }
            if let Some((provider, reference)) =
                cfgd_core::providers::parse_secret_reference(&secret.source)
            {
                secrets.push(SecretRow::Reference(format!("{provider}:{reference}:")));
            } else if let Some(target) = &secret.target {
                let target = cfgd_core::expand_tilde(target, cfgd_core::SECRET_TARGET_ROLE)?;
                let target = cfgd_core::to_posix_string(&target);
                secrets.push(SecretRow::Target(format!(":{target}")));
            }
        }
        Ok(Self {
            layer,
            files: merged
                .files
                .managed
                .iter()
                .filter(|f| f.origin.as_deref() == Some(layer))
                .map(|f| {
                    cfgd_core::expand_tilde(&f.target, cfgd_core::FILE_TARGET_ROLE)
                        .map(|path| cfgd_core::to_posix_fs_key(&path))
                })
                .collect::<Result<_, _>>()?,
            modules: own_modules().map(|m| m.name.as_str()).collect(),
            packages: &module_packages(true) - &module_packages(false),
            package_layers,
            claims: cfgd_core::effective::effective_system_map(merged, &desired.modules).1,
            secrets,
            entries: cfgd_core::reconciler::merged_entry_owners(
                &desired.resolved,
                &desired.modules,
            ),
            tokens: own_modules()
                .map(|m| Owner::module(&m.name).token())
                .chain([Owner::source(layer).token()])
                .collect(),
        })
    }

    fn names(&self, row: &ManagedResource) -> bool {
        let id = row.resource_id.as_str();
        let claimed = |kind| self.claims.recording_layer(kind, id, LOCAL_LAYER) == self.layer;
        let owned = |owners: Option<&String>| {
            owners.is_some_and(|o| o.split_whitespace().any(|t| self.tokens.contains(t)))
        };
        match row.resource_type.as_str() {
            "file" => self
                .files
                .contains(&cfgd_core::to_posix_fs_key(Path::new(id))),
            "module" => self
                .modules
                .contains(cfgd_core::reconciler::module_row_owner(id)),
            "package" => {
                cfgd_core::state::split_package_resource_id(id).is_some_and(|(manager, package)| {
                    // A profile's claim outranks a module's: the user's own
                    // declaration keeps the package theirs.
                    match self.package_layers.recording_layer(manager, package, "") {
                        "" => {
                            (self.packages).contains(&self.package_layers.row_id(manager, package))
                        }
                        layer => layer == self.layer,
                    }
                })
            }
            "secret" => self.secrets.iter().any(|secret| match secret {
                SecretRow::Reference(reference) => id.starts_with(reference),
                SecretRow::Target(target) => id.ends_with(target),
            }),
            ENV_VAR_RESOURCE_TYPE => owned(self.entries.env.get(id)),
            ALIAS_RESOURCE_TYPE => owned(self.entries.aliases.get(id)),
            kind @ ("system" | "script") => claimed(kind),
            _ => false,
        }
    }
}
