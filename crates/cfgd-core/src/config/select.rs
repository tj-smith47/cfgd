//! Which profile a run uses: the one rule every reader of the active profile
//! (the CLI, the daemon, scripts, templates) goes through.

use std::fmt;
use std::path::Path;

use super::ConfigSpec;
use crate::errors::Result;
use crate::state::{HostBindingLookup, StateStore};

/// A profile named for this run alone, by `--profile` or `CFGD_PROFILE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileOverride {
    /// The `--profile` flag.
    Flag(String),
    /// The `CFGD_PROFILE` environment variable.
    Env(String),
}

impl ProfileOverride {
    /// The profile named.
    pub fn name(&self) -> &str {
        match self {
            Self::Flag(name) | Self::Env(name) => name,
        }
    }
}

/// Why [`ProfileSelection::name`] is the profile it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileReason {
    /// `--profile`.
    Flag,
    /// `CFGD_PROFILE`.
    Env,
    /// A `spec.hostProfiles` entry: the one this machine is bound to
    /// (`bound`), or the one its short hostname matches with no binding
    /// recorded.
    HostProfile { entry: String, bound: bool },
    /// `spec.profile`.
    SpecProfile,
    /// Nothing names a profile.
    Unset,
}

impl fmt::Display for ProfileReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Flag => f.write_str("flag"),
            Self::Env => f.write_str("env"),
            Self::HostProfile { entry, bound: true } => write!(f, "hostProfiles:{entry}"),
            Self::HostProfile {
                entry,
                bound: false,
            } => write!(f, "hostProfiles:{entry} (unbound)"),
            Self::SpecProfile => f.write_str("spec.profile"),
            Self::Unset => f.write_str("none"),
        }
    }
}

impl ProfileReason {
    /// The reason a [`fmt::Display`] token names, read back: how a reader of
    /// the daemon's status, which carries the token on the wire, renders the
    /// same header note the loop's own run would. `None` for a token no
    /// reason spells.
    pub fn from_token(token: &str) -> Option<Self> {
        Some(match token {
            "flag" => Self::Flag,
            "env" => Self::Env,
            "spec.profile" => Self::SpecProfile,
            "none" => Self::Unset,
            _ => {
                let entry = token.strip_prefix("hostProfiles:")?;
                match entry.strip_suffix(" (unbound)") {
                    Some(entry) => Self::HostProfile {
                        entry: entry.to_string(),
                        bound: false,
                    },
                    None => Self::HostProfile {
                        entry: entry.to_string(),
                        bound: true,
                    },
                }
            }
        })
    }

    /// The note a header's `Profile` row carries for a profile something other
    /// than `spec.profile` chose: `hostProfiles: laptop`, `--profile`,
    /// `CFGD_PROFILE`. `None` for `spec.profile` and for no profile at all.
    pub fn header_note(&self) -> Option<String> {
        match self {
            Self::Flag => Some("--profile".into()),
            Self::Env => Some(crate::CFGD_PROFILE_ENV.into()),
            Self::HostProfile { entry, bound: true } => Some(format!("hostProfiles: {entry}")),
            Self::HostProfile {
                entry,
                bound: false,
            } => Some(format!("hostProfiles: {entry}, matched by hostname")),
            Self::SpecProfile | Self::Unset => None,
        }
    }
}

/// What a writing run records in the state store for this selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingWrite {
    /// Nothing: the stored row stands, or there is nothing to bind.
    Keep,
    /// Bind the machine to `entry`, which its short hostname matched, under
    /// this machine's fingerprint.
    Bind {
        entry: String,
        fingerprint: Option<String>,
    },
    /// Remove a binding made on another machine that no entry here replaces.
    Remove,
    /// Bind the machine to `entry` because the reader named it (`--host-profile`,
    /// the init picker), replacing whatever row stands.
    Set {
        entry: String,
        fingerprint: Option<String>,
    },
}

/// The profile a run uses, why, and what the run should say about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSelection {
    /// The profile, or `None` when nothing names one.
    pub name: Option<String>,
    pub reason: ProfileReason,
    /// Sentences about the binding a reader should see once per run.
    pub notes: Vec<String>,
    /// What [`persist_selection`] records on a writing run.
    pub write: BindingWrite,
    /// Whether the config declares any `spec.hostProfiles` entry, which
    /// decides what a run that selected no profile is told to do about it.
    pub hosts_declared: bool,
}

impl ProfileSelection {
    /// The profile, or the refusal a run that must have one meets.
    pub fn required(&self) -> Result<&str> {
        self.name.as_deref().ok_or_else(|| {
            let message = if self.hosts_declared {
                format!("no profile selected ({})", self.unselected_remedy())
            } else {
                "no profile configured — run: `cfgd profile create <name>`".to_string()
            };
            crate::errors::CfgdError::Config(crate::errors::ConfigError::Invalid { message })
        })
    }

    /// What a reader does about a run that selected no profile: with
    /// `spec.hostProfiles` declared, bind this machine to one of its entries
    /// or set `spec.profile`; with none, set either.
    pub fn unselected_remedy(&self) -> &'static str {
        if self.hosts_declared {
            "no `spec.hostProfiles` entry applies to this machine: bind it to one with \
             `cfgd host bind <entry>`, or set `spec.profile`"
        } else {
            "set `spec.profile` or a `spec.hostProfiles` entry"
        }
    }
}

/// The profile the document itself declares in `spec.profile`, or `None`
/// when it names none (an empty string included). This is the last step of
/// [`select_profile`]'s order; a reader asking which profile a run uses asks
/// that function instead.
pub fn declared_profile(spec: &ConfigSpec) -> Option<&str> {
    spec.profile.as_deref().filter(|p| !p.is_empty())
}

/// The machine facts a binding is matched against: the hashed OS machine ID
/// and the short hostname.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MachineIdentity {
    pub fingerprint: Option<String>,
    pub hostname: Option<String>,
}

impl MachineIdentity {
    /// This machine's identity, read only when `spec` declares
    /// `hostProfiles`; a config with none needs neither fact.
    pub fn for_spec(spec: &ConfigSpec) -> Self {
        if spec.host_profiles.is_empty() {
            return Self::default();
        }
        Self {
            fingerprint: crate::machine_fingerprint(),
            hostname: crate::short_hostname(),
        }
    }
}

/// The profile a run uses, in this order:
///
/// 1. `overriding` (`--profile`, then `CFGD_PROFILE`);
/// 2. the `hostProfiles` entry the stored binding names, or with no binding
///    the entry matching the short hostname (compared ignoring ASCII case);
/// 3. `spec.profile`.
///
/// A binding whose fingerprint and this machine's are both known and differ
/// was made on another machine: it is read as no binding, and the selection
/// asks a writing run to replace it with the hostname match, or remove it when
/// nothing matches. A binding naming an entry the config no longer lists is
/// kept and skipped, with a note.
pub fn select_profile(
    spec: &ConfigSpec,
    overriding: Option<&ProfileOverride>,
    row: &HostBindingLookup,
    machine: &MachineIdentity,
) -> ProfileSelection {
    let mut notes = Vec::new();
    let mut write = BindingWrite::Keep;
    let mut entry: Option<(&str, bool)> = None;
    if !spec.host_profiles.is_empty() {
        let find = |name: &str| {
            spec.host_profiles
                .keys()
                .find(|k| k.eq_ignore_ascii_case(name))
                .map(String::as_str)
        };
        let hostname_match = machine.hostname.as_deref().and_then(find);
        let unbound = |write: &mut BindingWrite| {
            if let Some(name) = hostname_match {
                *write = BindingWrite::Bind {
                    entry: name.to_string(),
                    fingerprint: machine.fingerprint.clone(),
                };
            }
            hostname_match.map(|name| (name, false))
        };
        match row {
            HostBindingLookup::Unreadable(message) => {
                notes.push(format!("{message}; the host binding was not consulted"));
                entry = hostname_match.map(|name| (name, false));
            }
            HostBindingLookup::NoRow => entry = unbound(&mut write),
            HostBindingLookup::Bound(binding) => {
                let foreign = binding.made_elsewhere(machine.fingerprint.as_deref());
                if foreign {
                    notes.push(
                        "the host binding in the state store was made on another machine, so \
                         it does not apply here"
                            .to_string(),
                    );
                    entry = unbound(&mut write);
                    if entry.is_none() {
                        write = BindingWrite::Remove;
                    }
                } else if let Some(bound) = binding.name.as_deref() {
                    match find(bound) {
                        Some(name) => entry = Some((name, true)),
                        None => notes.push(format!(
                            "this machine is bound to hostProfiles entry `{bound}`, which the \
                             config no longer lists, so the binding is skipped"
                        )),
                    }
                }
            }
        }
    }

    let (name, reason) = match (overriding, entry) {
        (Some(ProfileOverride::Flag(name)), _) => (Some(name.clone()), ProfileReason::Flag),
        (Some(ProfileOverride::Env(name)), _) => (Some(name.clone()), ProfileReason::Env),
        (None, Some((entry, bound))) => (
            spec.host_profiles.get(entry).cloned(),
            ProfileReason::HostProfile {
                entry: entry.to_string(),
                bound,
            },
        ),
        (None, None) => match declared_profile(spec) {
            Some(profile) => (Some(profile.to_string()), ProfileReason::SpecProfile),
            None => (None, ProfileReason::Unset),
        },
    };
    ProfileSelection {
        name,
        reason,
        notes,
        write,
        hosts_declared: !spec.host_profiles.is_empty(),
    }
}

/// The entry `spec.hostProfiles` stores under `name` and the profile it maps
/// to, matched as a hostname is matched: ignoring ASCII case. The parser
/// refuses two names equal by case, so at most one entry answers.
pub fn host_profile_entry<'s>(spec: &'s ConfigSpec, name: &str) -> Option<(&'s str, &'s str)> {
    spec.host_profiles
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(k, v)| (k.as_str(), v.as_str()))
}

/// The selection for a machine the reader binds to entry `name` by choice:
/// the entry's profile (unless `overriding` names another), with a
/// [`BindingWrite::Set`] a writing run records. `None` when no entry answers
/// to `name`.
pub fn chosen_selection(
    spec: &ConfigSpec,
    name: &str,
    overriding: Option<&ProfileOverride>,
    machine: &MachineIdentity,
) -> Option<ProfileSelection> {
    let (entry, profile) = host_profile_entry(spec, name)?;
    let (name, reason) = match overriding {
        Some(ProfileOverride::Flag(name)) => (name.clone(), ProfileReason::Flag),
        Some(ProfileOverride::Env(name)) => (name.clone(), ProfileReason::Env),
        None => (
            profile.to_string(),
            ProfileReason::HostProfile {
                entry: entry.to_string(),
                bound: true,
            },
        ),
    };
    Some(ProfileSelection {
        name: Some(name),
        reason,
        notes: Vec::new(),
        write: BindingWrite::Set {
            entry: entry.to_string(),
            fingerprint: machine.fingerprint.clone(),
        },
        hosts_declared: true,
    })
}

/// [`select_profile`] against the binding recorded in the `state.db` at `db`
/// for `config_path`, read without creating or writing anything. `db` is
/// `None` when no state directory resolves. A config declaring no
/// `hostProfiles` opens no store.
pub fn read_selection(
    spec: &ConfigSpec,
    overriding: Option<&ProfileOverride>,
    db: Option<&Path>,
    config_path: &Path,
) -> ProfileSelection {
    let row = match db {
        Some(db) if !spec.host_profiles.is_empty() => {
            crate::state::read_host_binding(db, config_path)
        }
        _ => HostBindingLookup::NoRow,
    };
    select_profile(spec, overriding, &row, &MachineIdentity::for_spec(spec))
}

/// [`select_profile`] against the binding `store` records for `config_path`.
/// A config declaring no `hostProfiles` reads nothing. `db` is the path a
/// failed read names, given by the caller so it matches the path its other
/// readers of the same store name.
pub fn store_selection(
    store: &StateStore,
    db: Option<&Path>,
    spec: &ConfigSpec,
    overriding: Option<&ProfileOverride>,
    config_path: &Path,
    machine: &MachineIdentity,
) -> ProfileSelection {
    let row = if spec.host_profiles.is_empty() {
        HostBindingLookup::NoRow
    } else {
        match store.host_binding(config_path) {
            Ok(Some(binding)) => HostBindingLookup::Bound(binding),
            Ok(None) => HostBindingLookup::NoRow,
            Err(e) => HostBindingLookup::unreadable(db, &e),
        }
    };
    select_profile(spec, overriding, &row, machine)
}

/// Record `selection`'s [`BindingWrite`] in `store`, the step a writing run
/// (`apply`, `init`, a daemon tick) takes once it may write. Returns whether
/// the store changed.
pub fn persist_selection(
    store: &StateStore,
    config_path: &Path,
    selection: &ProfileSelection,
) -> Result<bool> {
    match &selection.write {
        BindingWrite::Keep => Ok(false),
        BindingWrite::Bind { entry, fingerprint } => Ok(store
            .bind_host(config_path, entry, fingerprint.as_deref())?
            .is_some()),
        BindingWrite::Remove => store.delete_host_binding(config_path),
        BindingWrite::Set { entry, fingerprint } => {
            store.set_host_binding(config_path, Some(entry), fingerprint.as_deref())?;
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::HostBinding;

    #[test]
    fn every_reason_reads_back_from_the_token_it_displays_as() {
        for reason in [
            ProfileReason::Flag,
            ProfileReason::Env,
            ProfileReason::HostProfile {
                entry: "laptop".into(),
                bound: true,
            },
            ProfileReason::HostProfile {
                entry: "laptop".into(),
                bound: false,
            },
            ProfileReason::SpecProfile,
            ProfileReason::Unset,
        ] {
            assert_eq!(
                ProfileReason::from_token(&reason.to_string()),
                Some(reason.clone())
            );
        }
        assert_eq!(ProfileReason::from_token("hostname"), None);
    }

    #[test]
    fn a_header_note_names_what_chose_the_profile() {
        let note = |r: ProfileReason| r.header_note();
        assert_eq!(note(ProfileReason::Flag).as_deref(), Some("--profile"));
        assert_eq!(
            note(ProfileReason::Env).as_deref(),
            Some(crate::CFGD_PROFILE_ENV)
        );
        assert_eq!(
            note(ProfileReason::HostProfile {
                entry: "laptop".into(),
                bound: true
            })
            .as_deref(),
            Some("hostProfiles: laptop")
        );
        assert_eq!(
            note(ProfileReason::HostProfile {
                entry: "laptop".into(),
                bound: false
            })
            .as_deref(),
            Some("hostProfiles: laptop, matched by hostname")
        );
        assert_eq!(note(ProfileReason::SpecProfile), None);
        assert_eq!(note(ProfileReason::Unset), None);
    }

    fn spec(profile: Option<&str>, entries: &[(&str, &str)]) -> ConfigSpec {
        ConfigSpec {
            profile: profile.map(str::to_string),
            host_profiles: entries
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    fn machine(fingerprint: Option<&str>, hostname: Option<&str>) -> MachineIdentity {
        MachineIdentity {
            fingerprint: fingerprint.map(str::to_string),
            hostname: hostname.map(str::to_string),
        }
    }

    fn bound(name: Option<&str>, fingerprint: Option<&str>) -> HostBindingLookup {
        HostBindingLookup::Bound(HostBinding {
            name: name.map(str::to_string),
            fingerprint: fingerprint.map(str::to_string),
            bound_at: "2026-12-09T00:00:00Z".to_string(),
        })
    }

    fn bind(entry: &str) -> BindingWrite {
        BindingWrite::Bind {
            entry: entry.to_string(),
            fingerprint: Some("aa".to_string()),
        }
    }

    const ENTRIES: &[(&str, &str)] = &[("Work-Laptop", "work"), ("home", "personal")];

    #[test]
    fn each_step_of_the_order_names_its_reason() {
        let s = spec(Some("base"), ENTRIES);
        let here = machine(Some("aa"), Some("work-laptop"));
        let flag = ProfileOverride::Flag("f".into());
        let env = ProfileOverride::Env("e".into());
        let cases: Vec<(
            Option<&ProfileOverride>,
            HostBindingLookup,
            Option<&str>,
            &str,
        )> = vec![
            (Some(&flag), HostBindingLookup::NoRow, Some("f"), "flag"),
            (Some(&env), HostBindingLookup::NoRow, Some("e"), "env"),
            (
                None,
                bound(Some("home"), Some("aa")),
                Some("personal"),
                "hostProfiles:home",
            ),
            (
                None,
                HostBindingLookup::NoRow,
                Some("work"),
                "hostProfiles:Work-Laptop (unbound)",
            ),
            (None, bound(None, Some("aa")), Some("base"), "spec.profile"),
        ];
        for (overriding, row, name, reason) in cases {
            let got = select_profile(&s, overriding, &row, &here);
            assert_eq!(got.name.as_deref(), name, "{reason}");
            assert_eq!(got.reason.to_string(), reason);
        }
        let none = select_profile(&spec(None, &[]), None, &HostBindingLookup::NoRow, &here);
        assert!(none.required().is_err());
        assert_eq!((none.name, none.reason), (None, ProfileReason::Unset));
        let empty = select_profile(&spec(Some(""), &[]), None, &HostBindingLookup::NoRow, &here);
        assert_eq!(empty.reason, ProfileReason::Unset);
    }

    #[test]
    fn a_run_selecting_no_profile_is_told_how_to_select_one() {
        let here = machine(Some("aa"), Some("desk"));
        let hosts = select_profile(&spec(None, ENTRIES), None, &HostBindingLookup::NoRow, &here);
        let err = hosts.required().unwrap_err().to_string();
        assert!(
            err.contains(
                "no profile selected (no `spec.hostProfiles` entry applies to this machine"
            ) && err.contains("`cfgd host bind <entry>`, or set `spec.profile`)"),
            "{err}"
        );
        let bare = select_profile(&spec(None, &[]), None, &HostBindingLookup::NoRow, &here);
        let err = bare.required().unwrap_err().to_string();
        assert!(err.contains("`cfgd profile create <name>`"), "{err}");
    }

    #[test]
    fn an_unbound_hostname_match_asks_to_bind_even_under_an_override() {
        let s = spec(Some("base"), ENTRIES);
        let flag = ProfileOverride::Flag("f".into());
        let got = select_profile(
            &s,
            Some(&flag),
            &HostBindingLookup::NoRow,
            &machine(Some("aa"), Some("work-laptop")),
        );
        assert_eq!(got.write, bind("Work-Laptop"));
        assert_eq!(got.name.as_deref(), Some("f"));
    }

    #[test]
    fn a_binding_from_another_machine_is_replaced_by_a_hostname_match_or_removed() {
        let s = spec(Some("base"), ENTRIES);
        let row = bound(Some("home"), Some("other"));
        let matched = select_profile(&s, None, &row, &machine(Some("aa"), Some("work-laptop")));
        assert_eq!(matched.write, bind("Work-Laptop"));
        assert_eq!(matched.name.as_deref(), Some("work"));
        assert_eq!(matched.notes.len(), 1);
        let unmatched = select_profile(&s, None, &row, &machine(Some("aa"), Some("desk")));
        assert_eq!(unmatched.write, BindingWrite::Remove);
        assert_eq!(unmatched.reason, ProfileReason::SpecProfile);
        let unbind = select_profile(
            &s,
            None,
            &bound(None, Some("other")),
            &machine(Some("aa"), Some("desk")),
        );
        assert_eq!(unbind.write, BindingWrite::Remove);
    }

    #[test]
    fn an_unknown_fingerprint_on_either_side_skips_the_machine_check() {
        let s = spec(Some("base"), ENTRIES);
        for (stored, here) in [(None, Some("aa")), (Some("other"), None), (None, None)] {
            let got = select_profile(
                &s,
                None,
                &bound(Some("home"), stored),
                &machine(here, Some("work-laptop")),
            );
            assert_eq!(got.name.as_deref(), Some("personal"));
            assert_eq!(got.write, BindingWrite::Keep);
            assert!(got.notes.is_empty());
        }
    }

    #[test]
    fn a_bound_entry_the_config_dropped_keeps_its_row_and_falls_to_spec_profile() {
        let s = spec(Some("base"), ENTRIES);
        let got = select_profile(
            &s,
            None,
            &bound(Some("gone"), Some("aa")),
            &machine(Some("aa"), Some("work-laptop")),
        );
        assert_eq!(got.name.as_deref(), Some("base"));
        assert_eq!(got.write, BindingWrite::Keep);
        assert!(got.notes[0].contains("`gone`"), "{:?}", got.notes);
    }

    #[test]
    fn a_hostname_change_leaves_a_binding_in_place() {
        let s = spec(Some("base"), ENTRIES);
        let got = select_profile(
            &s,
            None,
            &bound(Some("Work-Laptop"), Some("aa")),
            &machine(Some("aa"), Some("home")),
        );
        assert_eq!(got.name.as_deref(), Some("work"));
        assert_eq!(got.write, BindingWrite::Keep);
    }

    #[test]
    fn an_unreadable_store_matches_in_memory_and_writes_nothing() {
        let s = spec(Some("base"), ENTRIES);
        let got = select_profile(
            &s,
            None,
            &HostBindingLookup::Unreadable("cannot read x".into()),
            &machine(Some("aa"), Some("home")),
        );
        assert_eq!(got.name.as_deref(), Some("personal"));
        assert_eq!(got.write, BindingWrite::Keep);
        assert!(got.notes[0].starts_with("cannot read x"));
    }

    #[test]
    fn persisting_binds_once_and_removes_a_foreign_row() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("cfgd.yaml");
        std::fs::write(&config, "").unwrap();
        let store = StateStore::open_in_dir(tmp.path()).unwrap();
        let s = spec(Some("base"), ENTRIES);
        let here = machine(Some("aa"), Some("home"));

        let first = store_selection(&store, store.db_path(), &s, None, &config, &here);
        assert_eq!(first.reason.to_string(), "hostProfiles:home (unbound)");
        assert!(persist_selection(&store, &config, &first).unwrap());
        let second = store_selection(&store, store.db_path(), &s, None, &config, &here);
        assert_eq!(second.reason.to_string(), "hostProfiles:home");
        assert!(!persist_selection(&store, &config, &second).unwrap());

        let elsewhere = machine(Some("bb"), Some("desk"));
        let copied = store_selection(&store, store.db_path(), &s, None, &config, &elsewhere);
        assert!(persist_selection(&store, &config, &copied).unwrap());
        assert_eq!(store.host_binding(&config).unwrap(), None);
    }

    #[test]
    fn reading_a_selection_creates_no_state_db() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let got = read_selection(
            &spec(Some("base"), ENTRIES),
            None,
            Some(&db),
            &tmp.path().join("cfgd.yaml"),
        );
        assert_eq!(got.reason, ProfileReason::SpecProfile);
        assert!(!db.exists());
    }

    #[test]
    fn a_chosen_entry_replaces_a_binding_to_another_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("cfgd.yaml");
        std::fs::write(&config, "").unwrap();
        let store = StateStore::open_in_dir(tmp.path()).unwrap();
        let s = spec(Some("base"), ENTRIES);
        let here = machine(Some("aa"), Some("home"));
        let first = store_selection(&store, store.db_path(), &s, None, &config, &here);
        assert!(persist_selection(&store, &config, &first).unwrap());

        let chosen = chosen_selection(&s, "work-laptop", None, &here).expect("an entry");
        assert_eq!(chosen.name.as_deref(), Some("work"));
        assert_eq!(chosen.reason.to_string(), "hostProfiles:Work-Laptop");
        assert!(persist_selection(&store, &config, &chosen).unwrap());
        let after = store_selection(&store, store.db_path(), &s, None, &config, &here);
        assert_eq!(after.reason.to_string(), "hostProfiles:Work-Laptop");
        assert!(chosen_selection(&s, "nowhere", None, &here).is_none());
    }
}
