//! `package.json` `workspaces` globs, matched against a directory's path below
//! the workspace root split at `/`, as each package manager matches them.

use crate::discover::DiscoverError;
use crate::plan::JsLock;

/// Whose rules a `workspaces` list follows where npm and Yarn differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Npm,
    YarnBerry,
    YarnClassic,
}

/// What a leading `!` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Negation {
    Ignored,
    Excludes,
    /// map-workspaces' `appendNegatedPatterns`: each pattern's text is read
    /// as a path; a pattern lifts an earlier exclusion that matches it, and an
    /// exclusion left standing drops every pattern it matches.
    NpmOrdered,
}

/// Which directory above a package is its workspace root (measured).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RootChoice {
    /// npm: the nearest listing above that lists the package, else none.
    NearestListing,
    /// Berry: the nearest `yarn.lock`, else the outermost `package.json`.
    Project,
    /// Classic: the nearest listing, which must list the package.
    Nearest,
}

/// How a member reached through a link is named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Spelling {
    RealPath,
    LinkPath,
}

/// Where the managers differ, each row measured on npm 11, Yarn 4.5.0 and
/// Yarn 1.22.22.
#[derive(Debug, Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each field is one difference measured on its own"
)]
pub(super) struct Rules {
    pub(super) negation: Negation,
    /// `\` read as `/`, leading `/`s dropped, and `!!` accepted.
    pub(super) npm_spellings: bool,
    /// `**` carries on through a directory link (fast-glob).
    pub(super) deep_through_links: bool,
    /// A wildcard pattern's base directory is never a member.
    pub(super) skips_base: bool,
    /// A pattern that names `node_modules` reaches nothing.
    pub(super) skips_named_node_modules: bool,
    pub(super) spelling: Spelling,
    /// A member's own `workspaces` lists more members.
    pub(super) nested: bool,
    /// An exclusion with no wildcard but a trailing `**` prunes a pattern's
    /// walk below its base.
    pub(super) prunes: bool,
    pub(super) root: RootChoice,
    /// A workspace root's `private` must be truthy.
    pub(super) requires_private_root: bool,
}

impl Dialect {
    pub(super) const fn lock(self) -> JsLock {
        match self {
            Self::Npm => JsLock::Npm,
            Self::YarnBerry => JsLock::YarnBerry,
            Self::YarnClassic => JsLock::YarnClassic,
        }
    }

    pub(super) const fn rules(self) -> Rules {
        match self {
            Self::Npm => Rules {
                negation: Negation::NpmOrdered,
                npm_spellings: true,
                deep_through_links: false,
                skips_base: false,
                skips_named_node_modules: true,
                spelling: Spelling::RealPath,
                nested: false,
                prunes: false,
                root: RootChoice::NearestListing,
                requires_private_root: false,
            },
            Self::YarnBerry => Rules {
                negation: Negation::Excludes,
                npm_spellings: false,
                deep_through_links: true,
                skips_base: true,
                skips_named_node_modules: false,
                spelling: Spelling::LinkPath,
                nested: true,
                prunes: true,
                root: RootChoice::Project,
                requires_private_root: false,
            },
            Self::YarnClassic => Rules {
                negation: Negation::Ignored,
                npm_spellings: false,
                deep_through_links: false,
                skips_base: false,
                skips_named_node_modules: false,
                spelling: Spelling::LinkPath,
                nested: false,
                prunes: false,
                root: RootChoice::Nearest,
                requires_private_root: true,
            },
        }
    }
}

#[derive(Debug)]
pub(super) enum Token {
    Literal(char),
    /// `*`: any run of characters within one name.
    Star,
    /// `?`: one character within one name.
    One,
}

#[derive(Debug)]
pub(super) enum Segment {
    /// `**`: any number of names, none starting with `.`.
    Deep,
    Name(Vec<Token>),
}

#[derive(Debug)]
pub(super) struct Glob(Vec<Segment>);

impl Glob {
    /// `text` with any leading `./` and trailing `/` already removed.
    fn parse(entry: &str, text: &str) -> Result<Self, DiscoverError> {
        let refuse = |what: &'static str| DiscoverError::WorkspacesGlob {
            entry: entry.to_owned(),
            what,
        };
        if text.is_empty() {
            return Err(refuse("an empty pattern"));
        }
        if text.starts_with('/') || text.as_bytes().get(1) == Some(&b':') {
            return Err(refuse("an absolute path"));
        }
        if let Some(found) = text.chars().find(|c| "[]{}()\\!".contains(*c)) {
            return Err(refuse(match found {
                '[' | ']' => "a character class (`[...]`)",
                '{' | '}' => "brace expansion (`{...}`)",
                '(' | ')' => "an extended glob (`(...)`)",
                '\\' => "a backslash",
                _ => "a `!` after the start",
            }));
        }
        text.split('/')
            .map(|name| match name {
                "" => Err(refuse("an empty path segment (`//`)")),
                ".." => Err(refuse("a `..` segment")),
                "." => Err(refuse("a `.` segment")),
                "**" => Ok(Segment::Deep),
                _ if name.contains("**") => Err(refuse("`**` inside a name")),
                // A literal segment is joined to the walk's directory, where
                // a Windows drive (`D:`) would replace it.
                _ if !name.contains(['*', '?']) && !is_one_name(name) => {
                    Err(refuse("a drive or root inside the path"))
                }
                _ => Ok(Segment::Name(
                    name.chars()
                        .map(|c| match c {
                            '*' => Token::Star,
                            '?' => Token::One,
                            c => Token::Literal(c),
                        })
                        .collect(),
                )),
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    fn matches(&self, path: &[&str]) -> bool {
        segments_match(&self.0, path)
    }

    pub(super) fn segments(&self) -> &[Segment] {
        &self.0
    }

    /// How many leading segments have no wildcard: the directory a glob
    /// library starts its walk from.
    pub(super) fn base_len(&self) -> usize {
        self.0
            .iter()
            .take_while(|segment| segment.literal().is_some())
            .count()
    }

    fn has_wildcard(&self) -> bool {
        self.base_len() < self.0.len()
    }
}

impl Segment {
    /// The name this segment matches when it has no wildcard.
    pub(super) fn literal(&self) -> Option<String> {
        match self {
            Self::Deep => None,
            Self::Name(tokens) => tokens
                .iter()
                .map(|token| match token {
                    Token::Literal(c) => Some(*c),
                    Token::Star | Token::One => None,
                })
                .collect(),
        }
    }

    /// Whether a wildcard segment matches `name`.
    pub(super) fn matches_name(&self, name: &str) -> bool {
        match self {
            Self::Deep => !name.starts_with('.'),
            Self::Name(tokens) => name_matches(tokens, name),
        }
    }
}

/// Whether `name` is one plain path component on this platform.
fn is_one_name(name: &str) -> bool {
    let mut components = std::path::Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

fn segments_match(segments: &[Segment], path: &[&str]) -> bool {
    match (segments.split_first(), path.split_first()) {
        (_, None) => segments
            .iter()
            .all(|segment| matches!(segment, Segment::Deep)),
        (None, Some(_)) => false,
        (Some((Segment::Deep, rest)), Some((name, deeper))) => {
            segments_match(rest, path)
                || (!name.starts_with('.') && segments_match(segments, deeper))
        }
        (Some((Segment::Name(tokens), rest)), Some((name, deeper))) => {
            name_matches(tokens, name) && segments_match(rest, deeper)
        }
    }
}

/// A wildcard never matches a leading `.`, as minimatch's `dot: false`.
fn name_matches(tokens: &[Token], name: &str) -> bool {
    let chars: Vec<char> = name.chars().collect();
    if chars.first() == Some(&'.') && !matches!(tokens.first(), Some(Token::Literal('.'))) {
        return false;
    }
    tokens_match(tokens, &chars)
}

fn tokens_match(tokens: &[Token], chars: &[char]) -> bool {
    match tokens.split_first() {
        None => chars.is_empty(),
        Some((Token::Star, rest)) => {
            (0..=chars.len()).any(|skip| tokens_match(rest, &chars[skip..]))
        }
        Some((Token::One, rest)) => !chars.is_empty() && tokens_match(rest, &chars[1..]),
        Some((Token::Literal(c), rest)) => {
            chars.first() == Some(c) && tokens_match(rest, &chars[1..])
        }
    }
}

/// A `workspaces` list read by one package manager's rules.
#[derive(Debug)]
pub(in crate::discover) struct Workspaces {
    rules: Rules,
    include: Vec<(String, Glob)>,
    exclude: Vec<Glob>,
}

/// An entry's pattern text and whether it excludes, in `rules`' spelling.
fn normalize(entry: &str, rules: Rules) -> Result<(bool, String), DiscoverError> {
    let bangs = entry.len() - entry.trim_start_matches('!').len();
    if bangs > 1 && !rules.npm_spellings {
        return Err(DiscoverError::WorkspacesGlob {
            entry: entry.to_owned(),
            what: "more than one leading `!`",
        });
    }
    let text = if rules.npm_spellings {
        let text = entry[bangs..].replace('\\', "/");
        let text = text
            .strip_prefix('.')
            .filter(|rest| rest.starts_with('/'))
            .unwrap_or(text.as_str());
        text.trim_start_matches('/').to_owned()
    } else {
        let text = &entry[bangs..];
        text.strip_prefix("./").unwrap_or(text).to_owned()
    };
    let text = text.strip_suffix('/').map_or(text.clone(), str::to_owned);
    Ok((bangs % 2 == 1, text))
}

impl Workspaces {
    pub(in crate::discover) fn parse(
        entries: &[String],
        dialect: Dialect,
    ) -> Result<Self, DiscoverError> {
        let rules = dialect.rules();
        let mut include = Vec::new();
        let mut exclude: Vec<Glob> = Vec::new();
        for entry in entries {
            let (negated, text) = normalize(entry, rules)?;
            let glob = Glob::parse(entry, &text)?;
            if negated {
                if rules.negation != Negation::Ignored {
                    exclude.push(glob);
                }
                continue;
            }
            if rules.negation == Negation::NpmOrdered {
                let path: Vec<&str> = text.split('/').collect();
                exclude.retain(|excluded| !excluded.matches(&path));
            }
            include.push((text, glob));
        }
        if rules.negation == Negation::NpmOrdered {
            include.retain(|(text, _)| {
                let path: Vec<&str> = text.split('/').collect();
                !exclude.iter().any(|excluded| excluded.matches(&path))
            });
        }
        Ok(Self {
            rules,
            include,
            exclude,
        })
    }

    pub(in crate::discover) fn rules(&self) -> Rules {
        self.rules
    }

    /// Whether `pattern`'s walk lists the directory `depth` names below the
    /// workspace root: never the root itself, nor, under `skips_base`, a
    /// wildcard pattern's base.
    pub(in crate::discover) fn lists_at(&self, pattern: &Glob, depth: usize) -> bool {
        depth > 0
            && !(self.rules.skips_base && pattern.has_wildcard() && depth <= pattern.base_len())
    }

    /// The patterns each manager expands, one walk apiece.
    pub(in crate::discover) fn includes(&self) -> impl Iterator<Item = &Glob> {
        self.include.iter().map(|(_, glob)| glob)
    }

    /// Whether an exclusion matches the directory at `path` itself.
    pub(in crate::discover) fn excludes(&self, path: &[&str]) -> bool {
        self.exclude.iter().any(|glob| glob.matches(path))
    }

    pub(in crate::discover) fn prunes(&self, pattern: &Glob, path: &[&str]) -> bool {
        self.rules.prunes
            && path.len() > pattern.base_len()
            && self.exclude.iter().any(|glob| {
                let base = glob.base_len();
                let subtree = match &glob.0[base..] {
                    [] => true,
                    [Segment::Deep] => base > 0,
                    _ => false,
                };
                subtree && segments_match(&glob.0[..base], path)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Dialect, Workspaces};
    use crate::discover::DiscoverError;

    const ALL: [Dialect; 3] = [Dialect::Npm, Dialect::YarnBerry, Dialect::YarnClassic];

    /// Leaves out what the walk adds on top: links, Berry's base and pruning.
    fn selects(workspaces: &Workspaces, path: &[&str]) -> bool {
        workspaces.includes().any(|glob| glob.matches(path)) && !workspaces.excludes(path)
    }

    fn listed(entries: &[&str], dialect: Dialect, path: &str) -> bool {
        let entries: Vec<String> = entries.iter().map(|entry| (*entry).to_owned()).collect();
        let workspaces = Workspaces::parse(&entries, dialect).expect("parses");
        selects(&workspaces, &path.split('/').collect::<Vec<_>>())
    }

    #[test]
    fn wildcards_match_as_every_manager_matches_them() {
        let cases: &[(&[&str], &str, bool)] = &[
            (&["packages/*"], "packages/a", true),
            (&["packages/*"], "packages/a/b", false),
            (&["packages/*"], "packages", false),
            (&["packages/*"], "packages/.hidden", false),
            (&["packages/.hidden"], "packages/.hidden", true),
            (&["packages/a*"], "packages/abc", true),
            (&["packages/a*"], "packages/ba", false),
            (&["packages/?"], "packages/a", true),
            (&["packages/?"], "packages/ab", false),
            (&["libs/**"], "libs/x", true),
            (&["libs/**"], "libs/deep/y", true),
            (&["libs/**"], "libs/.cache/y", false),
            (&["libs/**/y"], "libs/y", true),
            (&["libs/**/y"], "libs/a/b/y", true),
            (&["libs/**/y"], "libs/a/b/z", false),
            (&["./packages/*/"], "packages/a", true),
            (&["tools"], "tools", true),
            (&["tools"], "tools/a", false),
        ];
        for dialect in ALL {
            for (entries, path, want) in cases {
                assert_eq!(
                    listed(entries, dialect, path),
                    *want,
                    "{dialect:?} {entries:?} {path}"
                );
            }
        }
    }

    #[test]
    fn an_exclusion_follows_each_managers_rule() {
        let skip = "packages/skip";
        // Whether each manager lists `skip`.
        let cases: &[(&[&str], bool, bool, bool)] = &[
            (&["packages/*", "!packages/skip"], false, false, true),
            (&["!packages/skip", "packages/*"], false, false, true),
            (
                &["packages/*", "!packages/skip", "packages/skip"],
                true,
                false,
                true,
            ),
            (&["packages/skip", "!packages/*"], false, false, true),
        ];
        // npm drops `libs/**`, whose text `!libs/*` matches; Berry does not.
        let deep = &["libs/**".to_owned(), "!libs/*".to_owned()];
        for (dialect, want) in [(Dialect::Npm, false), (Dialect::YarnBerry, true)] {
            let workspaces = Workspaces::parse(deep, dialect).expect("parses");
            assert_eq!(
                selects(&workspaces, &["libs", "deep", "y"]),
                want,
                "{dialect:?}"
            );
        }
        for (entries, npm, berry, classic) in cases {
            for (dialect, want) in [
                (Dialect::Npm, npm),
                (Dialect::YarnBerry, berry),
                (Dialect::YarnClassic, classic),
            ] {
                assert_eq!(
                    listed(entries, dialect, skip),
                    *want,
                    "{dialect:?} {entries:?}"
                );
            }
        }
    }

    #[test]
    fn npm_reads_its_own_spellings_of_a_path() {
        for entry in ["/packages/*", "packages\\*", "!!packages/*"] {
            assert!(listed(&[entry], Dialect::Npm, "packages/a"), "{entry}");
        }
    }

    /// A drive inside a pattern would leave the repository on Windows; on
    /// Unix `D:` is a directory name like any other.
    #[test]
    fn a_drive_inside_a_pattern_is_refused_only_where_it_is_one() {
        let parsed = Workspaces::parse(&[String::from("packages/D:/x")], Dialect::Npm);
        if cfg!(windows) {
            assert!(
                matches!(&parsed, Err(DiscoverError::WorkspacesGlob { what, .. }) if what.contains("drive")),
                "{parsed:?}"
            );
        } else {
            assert!(parsed.is_ok(), "{parsed:?}");
        }
    }

    #[test]
    fn syntax_oakum_does_not_match_is_refused_by_name() {
        let cases = [
            ("packages/[ab]", "character class"),
            ("packages/{a,b}", "brace expansion"),
            ("packages/@(a|b)", "extended glob"),
            ("packages/a\\b", "backslash"),
            ("packages/!a", "`!` after the start"),
            ("/packages/*", "absolute path"),
            ("C:/packages/*", "absolute path"),
            ("../packages/*", "`..` segment"),
            ("packages//a", "empty path segment"),
            ("packages/./a", "`.` segment"),
            ("packages/a]", "character class"),
            ("packages/a}", "brace expansion"),
            ("packages/a)", "extended glob"),
            ("packages/a**", "`**` inside a name"),
            ("", "empty pattern"),
            ("!!packages/*", "more than one leading `!`"),
        ];
        for dialect in [Dialect::YarnBerry, Dialect::YarnClassic] {
            for (entry, what) in cases {
                let err = Workspaces::parse(&[entry.to_owned()], dialect).expect_err(entry);
                assert!(
                    matches!(&err, DiscoverError::WorkspacesGlob { what: said, .. } if said.contains(what)),
                    "{dialect:?} {entry}: {err}"
                );
            }
        }
    }
}
