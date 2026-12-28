//! Exit-code taxonomy for the cfgd CLI.
//!
//! Scripted consumers rely on distinct exit codes to choose follow-up
//! actions without parsing stderr. This module defines every code cfgd
//! itself emits and provides the error-to-code mapping used by the CLI
//! entry point.
//!
//! # Codes
//!
//! | Code | Variant           | Meaning                                                  |
//! |------|-------------------|----------------------------------------------------------|
//! | 0    | [`Success`]       | Operation completed without error.                       |
//! | 1    | [`Error`]         | Generic failure (network, IO, unclassified internal).    |
//! | 2    | [`UpdateAvailable`] | `upgrade --check`: a newer release exists.             |
//! | 3    | [`NoConfig`]      | No cfgd config file at the resolved path.                |
//! | 4    | [`ConfigInvalid`] | Config file exists but failed parse or validation.       |
//! | 5    | [`DriftDetected`] | `diff`/`status` with `--exit-code`: drift present.       |
//! | 6    | [`NotFound`]      | A named resource was not found.                          |
//! | 7    | [`ApplyFailed`]   | apply ran but ≥1 action failed (partial or total), or a script ended it. |
//!
//! External-process passthrough (e.g. `kubectl exec` forwarded by the
//! `kubectl cfgd` plugin) is out of scope for this enum — those codes
//! belong to the invoked tool, not to cfgd.
//!
//! [`Success`]: ExitCode::Success
//! [`Error`]: ExitCode::Error
//! [`UpdateAvailable`]: ExitCode::UpdateAvailable
//! [`NoConfig`]: ExitCode::NoConfig
//! [`ConfigInvalid`]: ExitCode::ConfigInvalid
//! [`DriftDetected`]: ExitCode::DriftDetected
//! [`NotFound`]: ExitCode::NotFound
//! [`ApplyFailed`]: ExitCode::ApplyFailed

use crate::errors::{
    BackupError, CfgdError, ConfigError, ModuleError, SkillError, SourceError, StateError,
};

#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCode {
    Success = 0,
    Error = 1,
    UpdateAvailable = 2,
    NoConfig = 3,
    ConfigInvalid = 4,
    DriftDetected = 5,
    NotFound = 6,
    ApplyFailed = 7,
}

impl ExitCode {
    pub const fn as_i32(self) -> i32 {
        self as i32
    }

    /// Terminate the current process with this exit code.
    pub fn exit(self) -> ! {
        std::process::exit(self.as_i32())
    }
}

impl From<ExitCode> for i32 {
    fn from(code: ExitCode) -> i32 {
        code as i32
    }
}

/// Map a [`CfgdError`] to the most specific exit code available.
///
/// Only config-setup errors are differentiated today — runtime errors
/// (network, filesystem, provider) all collapse to [`ExitCode::Error`]
/// because scripted consumers generally can't act on those without
/// reading the message anyway. Extend this function when a new variant
/// warrants a distinct code.
pub fn exit_code_for_error(err: &CfgdError) -> ExitCode {
    match err {
        CfgdError::Config(ConfigError::NotFound { .. }) => ExitCode::NoConfig,
        // With no home a per-user path has no place, whichever part of the run
        // asked for it.
        CfgdError::Config(e) if e.is_unresolved_home() => ExitCode::NoConfig,
        // A named-but-missing resource is a distinct, scriptable condition from a
        // malformed config: it must resolve to the dedicated NotFound code (6),
        // not ConfigInvalid (4). These arms precede the `Config(_)` catch-all so
        // ProfileNotFound is routed here rather than collapsing to ConfigInvalid.
        CfgdError::Config(ConfigError::ProfileNotFound { .. }) => ExitCode::NotFound,
        // `config get/set/unset <key>` and the `alias show/delete <name>` commands
        // that delegate into it — a dotted path naming a key that isn't in the
        // document is the same scriptable "you asked for a thing that is not
        // there" condition as a missing profile or module.
        CfgdError::Config(ConfigError::KeyNotFound { .. }) => ExitCode::NotFound,
        CfgdError::Module(ModuleError::NotFound { .. }) => ExitCode::NotFound,
        CfgdError::Module(ModuleError::OfferedButMissing { .. }) => ExitCode::NotFound,
        CfgdError::Module(ModuleError::RegistryNotFound { .. }) => ExitCode::NotFound,
        CfgdError::Source(SourceError::NotFound { .. }) => ExitCode::NotFound,
        CfgdError::Source(SourceError::ProfileNotFound { .. }) => ExitCode::NotFound,
        // `cfgd skill install/remove/update --provider <name>` naming a
        // provider the registry doesn't carry is the same scriptable "you
        // asked for a thing that is not there" condition as an unknown
        // module or profile.
        CfgdError::Skill(SkillError::UnknownProvider { .. }) => ExitCode::NotFound,
        CfgdError::Backup(BackupError::UnknownName { .. }) => ExitCode::NotFound,
        // A restore that names a snapshot the unit does not have — or a unit
        // that has none at all — is the same scriptable "you asked for a thing
        // that is not there" condition as an unknown backup name.
        CfgdError::Backup(BackupError::SnapshotNotFound { .. }) => ExitCode::NotFound,
        CfgdError::Backup(BackupError::NoSnapshots { .. }) => ExitCode::NotFound,
        // A rollback naming a unit whose source has no copy beside it is the
        // same condition one step further out: the artifact the verb exists to
        // put back is not there.
        CfgdError::Backup(BackupError::NoRollbackCopy { .. }) => ExitCode::NotFound,
        // `cfgd rollback <id>` naming an apply-log row that does not exist is
        // the same "you asked for a thing that is not there" condition as an
        // unknown backup name or snapshot.
        CfgdError::State(StateError::ApplyNotFound { .. }) => ExitCode::NotFound,
        // A source-delivered module carrying disallowed scripts is a policy
        // violation in the resolved config, not a missing resource — it maps to
        // ConfigInvalid (4), matching how composition constraint violations are
        // a config-validation failure rather than a generic runtime error.
        CfgdError::Module(
            ModuleError::ScriptsNotAllowed { .. } | ModuleError::ConstraintViolated { .. },
        ) => ExitCode::ConfigInvalid,
        // The module and file are added around the failure; the code is the
        // failure's own.
        CfgdError::Module(ModuleError::Unloadable { source, .. }) => exit_code_for_error(source),
        CfgdError::Config(_) => ExitCode::ConfigInvalid,
        // Composition constraint violations are resolved-config policy failures
        // (same class as Config(_)): path/script/system/encryption/locked all mean
        // "your resolved config violates a source constraint".
        CfgdError::Composition(_) => ExitCode::ConfigInvalid,
        // A script runs only once an apply is under way.
        CfgdError::Script(_) => ExitCode::ApplyFailed,
        _ => ExitCode::Error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::ScriptError;
    use std::path::PathBuf;

    #[test]
    fn distinct_integer_codes() {
        let codes = [
            ExitCode::Success.as_i32(),
            ExitCode::Error.as_i32(),
            ExitCode::UpdateAvailable.as_i32(),
            ExitCode::NoConfig.as_i32(),
            ExitCode::ConfigInvalid.as_i32(),
            ExitCode::DriftDetected.as_i32(),
            ExitCode::NotFound.as_i32(),
            ExitCode::ApplyFailed.as_i32(),
        ];
        let mut seen = std::collections::HashSet::new();
        for c in codes {
            assert!(seen.insert(c), "duplicate exit code {}", c);
        }
    }

    #[test]
    fn every_script_error_exits_as_a_failed_apply() {
        for err in [
            ScriptError::Failed {
                message: "script 'make' failed (exit code 2)".into(),
            },
            ScriptError::Interrupted {
                script: "make".into(),
            },
            ScriptError::CannotRun {
                message: "script 'make' cannot run".into(),
            },
            ScriptError::StoppedApply {
                action: "make".into(),
            },
        ] {
            let err = CfgdError::from(err);
            assert_eq!(exit_code_for_error(&err), ExitCode::ApplyFailed, "{err}");
        }
    }

    #[test]
    fn stable_wire_values() {
        // These are consumed by downstream shell scripts. Changing any of
        // these numbers is a breaking change — update this test and
        // document the change in a release note.
        assert_eq!(ExitCode::Success.as_i32(), 0);
        assert_eq!(ExitCode::Error.as_i32(), 1);
        assert_eq!(ExitCode::UpdateAvailable.as_i32(), 2);
        assert_eq!(ExitCode::NoConfig.as_i32(), 3);
        assert_eq!(ExitCode::ConfigInvalid.as_i32(), 4);
        assert_eq!(ExitCode::DriftDetected.as_i32(), 5);
        assert_eq!(ExitCode::NotFound.as_i32(), 6);
        assert_eq!(ExitCode::ApplyFailed.as_i32(), 7);
    }

    #[test]
    fn config_not_found_maps_to_no_config() {
        let err = CfgdError::Config(ConfigError::NotFound {
            path: PathBuf::from("/nonexistent/cfgd.yaml"),
        });
        assert_eq!(exit_code_for_error(&err), ExitCode::NoConfig);
    }

    #[test]
    fn config_invalid_maps_to_config_invalid() {
        let err = CfgdError::Config(ConfigError::Invalid {
            message: "missing apiVersion".into(),
        });
        assert_eq!(exit_code_for_error(&err), ExitCode::ConfigInvalid);
    }

    #[test]
    fn profile_not_found_maps_to_not_found() {
        let err = CfgdError::Config(ConfigError::ProfileNotFound { name: "dev".into() });
        assert_eq!(exit_code_for_error(&err), ExitCode::NotFound);
    }

    #[test]
    fn config_key_not_found_maps_to_not_found() {
        let err = CfgdError::Config(ConfigError::KeyNotFound {
            key: "theme.nope".into(),
            undeclared: None,
        });
        assert_eq!(exit_code_for_error(&err), ExitCode::NotFound);
    }

    #[test]
    fn skill_unknown_provider_maps_to_not_found() {
        let err = CfgdError::Skill(SkillError::UnknownProvider {
            name: "no-such-provider".into(),
            valid: vec!["claude-code".into()],
        });
        assert_eq!(exit_code_for_error(&err), ExitCode::NotFound);
    }

    #[test]
    fn module_not_found_maps_to_not_found() {
        let err = CfgdError::Module(crate::errors::ModuleError::NotFound {
            name: "nvim".into(),
        });
        assert_eq!(exit_code_for_error(&err), ExitCode::NotFound);
    }

    #[test]
    fn registry_not_found_maps_to_not_found() {
        let err = CfgdError::Module(crate::errors::ModuleError::RegistryNotFound {
            name: "acme-registry".into(),
        });
        assert_eq!(exit_code_for_error(&err), ExitCode::NotFound);
    }

    #[test]
    fn offered_but_missing_maps_to_not_found() {
        let err = CfgdError::Module(crate::errors::ModuleError::OfferedButMissing {
            name: "dev-tools".into(),
            source_name: "team".into(),
        });
        assert_eq!(exit_code_for_error(&err), ExitCode::NotFound);
    }

    #[test]
    fn module_scripts_not_allowed_maps_to_config_invalid() {
        let err = CfgdError::Module(crate::errors::ModuleError::ScriptsNotAllowed {
            source_name: "team".into(),
            module: "dev-tools".into(),
            kind: "a preApply script".into(),
        });
        assert_eq!(exit_code_for_error(&err), ExitCode::ConfigInvalid);
        let err = CfgdError::Module(crate::errors::ModuleError::ConstraintViolated {
            module: "dev-tools".into(),
            source: Box::new(err),
        });
        assert_eq!(exit_code_for_error(&err), ExitCode::ConfigInvalid);
    }

    #[test]
    fn composition_scripts_not_allowed_maps_to_config_invalid() {
        // The profile-layer ScriptsNotAllowed must exit with the SAME code as
        // the module-body ScriptsNotAllowed (4) — same violation, one code.
        let err = CfgdError::Composition(Box::new(
            crate::errors::CompositionError::ScriptsNotAllowed {
                source_name: "team".into(),
                kind: "a preApply script".into(),
            },
        ));
        assert_eq!(exit_code_for_error(&err), ExitCode::ConfigInvalid);
    }

    #[test]
    fn composition_path_not_allowed_maps_to_config_invalid() {
        // The whole CompositionError family is config-validation in nature.
        let err =
            CfgdError::Composition(Box::new(crate::errors::CompositionError::PathNotAllowed {
                source_name: "team".into(),
                path: "~/.bashrc".into(),
            }));
        assert_eq!(exit_code_for_error(&err), ExitCode::ConfigInvalid);
    }

    #[test]
    fn composition_required_source_unavailable_maps_to_config_invalid() {
        // A required-but-unavailable source means the resolved config can't be
        // built — same class as other composition policy failures (4).
        let err = CfgdError::Composition(Box::new(
            crate::errors::CompositionError::RequiredSourceUnavailable {
                source_name: "baseline".into(),
            },
        ));
        assert_eq!(exit_code_for_error(&err), ExitCode::ConfigInvalid);
    }

    #[test]
    fn source_not_found_maps_to_not_found() {
        let err = CfgdError::Source(crate::errors::SourceError::NotFound {
            name: "acme".into(),
        });
        assert_eq!(exit_code_for_error(&err), ExitCode::NotFound);
    }

    #[test]
    fn source_profile_not_found_maps_to_not_found() {
        let err = CfgdError::Source(crate::errors::SourceError::ProfileNotFound {
            name: "acme".into(),
            profile: "dev".into(),
        });
        assert_eq!(exit_code_for_error(&err), ExitCode::NotFound);
    }

    #[test]
    fn backup_unknown_name_maps_to_not_found() {
        let err = CfgdError::Backup(crate::errors::BackupError::UnknownName {
            name: "notes-db".into(),
            valid: vec!["photos".into()],
        });
        assert_eq!(exit_code_for_error(&err), ExitCode::NotFound);
    }

    #[test]
    fn non_config_error_maps_to_generic() {
        let err = CfgdError::Io(std::io::Error::other("boom"));
        assert_eq!(exit_code_for_error(&err), ExitCode::Error);
    }

    #[test]
    fn i32_conversion_matches_as_i32() {
        let code: i32 = ExitCode::DriftDetected.into();
        assert_eq!(code, ExitCode::DriftDetected.as_i32());
    }
}
