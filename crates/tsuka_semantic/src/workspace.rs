//! The other packages of the workspace that the project belongs to. They are not checked with it, so what they import from
//! it counts as public: `import { load } from "@app/lib/server/load"` calls a function that no entry point exports.

use serde_json::Value;
use tsrs_core::tspath;
use tsrs_vfs::FS;

use crate::importers::{self, ImportedNames};

/// Beside a `package.json`, these hold what a build wrote.
const EMITTED_DIRECTORIES: &[&str] = &["dist", "build", "out", "coverage"];
const READERS: usize = 4;

/// What the rest of the workspace imports from the files of `package`, the one in `root`: the names, and the path below the
/// package, empty for the package itself. Not only packages that list it as a dependency: a workspace links it for all.
pub(crate) fn imports_of(package: &str, root: &str, fs: &dyn FS) -> Vec<(ImportedNames, String)> {
    let Some(workspace) = workspace_root(root, fs) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    let skipped = |dir: &str| {
        dir == root
            || dir.rsplit_once('/').is_some_and(|(parent, name)| {
                EMITTED_DIRECTORIES.contains(&name) && fs.file_exists(&tspath::combine_paths(parent, &["package.json"]))
            })
    };
    let source = |name: &str| {
        tspath::has_implementation_ts_file_extension(name)
            || tspath::has_js_file_extension(name)
            || importers::is_unread(name)
    };
    importers::walk(&workspace, fs, &skipped, &source, &mut files);
    let read = |files: &[String]| files.iter().flat_map(|file| imports_in(file, package, root, fs)).collect::<Vec<_>>();
    // Reading is most of the work, and a workspace has thousands of files.
    std::thread::scope(|scope| {
        let readers: Vec<_> =
            files.chunks(files.len().div_ceil(READERS).max(1)).map(|files| scope.spawn(move || read(files))).collect();
        readers
            .into_iter()
            .flat_map(|reader| reader.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
            .collect()
    })
}

/// The outermost directory above `root` that lists workspace packages, not looking outside the repository.
fn workspace_root(root: &str, fs: &dyn FS) -> Option<String> {
    let mut found = None;
    let mut dir = root.to_owned();
    loop {
        if is_repository_root(fs, &dir) {
            return found;
        }
        let parent = tspath::get_directory_path(&dir);
        if parent == dir {
            return found;
        }
        let listed = fs.file_exists(&tspath::combine_paths(&parent, &["pnpm-workspace.yaml"]))
            || is_workspace_manifest(fs, &tspath::combine_paths(&parent, &["package.json"]));
        if listed {
            found = Some(parent.clone());
        }
        dir = parent;
    }
}

/// `.git` is a file in a worktree or a submodule.
pub(crate) fn is_repository_root(fs: &dyn FS, dir: &str) -> bool {
    let git = tspath::combine_paths(dir, &[".git"]);
    fs.directory_exists(&git) || fs.file_exists(&git)
}

pub(crate) fn is_workspace_manifest(fs: &dyn FS, manifest_path: &str) -> bool {
    fs.read_file(manifest_path)
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .is_some_and(|manifest| manifest.get("workspaces").is_some())
}

fn imports_in(file: &str, package: &str, root: &str, fs: &dyn FS) -> Vec<(ImportedNames, String)> {
    let by_name = |text: &str| !package.is_empty() && text.contains(package);
    let by_path = |text: &str| text.contains("../") && root.rsplit('/').next().is_some_and(|dir| text.contains(dir));
    let Some(text) = fs.read_file(file).filter(|text| by_name(text) || by_path(text)) else {
        return Vec::new();
    };
    let below = importers::imports(&text).filter_map(|(names, specifier)| {
        if specifier.starts_with("../") {
            let target = tspath::combine_paths(&tspath::get_directory_path(file), &[specifier]);
            return Some((names, crate::under_root(root, &tspath::normalize_path(&target))?.to_owned()));
        }
        let path = specifier.strip_prefix(package).filter(|_| !package.is_empty())?;
        (path.is_empty() || path.starts_with('/')).then(|| (names, path.trim_start_matches('/').to_owned()))
    });
    below.collect()
}

#[cfg(test)]
mod tests {
    use crate::tests::TempDir;
    use crate::{Options, analyze};

    fn workspace(name: &str, manifest: &str, files: &[(&str, &str)]) -> TempDir {
        let dir = TempDir::new(name);
        let shared = [
            ("pnpm-workspace.yaml", "packages: [packages/*]"),
            ("packages/lib/package.json", manifest),
            ("packages/lib/tsconfig.json", r#"{ "include": ["src"] }"#),
        ];
        for (path, text) in shared.iter().chain(files) {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    fn public(workspace: &TempDir) -> Vec<String> {
        let facts = analyze(&workspace.path().join("packages/lib"), &Options::default()).unwrap();
        facts.public.iter().map(|key| key.name.to_string()).collect()
    }

    fn public_names(name: &str, manifest: &str, files: &[(&str, &str)]) -> Vec<String> {
        public(&workspace(name, manifest, files))
    }

    #[test]
    fn imports_of_other_workspace_packages_are_public() {
        let names = public_names(
            "workspace-imports",
            r#"{ "name": "@app/lib", "private": true }"#,
            &[
                ("packages/lib/src/load.ts", "export function load() {}\nexport function own() {}\n"),
                ("packages/lib/src/save.ts", "export function save() {}\n"),
                (
                    "packages/web/main.ts",
                    "import { load } from '@app/lib/src/load';\nimport '@app/library/src/save';\n",
                ),
            ],
        );
        assert_eq!(names, ["load"]);
    }

    #[test]
    fn imports_reach_a_package_by_path_and_from_any_source_directory() {
        let names = public_names(
            "workspace-paths",
            r#"{ "name": "@app/lib", "private": true, "exports": { "./load": "./dist/esm/load.js" } }"#,
            &[
                ("packages/lib/src/load.ts", "export function load() {}\nexport function own() {}\n"),
                ("packages/lib/src/save.ts", "export function save() {}\n"),
                ("packages/lib/src/old.ts", "export function old() {}\n"),
                ("packages/web/package.json", "{}"),
                ("packages/web/src/build/main.ts", "import { load } from '@app/lib/load';\n"),
                ("packages/web/main.ts", "import { save } from '../lib/src/save';\n"),
                ("packages/web/dist/main.js", "import { old } from '../../lib/src/old';\n"),
            ],
        );
        assert_eq!(names, ["load", "save"]);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_followed_out_of_the_workspace_only() {
        let shared = TempDir::new("workspace-links-shared");
        std::fs::write(shared.path().join("main.ts"), "import { save } from '@app/lib/src/save';\n").unwrap();
        let dir = workspace(
            "workspace-links",
            r#"{ "name": "@app/lib", "private": true }"#,
            &[
                ("packages/lib/src/load.ts", "export function load() {}\n"),
                ("packages/lib/src/save.ts", "export function save() {}\n"),
                ("packages/lib/src/main.ts", "import { load } from '@app/lib/src/load';\nload();\n"),
                ("packages/web/main.ts", ""),
            ],
        );
        for (link, target) in [("a", dir.path()), ("b", dir.path()), ("shared", shared.path())] {
            std::os::unix::fs::symlink(target, dir.path().join("packages/web").join(link)).unwrap();
        }
        std::os::unix::fs::symlink(shared.path(), shared.path().join("self")).unwrap();
        assert_eq!(public(&dir), ["save"]);
    }

    #[test]
    fn publish_config_names_entry_points() {
        let names = public_names(
            "publish-config",
            r#"{ "name": "@app/ui", "publishConfig": { "exports": { "./hooks/*": "./dist/hooks/*.js" } } }"#,
            &[
                ("packages/lib/src/hooks/throttle.ts", "export function useThrottle() {}\n"),
                ("packages/lib/src/inner.ts", "export function inner() {}\n"),
            ],
        );
        assert_eq!(names, ["useThrottle"]);
    }

    #[test]
    fn an_unknown_publish_config_target_leaves_the_entry_points() {
        let names = public_names(
            "publish-config-unknown",
            r#"{ "name": "@app/ui", "exports": "./src/index.ts", "publishConfig": { "exports": "./dist/lib.mjs" } }"#,
            &[
                ("packages/lib/src/index.ts", "export function button() {}\n"),
                ("packages/lib/src/inner.ts", "export function inner() {}\n"),
            ],
        );
        assert_eq!(names, ["button"]);
    }

    #[test]
    fn a_bundler_config_names_entry_points() {
        let names = public_names(
            "bundler-config",
            r#"{ "name": "app", "private": true }"#,
            &[
                ("packages/lib/tsup.config.js", "export default { entry: ['src/index.ts', '!src/**/*.test.ts'] };\n"),
                ("packages/lib/src/index.ts", "export { button } from './button';\n"),
                ("packages/lib/src/button.ts", "export function button() {}\nexport function inner() {}\n"),
            ],
        );
        assert_eq!(names, ["button"]);
    }

    #[test]
    fn a_bundler_config_names_entry_points_by_pattern() {
        let names = public_names(
            "bundler-config-pattern",
            r#"{ "name": "app", "private": true }"#,
            &[
                (
                    "packages/lib/tsup.config.ts",
                    "// Don't bundle dependencies\nexport default { entry: ['src/*.ts'] };\n",
                ),
                ("packages/lib/src/button.ts", "export function button() {}\n"),
                ("packages/lib/src/deep/inner.ts", "export function inner() {}\n"),
            ],
        );
        assert_eq!(names, ["button"]);
    }
}
