//! What pnpm installed for an importer's dependency, as the lockfile records
//! it: the answer to "linked or fetched", after every override, setting and
//! hook pnpm applied, so none of them is re-derived here.

use super::super::Installed;
use super::{fields, read_model, Found, Importer, IMPORTER_SECTIONS};

/// How the lockfile `text` resolves each `(importer, key)`, `key` as the
/// manifest declares it. pnpm records a declaration in one section, whichever
/// wins, so every section is read.
///
/// # Errors
///
/// The lockfile, or an entry asked about, is in a shape nobody measured.
pub fn pnpm_installed(text: &str, wanted: &[(&str, &str)]) -> Result<Vec<Installed>, String> {
    let (_, _, model) = read_model(text)?;
    if model.importers.is_none() {
        return Err(String::from(
            "the lockfile has no importers, which pnpm 9 and later write",
        ));
    }
    wanted
        .iter()
        .map(|&(importer, key)| {
            let importer = match model.importer(importer) {
                Found::Value(importer) => importer,
                Found::Absent => return Ok(Installed::Nothing),
                Found::Odd => return Err(format!("importer `{importer}` could not be read")),
            };
            Ok(match recorded(importer, key)? {
                None => Installed::Nothing,
                Some((_, version)) if is_local(version) => Installed::Local,
                Some(_) => Installed::Fetched,
            })
        })
        .collect()
}

/// The `(specifier, version)` the lockfile `text` records for `importer`'s
/// `key`, from whichever section holds it; `None` when no section does or
/// the importer is absent.
///
/// # Errors
///
/// The lockfile, or the entry, is in a shape nobody measured.
pub fn pnpm_recorded(
    text: &str,
    importer: &str,
    key: &str,
) -> Result<Option<(String, String)>, String> {
    let (_, _, model) = read_model(text)?;
    let importer = match model.importer(importer) {
        Found::Value(importer) => importer,
        Found::Absent => return Ok(None),
        Found::Odd => return Err(format!("importer `{importer}` could not be read")),
    };
    Ok(recorded(importer, key)?
        .map(|(specifier, version)| (specifier.to_owned(), version.to_owned())))
}

fn recorded<'a>(importer: &'a Importer, key: &str) -> Result<Option<(&'a str, &'a str)>, String> {
    for section in IMPORTER_SECTIONS {
        match importer.entry(section, key) {
            Found::Absent => {}
            Found::Odd => return Err(format!("`{section}` entry `{key}` could not be read")),
            Found::Value(entry) => {
                return fields(entry)
                    .map(Some)
                    .ok_or_else(|| format!("`{section}` entry `{key}` could not be read"));
            }
        }
    }
    Ok(None)
}

fn is_local(version: &str) -> bool {
    version.starts_with("link:") || version.starts_with("file:")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shapes pnpm 12.26.0 wrote for an `app` importer beside members named
    /// `is-number`, `is-odd` and `is-even`.
    const LOCK: &str = "lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false

importers:

  app:
    dependencies:
      is-number:
        specifier: ^7.0.0
        version: 7.0.0
      is-odd:
        specifier: workspace:*
        version: link:../libs/is-odd
      num:
        specifier: npm:is-number@^7.0.0
        version: is-number@7.0.0
      local:
        specifier: file:../vendor/local
        version: file:vendor/local
    devDependencies:
      is-even:
        specifier: ^1.0.0
        version: 1.0.0

  libs/is-number: {}
";

    #[test]
    fn reads_each_resolution() {
        let wanted = [
            ("app", "is-number"),
            ("app", "num"),
            ("app", "is-even"),
            ("app", "is-odd"),
            ("app", "local"),
            ("app", "absent"),
            ("libs/is-number", "is-odd"),
            ("gone", "is-number"),
        ];
        assert_eq!(
            pnpm_installed(LOCK, &wanted),
            Ok(vec![
                Installed::Fetched,
                Installed::Fetched,
                Installed::Fetched,
                Installed::Local,
                Installed::Local,
                Installed::Nothing,
                Installed::Nothing,
                Installed::Nothing,
            ])
        );
    }

    /// pnpm 12.26.0 wrote these keys bare for packages named `n`, `on`, `y`.
    #[test]
    fn a_key_yaml_1_1_reads_as_a_boolean_is_a_name() {
        let bare = LOCK.replace(
            "      num:\n",
            "      n:\n        specifier: ^10.0.0\n        version: 10.2.0\n      on:\n        specifier: link:../on\n        version: link:../on\n      y:\n",
        );
        assert_eq!(
            pnpm_installed(&bare, &[("app", "n"), ("app", "on"), ("app", "y")]),
            Ok(vec![
                Installed::Fetched,
                Installed::Local,
                Installed::Fetched,
            ])
        );
    }

    #[test]
    fn an_unread_entry_is_an_error_not_nothing() {
        let odd = LOCK.replace(
            "      is-number:\n        specifier: ^7.0.0\n        version: 7.0.0\n",
            "      is-number: [odd]\n",
        );
        assert_eq!(
            pnpm_installed(&odd, &[("app", "is-number")]),
            Err(String::from(
                "`dependencies` entry `is-number` could not be read"
            ))
        );
    }

    #[test]
    fn a_lockfile_without_importers_is_an_error() {
        assert!(pnpm_installed("lockfileVersion: '9.0'\n", &[("app", "x")]).is_err());
    }
}
