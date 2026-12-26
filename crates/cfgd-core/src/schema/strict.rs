//! The unknown-field check for a cluster resource.
//!
//! A CRD type accepts a field it does not declare, because Kubernetes refuses
//! `additionalProperties: false` in a structural schema. The API server reports
//! such a field all the same, so the check reads the kind's JSON schema.

use std::borrow::Cow;
use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, Error, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

use super::{SchemaCtx, array_item, definitions, resolve_ref};

/// The fields Kubernetes declares for an object's `metadata`.
const OBJECT_META_FIELDS: [&str; 15] = [
    "annotations",
    "creationTimestamp",
    "deletionGracePeriodSeconds",
    "deletionTimestamp",
    "finalizers",
    "generateName",
    "generation",
    "labels",
    "managedFields",
    "name",
    "namespace",
    "ownerReferences",
    "resourceVersion",
    "selfLink",
    "uid",
];

/// The key whose value, a mapping or a list of them, adds its fields to the
/// mapping it stands in.
pub(super) const MERGE_KEY: &str = "<<";

/// Refuse the first field of the resource `yaml` that neither Kubernetes nor
/// the `spec` schema declares. The error names the path, the line and the
/// fields accepted there, as `deny_unknown_fields` does for a local document.
pub(super) fn refuse_unknown_fields(yaml: &str, spec: &Value) -> Result<(), serde_yaml::Error> {
    let meta: serde_json::Map<String, Value> = OBJECT_META_FIELDS
        .iter()
        .map(|field| (field.to_string(), Value::Bool(true)))
        .collect();
    let document = serde_json::json!({"properties": {
        "apiVersion": true,
        "kind": true,
        "metadata": {"properties": meta},
        "spec": spec,
        "status": true,
    }});
    Declared {
        shapes: vec![Cow::Borrowed(&document)],
        ctx: SchemaCtx {
            root: spec,
            defs: definitions(spec),
        },
    }
    .deserialize(serde_yaml::Deserializer::from_str(yaml))
}

/// One node of the document, with every schema it may satisfy.
struct Declared<'a> {
    shapes: Vec<Cow<'a, Value>>,
    ctx: SchemaCtx<'a>,
}

impl<'a> Declared<'a> {
    fn child<'b>(&self, shapes: Vec<Value>) -> Declared<'b>
    where
        'a: 'b,
    {
        Declared {
            shapes: shapes.into_iter().map(Cow::Owned).collect(),
            ctx: self.ctx,
        }
    }

    /// Follow references and union members down to schemas that state a shape.
    fn expanded(mut self) -> Self {
        let mut pending = std::mem::take(&mut self.shapes);
        while let Some(shape) = pending.pop() {
            let shape = resolve_ref(&shape, self.ctx);
            for union in ["anyOf", "oneOf", "allOf"] {
                if let Some(members) = shape.get(union).and_then(Value::as_array) {
                    pending.extend(members.iter().cloned().map(Cow::Owned));
                }
            }
            self.shapes.push(Cow::Owned(shape));
        }
        self
    }

    /// The names a mapping here may hold, or `None` where any name is accepted.
    fn names(&self) -> Option<Vec<&str>> {
        let mut names: Vec<&str> = Vec::new();
        for shape in &self.shapes {
            if shape.get("additionalProperties").is_some() {
                return None;
            }
            if let Some(properties) = shape.get("properties").and_then(Value::as_object) {
                names.extend(properties.keys().map(String::as_str));
            }
        }
        (!names.is_empty()).then_some(names)
    }

    /// The schemas the value of `field` may satisfy. What a merge key adds is
    /// held to the schemas of the mapping itself, alone or in a list.
    fn field(&self, field: &str) -> Vec<Value> {
        if field == MERGE_KEY {
            let own = self.shapes.iter().map(|shape| shape.clone().into_owned());
            let listed = own.clone().map(|shape| serde_json::json!({"items": shape}));
            return own.chain(listed).collect();
        }
        self.shapes
            .iter()
            .filter_map(|shape| {
                shape
                    .get("properties")
                    .and_then(|properties| properties.get(field))
                    .or_else(|| shape.get("additionalProperties"))
            })
            .cloned()
            .collect()
    }

    fn items(&self) -> Vec<Value> {
        self.shapes
            .iter()
            .filter_map(|shape| array_item(shape))
            .cloned()
            .collect()
    }
}

impl<'de> DeserializeSeed<'de> for Declared<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self.expanded())
    }
}

impl<'de> Visitor<'de> for Declared<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a YAML value")
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element_seed(self.child(self.items()))?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let Some(names) = self.names() else {
            while let Some(key) = map.next_key::<serde_yaml::Value>()? {
                let schemas = self.field(key.as_str().unwrap_or_default());
                map.next_value_seed(self.child(schemas))?;
            }
            return Ok(());
        };
        while let Some(key) = map.next_key_seed(FieldName(&names))? {
            map.next_value_seed(self.child(self.field(&key)))?;
        }
        Ok(())
    }

    fn visit_enum<A: serde::de::EnumAccess<'de>>(self, tagged: A) -> Result<(), A::Error> {
        // A tagged value; the typed read that follows judges it.
        let (IgnoredAny, value) = tagged.variant()?;
        serde::de::VariantAccess::newtype_variant::<IgnoredAny>(value).map(|_| ())
    }
}

/// A mapping key that has to be one of the names.
struct FieldName<'a>(&'a [&'a str]);

impl<'de> DeserializeSeed<'de> for FieldName<'_> {
    type Value = String;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<String, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for FieldName<'_> {
    type Value = String;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a field name")
    }

    fn visit_str<E: Error>(self, key: &str) -> Result<String, E> {
        if key == MERGE_KEY || self.0.contains(&key) {
            return Ok(key.to_string());
        }
        Err(E::custom(format!(
            "unknown field `{key}`, expected one of `{}`",
            self.0.join("`, `")
        )))
    }
}
