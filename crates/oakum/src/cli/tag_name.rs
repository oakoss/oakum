//! The tag a package version is cut under: the `tag-format` template, what it
//! renders, and whether that reads back as the same package and version.
//! `release` writes these names; `check`, `status` and `version` name them in
//! advice.

use semver::Version;
use serde_json::json;

use oakum::config::{DEFAULT_MULTI_TAG_FORMAT, DEFAULT_SINGLE_TAG_FORMAT};

use super::config::{tag_managed_ids, LoadedConfig};
use super::preconditions::PendingRelease;
use super::repository;
use super::template::load_template_body;
use super::CliError;

/// The shape written when `tag-format` is unset. Bare vs package-prefixed
/// follows the tag-managed set (ADR-0030): unmanaged members do not force a
/// prefixed write shape.
pub(super) const fn default_tag_template(managed_count: usize) -> &'static str {
    if managed_count <= 1 {
        DEFAULT_SINGLE_TAG_FORMAT
    } else {
        DEFAULT_MULTI_TAG_FORMAT
    }
}

pub(super) fn tag_template_for(
    repo: &repository::Repository,
    config: &LoadedConfig,
    managed_count: usize,
) -> Result<String, CliError> {
    let default = default_tag_template(managed_count);
    match config.tag_format() {
        Some(source) => load_template_body(repo.dir(), repo.path(), source),
        None => Ok(default.to_owned()),
    }
}

/// The tag `release` would cut for a package at `version`, for advice that
/// names it; `None` when `tag-format` does not render, or renders a tag that
/// would not read back as that package's version, which no advice should ask
/// anyone to create.
pub(super) fn tag_namer<'a>(
    repo: &repository::Repository,
    config: &LoadedConfig,
    workspace: &'a oakum::plan::Workspace,
) -> impl Fn(&oakum::plan::PackageId, &Version) -> Option<String> + 'a {
    let bare_candidates = tag_managed_ids(workspace, config);
    let template = tag_template_for(repo, config, bare_candidates.len()).ok();
    move |id, version| {
        let name = render_tag_for(template.as_deref()?, &id.name, version).ok()?;
        let item = PendingRelease::new(id.clone(), version.clone());
        readable_for_package(workspace, &item, &name, |id| bare_candidates.contains(id)).ok()?;
        Some(name)
    }
}

/// The variables `tag-format` renders with. Extracted so the schema guard in
/// this file's tests reads the context the renderer actually passes: against a
/// second hand-written literal it compared one list to another, and a field
/// added here left the guard green (measured).
fn tag_context(package: &str, version: &Version) -> serde_json::Value {
    json!({
        "package": package,
        "version": version.to_string(),
    })
}

pub(super) fn render_tag_for(
    template: &str,
    package: &str,
    version: &Version,
) -> Result<String, CliError> {
    let rendered = oakum::template::render("tag-format", template, tag_context(package, version))
        .map_err(|err| CliError::new(err.to_string()))?;
    let rendered = rendered.trim();
    if rendered.is_empty() {
        return Err(CliError::new("tag-format rendered an empty string"));
    }
    if rendered.chars().any(char::is_whitespace) {
        return Err(CliError::new(format!(
            "tag-format rendered whitespace: {rendered:?}"
        )));
    }
    Ok(rendered.to_owned())
}

pub(super) fn readable_for_package(
    workspace: &oakum::plan::Workspace,
    item: &PendingRelease,
    name: &str,
    bare_candidate: impl Fn(&oakum::plan::PackageId) -> bool,
) -> Result<(), CliError> {
    match oakum::tags::resolve_commit_tags(&[name], workspace, bare_candidate) {
        Ok(map) => match map.get(item.id()) {
            Some(version)
                if oakum::tags::without_build(version)
                    == oakum::tags::without_build(item.version()) =>
            {
                Ok(())
            }
            Some(version) => Err(CliError::new(format!(
                "tag-format rendered `{name}` as {} {version}, not {} {}",
                item.id().name,
                item.id().name,
                item.version()
            ))),
            None => Err(CliError::new(format!(
                "tag-format rendered `{name}`, which is not a readable tag for {}",
                item.id().name
            ))),
        },
        Err(_) => Err(CliError::new(format!(
            "tag-format rendered `{name}`, which later check would treat as leftover"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use semver::Version;

    /// The reporter wrote `{{ name }}`, and found `package` only by reading
    /// this file. The schema now names both variables; this is what keeps that
    /// list honest when the context changes.
    #[test]
    fn the_schema_names_every_variable_tag_format_renders_with() {
        crate::cli::schema_names_every_variable(
            "tag-format",
            super::tag_context("demo", &Version::new(1, 2, 3)),
        );
    }
}
