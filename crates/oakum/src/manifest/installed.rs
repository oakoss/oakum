/// How a lockfile resolves one workspace project's dependency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Installed {
    /// Nothing recorded, as for a peer not auto-installed.
    Nothing,
    /// A workspace project or a local directory.
    Local,
    Fetched,
}
