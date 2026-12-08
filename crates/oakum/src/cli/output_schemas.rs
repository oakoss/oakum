//! The committed JSON Schemas of `status --json` and `check --json`, derived
//! from the types that write them (ADR-0016, amended 2026-12-04). Tests only:
//! the `schema` feature that derives them is on in test builds alone.

use std::path::{Path, PathBuf};

use schemars::{generate::SchemaSettings, JsonSchema};
use serde_json::Value;

use super::check_report::{self, CheckReport};
use oakum::state::{self, ReleaseState};

/// Where the published schemas live, so their `$id`s resolve.
const ID_BASE: &str = "https://raw.githubusercontent.com/oakoss/oakum/main/crates/oakum/schemas";

/// Set to rewrite a stale schema file instead of failing.
const WRITE: &str = "OAKUM_WRITE_SCHEMAS";

struct Document {
    stem: &'static str,
    version: u32,
    generate: fn(&str, u32) -> String,
}

const DOCUMENTS: [Document; 2] = [
    Document {
        stem: "release-state",
        version: state::SCHEMA_VERSION,
        generate: generate::<ReleaseState>,
    },
    Document {
        stem: "check-report",
        version: check_report::SCHEMA_VERSION,
        generate: generate::<CheckReport>,
    },
];

fn schemas_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas")
}

fn file_name(stem: &str, version: u32) -> String {
    format!("{stem}.v{version}.json")
}

/// The schema of what `T` serializes, pinned to `version`. Doc comments are
/// dropped: they are written for maintainers, and keeping them would rewrite a
/// published file whenever one is edited.
fn generate<T: JsonSchema>(stem: &str, version: u32) -> String {
    let mut generator = SchemaSettings::draft2020_12()
        .for_serialize()
        .into_generator();
    let mut schema = generator.root_schema_for::<T>().to_value();
    drop_descriptions(&mut schema);
    absent_is_not_null(&mut schema);
    let root = schema.as_object_mut().expect("a root schema is an object");
    root.insert(
        "$id".into(),
        format!("{ID_BASE}/{}", file_name(stem, version)).into(),
    );
    root["properties"]["schema_version"] = serde_json::json!({ "const": version });
    let mut text = serde_json::to_string_pretty(&schema).expect("a schema serializes");
    text.push('\n');
    text
}

/// Only a string under `description` is a description; an object there would
/// be a property of that name.
fn drop_descriptions(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if map.get("description").is_some_and(Value::is_string) {
                map.remove("description");
            }
            map.values_mut().for_each(drop_descriptions);
        }
        Value::Array(items) => items.iter_mut().for_each(drop_descriptions),
        _ => {}
    }
}

/// A property outside `required` is an `Option` serde skips when `None`, so
/// oakum leaves the key out and never writes `null`, which schemars still
/// allows. Absent and `null` would otherwise read as one answer.
fn absent_is_not_null(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let required: Vec<Value> = map
                .get("required")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if let Some(Value::Object(properties)) = map.get_mut("properties") {
                for (name, property) in properties.iter_mut() {
                    if required.contains(&Value::String(name.clone())) {
                        continue;
                    }
                    if let Some(Value::Array(types)) = property.get_mut("type") {
                        types.retain(|kind| kind != "null");
                        if let [only] = types.as_slice() {
                            property["type"] = only.clone();
                        }
                    }
                }
            }
            map.values_mut().for_each(absent_is_not_null);
        }
        Value::Array(items) => items.iter_mut().for_each(absent_is_not_null),
        _ => {}
    }
}

#[test]
fn each_committed_schema_is_what_its_type_generates() {
    let write = std::env::var_os(WRITE).is_some_and(|value| value == "1");
    for document in &DOCUMENTS {
        let path = schemas_dir().join(file_name(document.stem, document.version));
        let generated = (document.generate)(document.stem, document.version);
        let on_disk = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => panic!("{}: {err}", path.display()),
        };
        if on_disk == generated {
            continue;
        }
        if write {
            std::fs::create_dir_all(schemas_dir())
                .unwrap_or_else(|err| panic!("{}: {err}", schemas_dir().display()));
            std::fs::write(&path, &generated)
                .unwrap_or_else(|err| panic!("{}: {err}", path.display()));
            continue;
        }
        panic!(
            "{} is stale; regenerate it with `{WRITE}=1 cargo test -p oakum --bin oakum output_schemas`",
            path.display()
        );
    }
}

/// A consumer holding an older document needs its schema, so a version bump
/// adds a file and keeps the ones before it. The current version's file is the
/// golden test's, which may be writing it.
#[test]
fn every_schema_version_stays_published() {
    for document in &DOCUMENTS {
        for version in 1..document.version {
            let path = schemas_dir().join(file_name(document.stem, version));
            assert!(path.is_file(), "{} is missing", path.display());
        }
    }
}

/// Every variant of `$ty`, in an array the `match` keeps complete: a new
/// variant fails to compile here until it is listed.
macro_rules! every {
    ($ty:ident: $($variant:ident),+ $(,)?) => {{
        let all = [$($ty::$variant),+];
        for value in &all {
            match value {
                $($ty::$variant)|+ => {}
            }
        }
        all
    }};
}

/// Holds each value to its `$def` in `document`'s schema. Generated rather than
/// read from disk, so regeneration never races it; the golden test holds the
/// committed file equal to what this generates.
fn each_value_fits<T: serde::Serialize>(document: &Document, def: &str, values: &[T]) {
    let file = file_name(document.stem, document.version);
    let committed: Value =
        serde_json::from_str(&(document.generate)(document.stem, document.version))
            .expect("a schema is JSON");
    let schema = serde_json::json!({
        "$schema": committed["$schema"],
        "$defs": committed["$defs"],
        "$ref": format!("#/$defs/{def}"),
    });
    let validator =
        jsonschema::validator_for(&schema).unwrap_or_else(|err| panic!("{file} {def}: {err}"));
    for value in values {
        let wire = serde_json::to_value(value).expect("a value serializes");
        assert!(
            validator.is_valid(&wire),
            "{file} {def} refuses {wire}, which oakum writes"
        );
    }
}

/// The integration tests' documents reach only the values their fixtures
/// produce, so a value no fixture produces is held to the schema here.
#[test]
fn every_enum_value_fits_its_committed_schema() {
    use super::check_report::LookOutcome;
    use oakum::state::{
        BlockedReason, BumpName, CoverageLook, EcosystemName, RenderTarget, RetiredLook,
        UnlinkedLook,
    };

    let [state, report] = &DOCUMENTS;
    let blocked =
        every!(BlockedReason: HandSet, Template, Manifest, ExtraFile, Lockfile, Changelog);
    each_value_fits(state, "BlockedReason", &blocked);
    let bumps = every!(BumpName: Patch, Minor, Major);
    each_value_fits(state, "BumpName", &bumps);
    each_value_fits(report, "BumpName", &bumps);
    let ecosystems = every!(EcosystemName: Cargo, Npm);
    each_value_fits(state, "EcosystemName", &ecosystems);
    each_value_fits(report, "EcosystemName", &ecosystems);
    let targets = every!(RenderTarget: Status, Changelog, GithubRelease, Comment, Summary);
    each_value_fits(state, "RenderTarget", &targets);
    each_value_fits(
        state,
        "CoverageLook",
        &every!(CoverageLook: Ran, Failed, NotAsked),
    );
    each_value_fits(
        state,
        "RetiredLook",
        &every!(RetiredLook: Ran, Failed, NotAsked),
    );
    each_value_fits(
        state,
        "UnlinkedLook",
        &every!(UnlinkedLook: Ran, Failed, NotAsked),
    );
    let outcomes = every!(LookOutcome: Ok, Reported, Unverified, Error, NotAsked);
    each_value_fits(report, "LookOutcome", &outcomes);
}
