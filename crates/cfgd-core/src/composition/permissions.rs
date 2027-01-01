use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::Serialize;
use serde_json::Value;

use crate::config::{EncryptionConstraint, PolicyItems, SourceConstraints};

use super::CompositionInput;

/// Describes a permission-expanding change detected between old and new composition results.
#[derive(Debug, Clone)]
pub struct PermissionChange {
    pub source: String,
    pub description: String,
}

/// Compare old vs new composition results to detect permission-expanding changes.
/// Returns a list of changes that require explicit user consent.
pub fn detect_permission_changes(
    old_sources: &[CompositionInput],
    new_sources: &[CompositionInput],
) -> Vec<PermissionChange> {
    let mut changes = Vec::new();

    let old_map: HashMap<&str, &CompositionInput> = old_sources
        .iter()
        .map(|s| (s.source_name.as_str(), s))
        .collect();

    for new_src in new_sources {
        let name = &new_src.source_name;
        match old_map.get(name.as_str()) {
            None => {
                changes.push(PermissionChange {
                    source: name.clone(),
                    description: "New source added".to_string(),
                });
            }
            Some(old_src) => {
                let mut ask = |description: String| {
                    changes.push(PermissionChange {
                        source: name.clone(),
                        description,
                    });
                };
                let (old, new) = (&old_src.policy, &new_src.policy);
                // The last slot holds the tiers that already delivered an item
                // at least as firmly, so moving it down asks for nothing.
                for (tier, old, new, firmer) in [
                    ("Locked", &old.locked, &new.locked, vec![]),
                    ("Required", &old.required, &new.required, vec![&old.locked]),
                    (
                        "Recommended",
                        &old.recommended,
                        &new.recommended,
                        vec![&old.locked, &old.required],
                    ),
                    (
                        "Optional",
                        &old.optional,
                        &new.optional,
                        vec![&old.locked, &old.required, &old.recommended],
                    ),
                ] {
                    if let Some(description) = tier_growth(tier, old, new, &firmer) {
                        ask(description);
                    }
                }
                for description in relaxed_constraints(&old_src.constraints, &new_src.constraints) {
                    ask(description.to_string());
                }
            }
        }
    }

    changes
}

/// Every way `new` lets a source do more than `old` did, each as the sentence a
/// person approves.
fn relaxed_constraints(
    old: &SourceConstraints,
    new: &SourceConstraints,
) -> impl Iterator<Item = &'static str> {
    // Named one by one, so a field added later does not compile until its
    // relaxation is classified here.
    let SourceConstraints {
        no_scripts,
        no_secrets_read,
        allowed_target_paths,
        allow_system_changes,
        require_signed_commits,
        encryption,
    } = new;
    // An empty list restricts nothing, so it is the widest one there is.
    let paths_expanded = !old.allowed_target_paths.is_empty()
        && (allowed_target_paths.is_empty()
            || allowed_target_paths
                .iter()
                .any(|path| !old.allowed_target_paths.contains(path)));
    [
        (old.no_scripts && !no_scripts, "Scripts have been enabled"),
        (
            old.no_secrets_read && !no_secrets_read,
            "Reading secrets has been enabled",
        ),
        (
            !old.allow_system_changes && *allow_system_changes,
            "System settings have been enabled",
        ),
        (
            old.require_signed_commits && !require_signed_commits,
            "Signed commits are no longer required",
        ),
        (paths_expanded, "Allowed target paths expanded"),
        (
            encryption_relaxed(old.encryption.as_ref(), encryption.as_ref()),
            "Encryption requirements have been relaxed",
        ),
    ]
    .into_iter()
    .filter_map(|(relaxed, description)| relaxed.then_some(description))
}

fn encryption_relaxed(
    old: Option<&EncryptionConstraint>,
    new: Option<&EncryptionConstraint>,
) -> bool {
    let Some(old) = old.filter(|old| !old.required_targets.is_empty()) else {
        return false;
    };
    let Some(EncryptionConstraint {
        required_targets,
        backend,
        mode,
    }) = new
    else {
        return true;
    };
    old.required_targets
        .iter()
        .any(|target| !required_targets.contains(target))
        || (old.backend.is_some() && old.backend != *backend)
        || (old.mode.is_some() && old.mode != *mode)
}

/// What `new` holds that `old` does not, as the sentence a person approves. It
/// names where the change is and leaves out the values, which can be secret.
fn tier_growth(
    tier: &str,
    old: &PolicyItems,
    new: &PolicyItems,
    firmer: &[&PolicyItems],
) -> Option<String> {
    let firmer: serde_json::Result<Vec<_>> = firmer.iter().map(tier_items).collect();
    let (Ok(old), Ok(mut new), Ok(firmer)) = (tier_items(old), tier_items(new), firmer) else {
        return Some(format!("{tier} items could not be compared"));
    };
    new.retain(|item| old.contains(item) || !firmer.iter().any(|held| held.contains(item)));
    let added: Vec<&TierItem> = new.difference(&old).collect();
    if added.is_empty() {
        return None;
    }
    if new.len() == old.len() + added.len() {
        return Some(format!(
            "{tier} items increased from {} to {}",
            old.len(),
            new.len()
        ));
    }
    Some(format!("{tier} items changed in {}", places_of(&added)))
}

fn places_of(items: &[&TierItem]) -> String {
    let places: BTreeSet<String> = items
        .iter()
        .map(|item| crate::display_url_value(&item.place))
        .collect();
    places.into_iter().collect::<Vec<_>>().join(", ")
}

/// What each profile or module of a source holds, keyed on its name.
pub(crate) type NamedItems = BTreeMap<String, HashSet<TierItem>>;

/// What the profiles or modules (`kind`) in `new` hold that those in `old` do
/// not, one sentence per name.
pub(crate) fn growth(kind: &str, old: &NamedItems, new: &NamedItems) -> Vec<String> {
    new.iter()
        .filter_map(|(name, items)| {
            let Some(held) = old.get(name) else {
                return Some(format!("{kind} '{name}' added"));
            };
            let added: Vec<&TierItem> = items.difference(held).collect();
            (!added.is_empty()).then(|| format!("{kind} '{name}' changed in {}", places_of(&added)))
        })
        .collect()
}

/// One item of a policy tier: the field that declares it and everything it
/// declares, so the same name with different content is a different item.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(crate) struct TierItem {
    place: String,
    content: String,
}

impl TierItem {
    /// Stands for content that cannot be read; `id` changes when the content does.
    pub(crate) fn unreadable(id: String) -> Self {
        Self {
            place: "content cfgd cannot read".to_string(),
            content: id,
        }
    }

    /// A file at `path`; `id` changes when what it holds does.
    pub(crate) fn file(path: String, id: String) -> Self {
        Self {
            place: path,
            content: id,
        }
    }
}

pub(crate) fn tier_items(items: &impl Serialize) -> serde_json::Result<HashSet<TierItem>> {
    let mut found = HashSet::new();
    note_items(String::new(), &serde_json::to_value(items)?, &mut found);
    Ok(found)
}

fn note_items(place: String, value: &Value, found: &mut HashSet<TierItem>) {
    let mut note = |place: String, content: &Value| {
        found.insert(TierItem {
            place,
            content: content.to_string(),
        });
    };
    match value {
        // An undeclared field reads as null; a system setting is declared by its key.
        Value::Null if !place.starts_with("system.") => {}
        Value::Object(fields) => {
            for (key, field) in fields {
                let inner = if place.is_empty() {
                    key.clone()
                } else {
                    format!("{place}.{key}")
                };
                note_items(inner, field, found);
            }
        }
        Value::Array(entries) => {
            for entry in entries {
                note(place.clone(), entry);
            }
        }
        scalar => note(place, scalar),
    }
}
