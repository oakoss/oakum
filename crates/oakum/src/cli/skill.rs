//! The agent skill, compiled in so every install prints the copy written for
//! its own version (ADR-0017).

use super::{deliver_block, CliError};

pub(super) const SKILL: &str = include_str!("../../skills/oakum/SKILL.md");

/// `oakum skill`: the skill on stdout, writing nothing.
pub(super) fn run() -> Result<(), CliError> {
    deliver_block(SKILL).map_err(|err| CliError::undelivered("the skill", &err))
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;
    use serde::Deserialize;

    use super::SKILL;
    use crate::cli::Cli;

    /// The skill's inline code spans: the text between each pair of backticks.
    fn code_spans() -> Vec<&'static str> {
        SKILL.split('`').skip(1).step_by(2).collect()
    }

    #[derive(Deserialize)]
    struct Frontmatter {
        name: String,
        description: String,
    }

    /// Intent's rules (`intent validate`): `name` is its directory's name, in
    /// lowercase letters, digits and hyphens, at most 64 characters, and
    /// `description` at most 1024 characters.
    #[test]
    fn frontmatter_meets_the_skill_format() {
        let yaml = SKILL
            .strip_prefix("---\n")
            .and_then(|rest| rest.split_once("\n---\n"))
            .map(|(yaml, _)| yaml)
            .expect("frontmatter");
        let front: Frontmatter = serde_saphyr::from_str(yaml).expect("frontmatter parses");
        assert_eq!(front.name, "oakum");
        assert!(front.name.len() <= 64);
        assert!(front
            .name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'));
        assert!(
            front.description.chars().count() <= 1024,
            "{}",
            front.description.chars().count()
        );
    }

    /// A command or flag the skill names that the binary lacks would send an
    /// agent to a usage error; a flag outside an `oakum <command>` span cannot
    /// be checked against its command. The `gh` span is skipped by its exact text,
    /// so any other `gh` flag is still refused.
    #[test]
    fn every_command_and_flag_the_skill_names_exists() {
        let cli = Cli::command();
        let mut named = 0;
        for span in code_spans() {
            if span == "gh release edit <tag> --latest" {
                continue;
            }
            let Some(invocation) = span.strip_prefix("oakum ") else {
                assert!(
                    !span.split_whitespace().any(|word| word.starts_with('-')),
                    "flag outside a command: `{span}`"
                );
                continue;
            };
            let mut words = invocation.split_whitespace();
            let name = words.next().expect("a command");
            let command = cli
                .find_subcommand(name)
                .unwrap_or_else(|| panic!("`oakum {name}` is not a command"));
            for word in words.filter(|word| word.starts_with('-')) {
                let found = if let Some(long) = word.strip_prefix("--") {
                    command
                        .get_arguments()
                        .any(|arg| arg.get_long() == Some(long))
                } else {
                    let short = word[1..].chars().next();
                    short.is_some() && command.get_arguments().any(|arg| arg.get_short() == short)
                };
                assert!(found, "`oakum {name}` has no `{word}`");
            }
            named += 1;
        }
        assert!(named > 0, "the skill names no command");
    }

    /// The status-field test checks only spans that start with `.`, so a
    /// list path written without it would go unchecked.
    #[test]
    fn every_json_path_starts_with_a_dot() {
        for span in code_spans().into_iter().filter(|span| span.contains("[]")) {
            assert!(
                span.starts_with('.'),
                "a JSON path without its `.`: `{span}`"
            );
        }
    }
}
