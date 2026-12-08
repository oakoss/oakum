//! Real `status --json` and `check --json` output, held to the committed
//! schemas. A derived schema and the wire part where `#[serde(flatten)]` and
//! custom serializers are involved (ADR-0016), so the helpers that parse those
//! documents in other tests validate every one they read.
//!
//! The published schemas leave unknown fields open (`okm-43bg`), so an emitted
//! field a schema omits would still validate. Each is checked here against a
//! copy that refuses unevaluated properties.

use std::sync::OnceLock;

use jsonschema::Validator;
use serde_json::Value;

/// Parse `text` as a `status --json` document and check it against its schema.
pub fn release_state(text: &str) -> Value {
    static VALIDATOR: OnceLock<Validator> = OnceLock::new();
    checked(
        text,
        "",
        VALIDATOR.get_or_init(|| strict("release-state.v1.json")),
    )
}

/// Parse `text` as a `check --json` document and check it against its schema.
pub fn check_report(text: &str) -> Value {
    check_report_beside(text, "")
}

/// [`check_report`] for a run whose `stderr` the caller holds: a run that
/// crashed or refused writes no document, and its stderr says why.
pub fn check_report_beside(text: &str, stderr: &str) -> Value {
    static VALIDATOR: OnceLock<Validator> = OnceLock::new();
    checked(
        text,
        stderr,
        VALIDATOR.get_or_init(|| strict("check-report.v1.json")),
    )
}

fn checked(text: &str, stderr: &str, validator: &Validator) -> Value {
    let document: Value =
        serde_json::from_str(text).unwrap_or_else(|err| panic!("{err}: {text}\n{stderr}"));
    let errors: Vec<String> = validator
        .iter_errors(&document)
        .map(|error| format!("{} at {}", error, error.instance_path()))
        .collect();
    assert!(
        errors.is_empty(),
        "the document breaks its schema:\n{}\n{text}",
        errors.join("\n")
    );
    document
}

pub fn strict(file: &str) -> Validator {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("schemas")
        .join(file);
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    let mut schema: Value = serde_json::from_str(&text).expect("a schema is JSON");
    refuse_unevaluated(&mut schema);
    jsonschema::validator_for(&schema).unwrap_or_else(|err| panic!("{file}: {err}"))
}

/// Every object schema refuses a property it does not name, walking only the
/// keywords whose values are schemas, so a property map is never mistaken for
/// one.
fn refuse_unevaluated(schema: &mut Value) {
    let Some(map) = schema.as_object_mut() else {
        return;
    };
    if map.contains_key("properties") {
        map.insert("unevaluatedProperties".into(), false.into());
    }
    for keyword in ["properties", "$defs", "patternProperties"] {
        if let Some(Value::Object(children)) = map.get_mut(keyword) {
            children.values_mut().for_each(refuse_unevaluated);
        }
    }
    for keyword in ["oneOf", "anyOf", "allOf", "prefixItems"] {
        if let Some(Value::Array(children)) = map.get_mut(keyword) {
            children.iter_mut().for_each(refuse_unevaluated);
        }
    }
    // Not `not` or `if`: tightening a schema there loosens the one around it.
    for keyword in ["items", "additionalProperties", "then", "else"] {
        if let Some(child) = map.get_mut(keyword) {
            refuse_unevaluated(child);
        }
    }
}
