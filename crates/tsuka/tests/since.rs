//! Runs `tsuka check --since` in scratch repositories.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const TSCONFIG: &str = r#"{
  "compilerOptions": { "strict": true, "module": "esnext", "moduleResolution": "bundler", "noEmit": true },
  "include": ["src", ".next/types/**/*.ts"]
}
"#;

/// `old` never gets `null`, and neither does `used` once `main.ts` no longer passes it.
const NAMES: &str = "export function old(name: string | null) {\n  return name ?? \"anon\";\n}\n\
                     export function used(name: string | null) {\n  return name ?? \"anon\";\n}\n";
const MAIN: &str =
    "import { old, used } from \"./names\";\nconsole.log(old(\"a\"), old(\"b\"), used(\"a\"), used(null));\n";

struct Repository {
    dir: PathBuf,
    temp: PathBuf,
}

impl Repository {
    fn new(name: &str, files: &[(&str, &str)]) -> Repository {
        let scratch = Path::new(env!("CARGO_TARGET_TMPDIR")).join("since-tests").join(name);
        let _ = fs::remove_dir_all(&scratch);
        let repository = Repository { dir: scratch.join("repository"), temp: scratch.join("temp") };
        fs::create_dir_all(&repository.dir).unwrap();
        fs::create_dir_all(&repository.temp).unwrap();
        repository.git(&["init", "-qb", "main"]);
        repository.write(files);
        repository
    }

    fn write(&self, files: &[(&str, &str)]) {
        for (path, text) in files {
            let path = self.dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
            .arg("-C")
            .arg(&self.dir)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    }

    fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", "x", "--allow-empty"]);
    }

    fn command(&self, project: &str, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tsuka"));
        command.args(["check", "--only", "overwide-contract"]).args(args).arg(self.dir.join(project));
        // `TMP` is for Windows.
        command.env("TMPDIR", &self.temp).env("TMP", &self.temp);
        command
    }

    /// The keys of the new findings in `project`, and how many are hidden. Nothing else may change.
    fn since(&self, project: &str, revision: &str) -> (Vec<String>, u64) {
        let status = self.git(&["status", "--porcelain", "--ignored"]);
        let mut command = self.command(project, &["--format", "json", "--since", revision]);
        // As in a hook of git, which points these at a repository and an index of its own.
        command.env("GIT_DIR", ".git").env("GIT_INDEX_FILE", self.dir.join(".git/none"));
        let output = command.output().unwrap();
        assert!(output.stderr.is_empty(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(self.git(&["status", "--porcelain", "--ignored"]), status);
        assert_eq!(fs::read_dir(&self.temp).unwrap().count(), 0, "left behind in {}", self.temp.display());
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        let findings = report["findings"].as_array().unwrap();
        assert_eq!(output.status.code(), Some(i32::from(!findings.is_empty())));
        let keys = findings.iter().map(|finding| finding["evidence"][0].to_string() + &finding["message"].to_string());
        (keys.collect(), report["preexisting"].as_u64().unwrap())
    }

    /// Checks that the new findings are about these functions, in this order.
    fn expect(&self, project: &str, revision: &str, names: &[&str], hidden: u64) {
        let (found, preexisting) = self.since(project, revision);
        let matches = found.len() == names.len() && found.iter().zip(names).all(|(text, name)| text.contains(name));
        assert!(matches && preexisting == hidden, "since {revision}: {found:?} and {preexisting} hidden");
    }

    fn fails(&self, args: &[&str], message: &str) {
        let output = self.command("", args).output().unwrap();
        let error = message_of(&output);
        assert!(output.status.code() == Some(2) && error.contains(message), "{args:?}: {error}");
        assert_eq!(fs::read_dir(&self.temp).unwrap().count(), 0, "left behind in {}", self.temp.display());
    }
}

fn message_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn reports_what_a_branch_adds() {
    let repository =
        Repository::new("branch", &[("tsconfig.json", TSCONFIG), ("src/names.ts", NAMES), ("src/main.ts", MAIN)]);
    repository.commit();
    repository.expect("", "HEAD", &[], 1);

    // `names.ts` does not change, but for lines that move the old finding.
    repository.git(&["switch", "-qc", "branch"]);
    let moved = format!("// New.\n\n{NAMES}");
    repository.write(&[("src/main.ts", &MAIN.replace("null", "\"b\"")), ("src/names.ts", &moved)]);
    repository.commit();
    let fresh = "function fresh(name: string | null) {\n  return name ?? \"anon\";\n}\nconsole.log(fresh(\"a\"));\n";
    repository.write(&[("src/untracked.ts", fresh)]);
    repository.expect("", "main", &["used", "fresh"], 1);
    repository.expect("", "HEAD", &["fresh"], 2);

    // What happens on main later does not count as a change of the branch.
    repository.git(&["stash", "-qu"]);
    repository.git(&["switch", "-q", "main"]);
    repository.write(&[("src/names.ts", &NAMES.replace("old(name: string | null)", "old(name: string)"))]);
    repository.commit();
    repository.git(&["switch", "-q", "branch"]);
    repository.git(&["stash", "pop", "-q"]);
    repository.expect("", "main", &["used", "fresh"], 1);

    let output = repository.command("", &["--since", "main"]).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("2 findings in 2 files (1 not new since main)\n"), "{text}");
    let output = repository.command("", &["--since", "main", "--format", "sarif"]).output().unwrap();
    let sarif: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(sarif["runs"][0]["results"].as_array().unwrap().len(), 2);
}

/// `greet` is overwide only if `name` is known to be a string, which is what a file that git ignores says.
fn greeting(import: &str) -> String {
    format!(
        "import {{ name }} from \"{import}\";\nfunction greet(who: string | null) {{\n  return who ?? \"anon\";\n}}\n\
         console.log(greet(name()), greet(name()));\n"
    )
}

const STRING: &str = "export declare function name(): string;\n";
const NULLABLE: &str = "export declare function name(): string | null;\n";

#[test]
fn takes_ignored_files_as_they_are() {
    let generated = [
        (".gitignore", "generated/\n.next/\n*.gen.ts\n*.jsonc\n"),
        ("app/tsconfig.json", r#"{ "extends": "./base.jsonc" }"#),
        ("app/base.jsonc", TSCONFIG),
        ("app/src/directory.ts", &greeting("./generated/name")),
        ("app/src/file.ts", &greeting("./name.gen")),
        ("app/src/installed.ts", &greeting("dependency")),
        ("app/src/declared.ts", &greeting("declared")),
        ("app/.next/types/routes.d.ts", "declare module \"declared\" {\n  export function name(): string;\n}\n"),
        ("app/src/generated/name.ts", "export const name = (): string => \"a\";\n"),
        ("app/src/name.gen.ts", "export const name = (): string => \"a\";\n"),
    ];
    let repository = Repository::new("ignored", &generated);
    repository.commit();
    // No `.gitignore` names `node_modules`.
    repository.write(&[
        ("app/node_modules/dependency/package.json", r#"{ "name": "dependency", "types": "index.d.ts" }"#),
        ("app/node_modules/dependency/index.d.ts", STRING),
    ]);
    repository.expect("app", "HEAD", &[], 4);
    assert_eq!(fs::read_to_string(repository.dir.join("app/node_modules/dependency/index.d.ts")).unwrap(), STRING);
}

/// `node_modules/@scope/lib` is a link to `packages/lib`, which was different then.
#[cfg(unix)]
#[test]
fn links_of_a_workspace_lead_to_the_older_packages() {
    let manifest = r#"{ "name": "@scope/lib", "types": "index.d.ts" }"#;
    let repository = Repository::new(
        "workspace",
        &[
            (".gitignore", "node_modules\n"),
            ("package.json", r#"{ "workspaces": ["packages/*"] }"#),
            ("packages/lib/package.json", manifest),
            ("packages/lib/index.d.ts", NULLABLE),
            ("packages/app/tsconfig.json", TSCONFIG),
            ("packages/app/src/own.ts", &greeting("@scope/lib")),
            ("packages/app/src/other.ts", &greeting("@scope/other")),
            ("packages/app/src/plain.ts", &greeting("plain")),
            ("node_modules/.store/plain/index.d.ts", STRING),
            ("node_modules/@scope/other/index.d.ts", STRING),
        ],
    );
    let link = |target: &str, name: &str| std::os::unix::fs::symlink(target, repository.dir.join(name)).unwrap();
    link("../../packages/lib", "node_modules/@scope/lib");
    link(".store/plain", "node_modules/plain");
    repository.commit();
    repository.expect("packages/app", "HEAD", &[], 2);

    repository.write(&[("packages/lib/index.d.ts", STRING)]);
    let (found, hidden) = repository.since("packages/app", "HEAD");
    assert_eq!((found.len(), hidden), (1, 2), "{found:?}");
    assert_eq!(fs::read_to_string(repository.dir.join("packages/lib/index.d.ts")).unwrap(), STRING);
    assert_eq!(fs::read_to_string(repository.dir.join("node_modules/plain/index.d.ts")).unwrap(), STRING);
}

/// `generated` was a link out of the repository, and is a directory that git ignores now.
#[cfg(unix)]
#[test]
fn nothing_is_written_through_an_older_link() {
    let repository = Repository::new("older-link", &[("tsconfig.json", TSCONFIG), ("src/names.ts", NAMES)]);
    let outside = repository.dir.with_file_name("outside");
    fs::create_dir(&outside).unwrap();
    for name in ["generated", "linked"] {
        std::os::unix::fs::symlink(&outside, repository.dir.join(name)).unwrap();
    }
    repository.commit();
    fs::remove_file(repository.dir.join("generated")).unwrap();
    fs::remove_file(repository.dir.join("linked")).unwrap();
    repository.write(&[
        (".gitignore", "generated/\nnode_modules\n"),
        ("src/main.ts", MAIN),
        ("generated/name.ts", "export {};\n"),
        ("linked/node_modules/dependency/index.d.ts", STRING),
    ]);
    repository.expect("", "HEAD", &["old"], 0);
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn a_new_project_has_no_old_findings() {
    let repository = Repository::new("new-project", &[("README", ""), ("script/a.js", "")]);
    repository.commit();
    for project in ["app", "script"] {
        repository.write(&[
            (&format!("{project}/tsconfig.json"), TSCONFIG),
            (&format!("{project}/src/names.ts"), NAMES),
            (&format!("{project}/src/main.ts"), MAIN),
        ]);
        repository.expect(project, "HEAD", &["old"], 0);
    }
}

#[test]
fn mistakes_fail_with_a_reason() {
    let repository =
        Repository::new("mistakes", &[("tsconfig.json", TSCONFIG), ("src/names.ts", NAMES), ("src/main.ts", MAIN)]);
    fs::rename(repository.dir.join(".git"), repository.dir.join("no-git")).unwrap();
    let mut command = repository.command("", &["--since", "HEAD"]);
    // The scratch directory is below the repository of tsuka.
    let output = command.env("GIT_CEILING_DIRECTORIES", repository.dir.parent().unwrap()).output().unwrap();
    assert!(message_of(&output).contains("--since needs a git repository"), "{}", message_of(&output));
    fs::rename(repository.dir.join("no-git"), repository.dir.join(".git")).unwrap();

    repository.write(&[("package.json", "{")]);
    repository.commit();
    repository.write(&[("package.json", "{}")]);
    repository.fails(&["--since", "gone"], "no commit `gone` here; a shallow clone lacks it");
    repository.fails(&["--since", "--all"], "no commit `--all` here");
    repository.fails(&["--since", "HEAD"], "the project cannot be checked as it was then: package.json: ");

    repository.commit();
    repository.git(&["switch", "-q", "--orphan", "lonely"]);
    repository.commit();
    repository.fails(&["--since", "main"], "`main` and HEAD have no commit in common here");
}
