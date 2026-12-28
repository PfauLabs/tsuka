//! `--since`: puts an earlier state of the project beside it and checks that too, to see which findings are new.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use tsuka::{Error, Options};

/// The commit where the work tree went apart from `revision`.
pub(crate) struct Base {
    pub(crate) revision: String,
    commit: String,
    /// The top of the repository, as git spells it and without links.
    top: PathBuf,
    real_top: PathBuf,
}

/// A temporary directory with the repository as it was, deleted on drop.
struct Older(PathBuf);

impl Drop for Older {
    fn drop(&mut self) {
        // Removes the links to packages of today, not what they point to.
        let _ = fs::remove_dir_all(&self.0); // Best effort: the report matters more than a leftover.
    }
}

impl Base {
    /// Looks up where `HEAD` of the repository around `root` left the history of `revision`.
    pub(crate) fn find(root: &Path, revision: &str) -> Result<Base, String> {
        let top = git(root, None, &["rev-parse", "--show-toplevel"])
            .map_err(|error| format!("--since needs a git repository: {error}"))?;
        let top = PathBuf::from(top);
        let commit = format!("{revision}^{{commit}}");
        git(&top, None, &["rev-parse", "--quiet", "--verify", "--end-of-options", &commit]).map_err(|_| {
            format!(
                "--since: there is no commit `{revision}` here; a shallow clone lacks it until it is fetched, with \
                 `fetch-depth: 0` of actions/checkout for example"
            )
        })?;
        let commit = git(&top, None, &["merge-base", "--end-of-options", revision, "HEAD"]).map_err(|_| {
            format!(
                "--since: `{revision}` and HEAD have no commit in common here; a shallow clone may lack it, and \
                 `git fetch --unshallow` gets it"
            )
        })?;
        let real_top = fs::canonicalize(&top).map_err(|error| format!("--since: {}: {error}", top.display()))?;
        Ok(Base { revision: revision.to_owned(), commit, top, real_top })
    }

    /// The fingerprints of the findings that the project in `root` had then, by the options of today: a rule that has
    /// just been turned on has old findings too.
    pub(crate) fn fingerprints(&self, root: &Path, options: &Options) -> Result<BTreeSet<String>, String> {
        let prefix = git(root, None, &["rev-parse", "--show-prefix"])?;
        let older = Older(temporary_directory().map_err(|error| error.to_string())?);
        // Where tsuka looks for the end of a repository, there is something to find.
        let index = older.0.join(".git");
        git(&self.top, Some(&index), &["read-tree", &self.commit])?;
        let to = format!("--prefix={}/", with_slashes(&older.0));
        git(&self.top, Some(&index), &["checkout-index", "--all", &to])?;
        let project = older.0.join(prefix);
        if !project.is_dir() {
            return Ok(BTreeSet::new());
        }
        self.lend_ignored(&older.0, &index)?;
        match tsuka::check(&project, options) {
            Ok(outcome) => Ok(outcome.findings.iter().map(tsuka::Finding::fingerprint).collect()),
            // The project was not there yet, or not in TypeScript.
            Err(Error::NoSourceFiles { .. } | Error::NoTypeScriptFiles { .. }) => Ok(BTreeSet::new()),
            Err(error) => {
                let error = without_directory(&error.to_string(), &older.0);
                Err(format!("the project cannot be checked as it was then: {error}"))
            }
        }
    }

    /// Files that git ignores have no history, but the types of the project may depend on them: installed packages,
    /// generated code, builds of other workspace packages. The ones of today stand in for them, and so do submodules.
    fn lend_ignored(&self, older: &Path, index: &Path) -> Result<(), String> {
        // Installed packages count as ignored even where no `.gitignore` says so.
        let ignored =
            ["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "-x", "node_modules", "--directory"];
        let ignored = git(&self.top, None, &ignored)?;
        let entries = git(&self.top, Some(index), &["ls-files", "-z", "--stage"])?;
        let submodules = entries
            .split('\0')
            .filter_map(|entry| entry.strip_prefix("160000 ")?.split_once('\t'))
            .map(|(_, name)| name);
        for name in ignored.split('\0').filter(|name| !name.is_empty()).chain(submodules) {
            let name = name.trim_end_matches('/');
            let (from, to) = (self.top.join(name), older.join(name));
            let installed = Path::new(name).components().any(|part| part.as_os_str() == "node_modules");
            if installed { self.link_packages(older, &from, &to) } else { self.copy_code(older, &from, &to) }
                .map_err(|error| format!("{name}: {error}"))?;
        }
        Ok(())
    }

    /// Copies the files at `from` that tsuka may read. What cannot be read is left out, as in every check.
    fn copy_code(&self, older: &Path, from: &Path, to: &Path) -> io::Result<()> {
        if from.is_dir() {
            // The directory for temporary files may be an ignored one.
            if to.starts_with(from) || is_linked_worktree(from) {
                return Ok(());
            }
            for entry in fs::read_dir(from).into_iter().flatten().flatten() {
                let (from, to) = (entry.path(), to.join(entry.file_name()));
                if entry.file_name() == "node_modules" {
                    self.link_packages(older, &from, &to)?;
                } else if entry.file_type().is_ok_and(|kind| !kind.is_symlink()) {
                    self.copy_code(older, &from, &to)?;
                }
            }
        } else if from.is_file() && from.to_str().is_some_and(tsuka_semantic::reads_file) && has_room(older, to) {
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent)?;
            }
            match fs::copy(from, to) {
                Err(error) if !matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) => {
                    return Err(error);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Links the installed packages in `from`, a `node_modules` directory or a scope in one. A workspace links its own
    /// packages there too, and those have to lead to the older ones, not to the sources of today.
    fn link_packages(&self, older: &Path, from: &Path, to: &Path) -> io::Result<()> {
        if !from.is_dir() || !has_room(older, to) {
            return Ok(());
        }
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        if !self.holds_own_packages(from) {
            return link_directory(from, to);
        }
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)?.flatten() {
            let (from, to) = (entry.path(), to.join(entry.file_name()));
            if let Some(own) = self.own_package(&from) {
                link_directory(&older.join(own), &to)?;
            } else if is_scope(&entry.file_name()) {
                self.link_packages(older, &from, &to)?;
            } else if from.is_dir() {
                link_directory(&from, &to)?;
            }
        }
        Ok(())
    }

    fn holds_own_packages(&self, dir: &Path) -> bool {
        fs::read_dir(dir).into_iter().flatten().flatten().any(|entry| {
            let path = entry.path();
            self.own_package(&path).is_some() || (is_scope(&entry.file_name()) && self.holds_own_packages(&path))
        })
    }

    /// The path in the repository that an installed package links to, if it is a package of the workspace.
    fn own_package(&self, installed: &Path) -> Option<PathBuf> {
        let real = fs::canonicalize(installed).ok()?;
        let own = real.strip_prefix(&self.real_top).ok()?;
        (real.is_dir() && !own.components().any(|part| part.as_os_str() == "node_modules")).then(|| own.to_owned())
    }
}

/// Whether nothing is at `to`, and what is created there stays in `older`: the older state may have a link, which can lead
/// anywhere, or a file where a directory is today.
fn has_room(older: &Path, to: &Path) -> bool {
    let taken = |path: &&Path| path.symlink_metadata().is_ok();
    let parent = to.ancestors().skip(1).find(taken).and_then(|parent| fs::canonicalize(parent).ok());
    !taken(&to)
        && parent.is_some_and(|dir| dir.is_dir() && fs::canonicalize(older).is_ok_and(|top| dir.starts_with(top)))
}

/// `@types` and other directories that hold packages.
fn is_scope(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b"@")
}

/// Whether `dir` is another work tree of a repository, often kept in an ignored directory. Its code is not used here.
fn is_linked_worktree(dir: &Path) -> bool {
    fs::read_to_string(dir.join(".git")).is_ok_and(|link| {
        Path::new(link.trim_end()).parent().and_then(Path::file_name).is_some_and(|parent| parent == "worktrees")
    })
}

#[cfg(unix)]
fn link_directory(from: &Path, to: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(from, to)
}

/// Windows lets only administrators and developer mode make symbolic links, but everybody make junctions.
#[cfg(windows)]
fn link_directory(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::process::CommandExt;

    // git writes `/`, which `mklink` takes for an option.
    let (from, to): (PathBuf, PathBuf) = (from.components().collect(), to.components().collect());
    let Err(error) = std::os::windows::fs::symlink_dir(&from, &to) else {
        return Ok(());
    };
    let mklink = format!("/d /c mklink /J \"{}\" \"{}\"", to.display(), from.display());
    let output = Command::new("cmd").raw_arg(mklink).output()?;
    if output.status.success() { Ok(()) } else { Err(error) }
}

/// Makes a new directory that only this user can read.
fn temporary_directory() -> io::Result<PathBuf> {
    #[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix has a mode to set"))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    let mut attempt = 0;
    loop {
        let dir = std::env::temp_dir().join(format!("tsuka-since-{}-{attempt}", std::process::id()));
        match builder.create(&dir) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => attempt += 1,
            created => return created.map(|()| dir),
        }
    }
}

/// `message` with paths relative to `dir`, which is gone when somebody reads it.
fn without_directory(message: &str, dir: &Path) -> String {
    let real = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned());
    message.replace(&format!("{}/", with_slashes(&real).trim_start_matches("//?/")), "")
}

/// `path` as git and tsuka write it.
fn with_slashes(path: &Path) -> String {
    let path = path.to_string_lossy();
    if cfg!(windows) { path.replace('\\', "/") } else { path.into_owned() }
}

/// Runs git in `dir`. A hook of git has set variables for its own repository and index, which would lead astray here.
fn git(dir: &Path, index: Option<&Path>, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY"] {
        command.env_remove(name);
    }
    // Git LFS would download the older files, into the repository.
    command.env("GIT_LFS_SKIP_SMUDGE", "1");
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let output = command.output().map_err(|error| format!("cannot run git: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim_end().to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim_end_matches(['\r', '\n']).to_owned())
}
