//! CRD spec types for the cfgd operator.
//!
//! The spec types, their `schemars` schemas, and the cross-field `validate()`
//! impls live in the `cfgd-crd` crate so that `cfgd-core` and the CLI can share
//! one schema/validation source with the operator. They are re-exported here so
//! every existing `crate::crds::*` consumer (controllers, webhook, gateway,
//! `gen_crds`) keeps its import paths unchanged.

pub use cfgd_crd::*;

/// Write the name of each drifted setting in `fields` without the credentials of
/// a URL in it. `driftDetails` is a list keyed by `field`, so settings that
/// differ in their credentials alone are numbered apart.
pub(crate) fn show_drift_fields(mut fields: Vec<&mut String>) {
    let written: Vec<String> = fields.iter().map(|field| field.to_string()).collect();
    let names = cfgd_core::display_url_names(written.iter().map(String::as_str));
    for (field, written) in fields.iter_mut().zip(&written) {
        field.clone_from(&names[written.as_str()]);
    }
}
