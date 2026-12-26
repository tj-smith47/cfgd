//! Where in its text a document with merge keys (`<<`) holds the value an error
//! about the merged document names.

use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_yaml::Value;

use super::strict::MERGE_KEY;

/// One step from a value of the document to one inside it.
enum Step {
    Key(String),
    Item(usize),
}

/// `error`, raised by the merged document written out as text, with the line and
/// column of that text replaced by those the value has in `yaml`. An error whose
/// value `yaml` does not show keeps its path and states no line.
pub(super) fn locate_error(yaml: &str, as_written: &Value, error: &serde_yaml::Error) -> String {
    let message = error.to_string();
    let message = match error.location() {
        Some(at) => {
            let position = format!(" at line {} column {}", at.line(), at.column());
            message.strip_suffix(&position).unwrap_or(&message)
        }
        None => &message,
    };
    // Every step below the root is written with its own separator.
    let steps = steps_to(as_written, &format!(".{message}"));
    let found = steps
        .and_then(|steps| {
            At(&steps)
                .deserialize(serde_yaml::Deserializer::from_str(yaml))
                .err()
        })
        .and_then(|e| e.location());
    match found {
        Some(at) => format!("{message} at line {} column {}", at.line(), at.column()),
        None => message.to_string(),
    }
}

/// The steps through `value` that `text`, a path followed by `: ` and a message,
/// names. A key may hold any character, so each is matched whole. A mapping's own
/// field wins over a merged one, and an earlier merged mapping over a later one.
fn steps_to(value: &Value, text: &str) -> Option<Vec<Step>> {
    if text.starts_with(": ") {
        return Some(Vec::new());
    }
    let then = |step: Step, rest: Option<Vec<Step>>| {
        rest.map(|mut steps| {
            steps.insert(0, step);
            steps
        })
    };
    match value {
        Value::Sequence(items) => {
            let (index, rest) = text.strip_prefix('[')?.split_once(']')?;
            let index = index.parse().ok()?;
            then(Step::Item(index), steps_to(items.get(index)?, rest))
        }
        Value::Mapping(fields) => {
            let field = text.strip_prefix('.')?;
            let own = fields.iter().find_map(|(key, held)| {
                let key = key.as_str().filter(|key| *key != MERGE_KEY)?;
                let rest = field.strip_prefix(key)?;
                then(Step::Key(key.to_string()), steps_to(held, rest))
            });
            own.or_else(|| {
                let merged = fields.get(MERGE_KEY)?;
                let steps = match merged {
                    Value::Sequence(items) => items
                        .iter()
                        .enumerate()
                        .find_map(|(index, item)| then(Step::Item(index), steps_to(item, text))),
                    _ => steps_to(merged, text),
                };
                then(Step::Key(MERGE_KEY.to_string()), steps)
            })
        }
        _ => None,
    }
}

/// Follows the steps and refuses the value they end on, because the parser states
/// a position only with an error.
struct At<'a>(&'a [Step]);

impl<'de> DeserializeSeed<'de> for At<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for At<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a value to step into")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let Some((Step::Item(index), rest)) = self.0.split_first() else {
            return Err(serde::de::Error::custom("found"));
        };
        for _ in 0..*index {
            seq.next_element::<IgnoredAny>()?;
        }
        seq.next_element_seed(At(rest))?;
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let Some((Step::Key(name), rest)) = self.0.split_first() else {
            return Err(serde::de::Error::custom("found"));
        };
        while let Some(key) = map.next_key::<Value>()? {
            if key.as_str() == Some(name) {
                map.next_value_seed(At(rest))?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}
