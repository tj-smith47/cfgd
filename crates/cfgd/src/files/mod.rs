use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tera::Context;

use cfgd_core::config::{FileStrategy, ResolvedProfile};
use cfgd_core::errors::Result;

mod apply;
mod plan;
mod template;

#[cfg(test)]
mod tests;

pub(crate) use plan::{module_patch_binding, patch_drift_result, render_patch_diff};
pub(crate) use template::is_tera_template;

/// Concrete FileManager implementation for cfgd.
/// Manages files declared in profiles: copy, template, diff, permissions.
pub struct CfgdFileManager {
    tera: Mutex<template::TemplateEngines>,
    context: Context,
    config_dir: PathBuf,
    secret_backend: Option<Box<dyn cfgd_core::providers::SecretBackend>>,
    secret_providers: Vec<Box<dyn cfgd_core::providers::SecretProvider>>,
    /// Per-source env contexts for template sandboxing.
    /// Source templates can only access their own env vars + system facts.
    source_contexts: HashMap<String, Context>,
    /// Global default file deployment strategy.
    global_strategy: FileStrategy,
    /// Name of the resolved profile, stamped into `CFGD_PROFILE` for
    /// `patch.script` filters.
    profile_name: String,
    /// What [`Self::plan`] last found holding its declared content.
    found: Mutex<Vec<cfgd_core::providers::FoundFile>>,
    /// What every layer declares for a file or a secret, the entries a later
    /// layer overrides included.
    layered: Vec<LayeredFile>,
    /// Tells cfgd's line in an rc file from a change to it.
    whole: cfgd_core::reconciler::WholeFiles,
}

/// One entry of one layer that writes a file.
struct LayeredFile {
    /// As the layer spells it.
    target: PathBuf,
    /// The source it is written from, `None` for a decrypted or fetched secret.
    source: Option<String>,
    strategy: Option<FileStrategy>,
    /// The layer it is from.
    layer: String,
}

/// Every file or secret that writes a target, from every layer of `resolved`.
fn layered_files(resolved: &ResolvedProfile) -> Vec<LayeredFile> {
    let mut files = Vec::new();
    for layer in &resolved.layers {
        let managed = layer.spec.files.iter().flat_map(|files| &files.managed);
        files.extend(
            managed
                .filter(|file| !file.source.is_empty())
                .map(|file| LayeredFile {
                    target: file.target.clone(),
                    source: Some(file.source.clone()),
                    strategy: file.strategy,
                    layer: layer.source.clone(),
                }),
        );
        let secrets = layer.spec.secrets.iter();
        files.extend(
            secrets
                .filter_map(|secret| secret.target.clone())
                .map(|target| LayeredFile {
                    target,
                    source: None,
                    strategy: None,
                    layer: layer.source.clone(),
                }),
        );
    }
    files
}

impl CfgdFileManager {
    /// Create a new file manager.
    /// `config_dir` is the directory containing cfgd.yaml (used to resolve relative source paths).
    /// `resolved` is the fully resolved profile with merged env vars.
    /// `strategy` is the config's `spec.fileStrategy`, used for every file that
    /// declares no strategy of its own.
    pub fn new(
        config_dir: &Path,
        resolved: &ResolvedProfile,
        strategy: FileStrategy,
    ) -> Result<Self> {
        let mut context = Context::new();

        // Flat profile env vars
        for ev in &resolved.merged.env {
            context.insert(ev.name.clone(), &ev.value);
        }

        template::insert_system_facts(&mut context);

        // Built with the manager, so that no caller can render a source's file
        // with the user's variables.
        let source_contexts = resolved
            .merged
            .source_env
            .iter()
            .map(|(source, env)| (source.clone(), template::source_context(env)))
            .collect();

        let sources: HashMap<String, HashMap<String, String>> = HashMap::new();
        context.insert("sources", &sources);

        Ok(Self {
            tera: Mutex::new(template::TemplateEngines::new()),
            context,
            config_dir: config_dir.to_path_buf(),
            secret_backend: None,
            secret_providers: Vec::new(),
            source_contexts,
            global_strategy: strategy,
            profile_name: resolved.profile_name().to_string(),
            found: Mutex::default(),
            layered: layered_files(resolved),
            whole: Default::default(),
        })
    }

    /// The strategy a file declaring none deploys under.
    pub(crate) fn default_strategy(&self) -> FileStrategy {
        self.global_strategy
    }

    /// Set what this config adds to the files it deploys whole, so that each is
    /// compared with it.
    pub fn set_whole_files(&mut self, whole: cfgd_core::reconciler::WholeFiles) {
        self.whole = whole;
    }

    /// Set secret backend and providers for resolving `${secret:ref}` in templates.
    pub fn set_secret_providers(
        &mut self,
        backend: Option<Box<dyn cfgd_core::providers::SecretBackend>>,
        providers: Vec<Box<dyn cfgd_core::providers::SecretProvider>>,
    ) {
        self.secret_backend = backend;
        self.secret_providers = providers;
    }
}
