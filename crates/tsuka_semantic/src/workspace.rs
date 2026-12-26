//! The other packages of the workspace that the project belongs to. They are not checked with it, so what they import from
//! it counts as public: `import { load } from "@app/lib/server/load"` calls a function that no entry point exports.

use tsrs_core::tspath;
use tsrs_vfs::FS;

use crate::entry::{is_repository_root, is_workspace_manifest};
use crate::importers::{self, ImportedNames};

const EMITTED_DIRECTORIES: &[&str] = &["dist", "build", "out", "coverage"];
const READERS: usize = 4;

/// What the rest of the workspace imports from the files of `package`, the one in `root`: the names, and the path below the
/// package, empty for the package itself. Not only packages that list it as a dependency: a workspace links it for all.
pub(crate) fn imports_of(package: &str, root: &str, fs: &dyn FS) -> Vec<(ImportedNames, String)> {
    let Some(workspace) = workspace_root(root, fs).filter(|_| !package.is_empty()) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    let skipped =
        |dir: &str| dir == root || dir.rsplit('/').next().is_some_and(|name| EMITTED_DIRECTORIES.contains(&name));
    let source = |name: &str| {
        tspath::has_implementation_ts_file_extension(name)
            || tspath::has_js_file_extension(name)
            || importers::is_unread(name)
    };
    importers::walk(&workspace, fs, &skipped, &source, &mut files);
    let read = |files: &[String]| files.iter().flat_map(|file| imports_in(file, package, fs)).collect::<Vec<_>>();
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

fn imports_in(file: &str, package: &str, fs: &dyn FS) -> Vec<(ImportedNames, String)> {
    let Some(text) = fs.read_file(file).filter(|text| text.contains(package)) else {
        return Vec::new();
    };
    let below = importers::imports(&text).filter_map(|(names, specifier)| {
        let path = specifier.strip_prefix(package)?;
        (path.is_empty() || path.starts_with('/')).then(|| (names, path.trim_start_matches('/').to_owned()))
    });
    below.collect()
}

#[cfg(test)]
mod tests {
    use crate::tests::TempDir;
    use crate::{Options, analyze};

    fn public_names(name: &str, manifest: &str, files: &[(&str, &str)]) -> Vec<String> {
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
        let facts = analyze(&dir.path().join("packages/lib"), &Options::default()).unwrap();
        facts.public.iter().map(|key| key.name.to_string()).collect()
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
}
