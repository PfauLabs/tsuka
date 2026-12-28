#![forbid(unsafe_code)]

mod baseline;
mod config;
mod since;

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::io::{IsTerminal, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: tsuka check [<project>] [--format text|json|sarif] [--color auto|always|never]
                   [--profile <profile>] [--only <rule>,...] [--ignore <rule>,...]
                   [--since <revision>] [--baseline <file>] [--write-baseline <file>]
       tsuka fix [<project>] [--dry-run] [--allow-dirty]
                 [--profile <profile>] [--only <rule>,...] [--ignore <rule>,...]
                 [--baseline <file>]
       tsuka --help | --version

Checks or mechanically fixes the TypeScript project whose tsconfig.json is in
<project>, the current directory by default. Without a tsconfig.json, it reads
every .ts, .tsx, .mts and .cts file below <project> as a strict bundler project.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Text,
    Json,
    Sarif,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Color {
    Auto,
    Always,
    Never,
}

impl Color {
    fn enabled(self) -> bool {
        match self {
            Color::Always => true,
            Color::Never => false,
            Color::Auto => {
                std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
            }
        }
    }
}

#[derive(Debug)]
enum Command {
    Check(CheckCommand),
    Fix(FixCommand),
    Help,
    Version,
}

#[derive(Debug)]
struct CheckCommand {
    root: Option<PathBuf>,
    format: Format,
    color: Color,
    selection: config::Selection,
    baseline: Option<PathBuf>,
    write_baseline: Option<PathBuf>,
    since: Option<String>,
}

#[derive(Debug)]
struct FixCommand {
    root: Option<PathBuf>,
    selection: config::Selection,
    baseline: Option<PathBuf>,
    dry_run: bool,
    allow_dirty: bool,
}

fn main() -> ExitCode {
    let command = match parse(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(error) => {
            // Not `eprintln!`: it panics when stderr is a closed pipe, and the exit code must stay 2.
            let _ = writeln!(std::io::stderr(), "tsuka: {error}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(command) {
        Ok(code) => code,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "tsuka: {error}");
            ExitCode::from(2)
        }
    }
}

fn run(command: Command) -> Result<ExitCode, String> {
    match command {
        Command::Check(command) => run_check(&command),
        Command::Fix(command) => run_fix(&command),
        Command::Help => {
            write_stdout(&help())?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Version => {
            write_stdout(&format!("tsuka {}\n", env!("CARGO_PKG_VERSION")))?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn load_options(root: &Path, selection: &config::Selection) -> Result<tsuka::Options, String> {
    let config = config::Config::load(root)?;
    let rules = config.select(selection)?;
    Ok(tsuka::Options { rules, exclude_paths: config.exclude_paths, ..tsuka::Options::default() })
}

fn run_check(command: &CheckCommand) -> Result<ExitCode, String> {
    let root = command.root.as_deref().unwrap_or(Path::new("."));
    let options = load_options(root, &command.selection)?;
    // Before the check: a wrong revision should not take a whole check to notice.
    let base = command.since.as_deref().map(|revision| since::Base::find(root, revision)).transpose()?;
    let mut outcome = tsuka::check(root, &options).map_err(|error| error.to_string())?;
    if let Some(path) = &command.write_baseline {
        baseline::write(path, &outcome.findings)?;
        let count = outcome.findings.len();
        let noun = if count == 1 { "finding" } else { "findings" };
        let _ = writeln!(std::io::stderr(), "tsuka: wrote {count} {noun} to {}", path.display());
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(path) = &command.baseline {
        outcome.hide_baselined(&baseline::read(path)?);
    }
    if let Some(base) = base.filter(|_| !outcome.findings.is_empty()) {
        let known = base.fingerprints(root, &options).map_err(|error| format!("--since {}: {error}", base.revision))?;
        outcome.hide_preexisting(&known, base.revision);
    }
    let output = match command.format {
        Format::Text => tsuka::report::pretty(root, &outcome, command.color.enabled()),
        Format::Json => tsuka::report::json(&outcome),
        Format::Sarif => tsuka::report::sarif(&outcome),
    };
    write_stdout(&output)?;
    Ok(ExitCode::from(u8::from(!outcome.findings.is_empty())))
}

fn run_fix(command: &FixCommand) -> Result<ExitCode, String> {
    let root = command.root.as_deref().unwrap_or(Path::new("."));
    let options = load_options(root, &command.selection)?;
    let baselined = match &command.baseline {
        Some(path) => baseline::read(path)?,
        None => std::collections::BTreeSet::new(),
    };
    let fixing = tsuka::fix::FixOptions { dry_run: command.dry_run, allow_dirty: command.allow_dirty, baselined };
    let fixed = tsuka::fix::fix(root, &options, &fixing).map_err(|error| error.to_string())?;
    write_stdout(&tsuka::fix::render(&fixed))?;
    Ok(ExitCode::from(u8::from(!fixed.left.findings.is_empty())))
}

/// Writes `output` to stdout; a reader that stops early (such as `tsuka check | head`) closes the pipe without error.
fn write_stdout(output: &str) -> Result<(), String> {
    let mut stdout = std::io::stdout().lock();
    if let Err(error) = stdout.write_all(output.as_bytes()).and_then(|()| stdout.flush())
        && error.kind() != std::io::ErrorKind::BrokenPipe
    {
        return Err(error.to_string());
    }
    Ok(())
}

fn help() -> String {
    let mut text = String::new();
    let _ = writeln!(text, "{USAGE}\n\nprofiles (default: all but optional):");
    for profile in tsuka::Profile::ALL {
        let _ = writeln!(text, "  {:<14} {}", profile.name(), profile.description());
    }
    let _ = writeln!(text, "  {:<14} every rule\n\nrules:", "all");
    for rule in tsuka::RULES {
        let _ = writeln!(text, "  {:<25} {:<14} {}", rule.name, rule.profile.name(), rule.summary);
    }
    let _ = writeln!(
        text,
        "\nfix:        tsuka fix makes mechanical edits for overwide-contract, write-only-state,
            unused-contract-member, invariant-argument (unused defaults), pass-through
            (public re-exports and same-file wrappers), and unused suppressions, keeps
            those that introduce no TypeScript errors, and counts what is left.
            --dry-run      report what would change without modifying files
            --allow-dirty  run even when git has uncommitted changes or does not track <project>
since:      --since <revision> reports only what is new since the branch left <revision>, such
            as origin/main; HEAD is the last commit
config:     {} in <project> (profile, only, ignore, exclude_paths, [rules.<rule>] enabled = true|false)
suppress:   // tsuka-ignore[<rule>]: <reason>       (this line after code, or the next line of code)
            // tsuka-ignore-file[<rule>]: <reason>  (the whole file)
exit codes: 0 no findings, 1 findings, 2 error",
        config::CONFIG_FILE
    );
    text
}

/// Reads the arguments after the program name.
fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        return Err("no command".to_owned());
    };
    let subcommand = first.into_string().map_err(|raw| format!("invalid UTF-8 command `{}`", raw.to_string_lossy()))?;
    match subcommand.as_str() {
        "-h" | "--help" => Ok(Command::Help),
        "-V" | "--version" => Ok(Command::Version),
        "check" => parse_check(&mut args),
        "fix" => parse_fix(&mut args),
        other => Err(format!("unknown command `{other}`")),
    }
}

#[derive(Default)]
struct CommonFlags {
    root: Option<PathBuf>,
    selection: config::Selection,
    baseline: Option<PathBuf>,
}

fn parse_check(args: &mut impl Iterator<Item = OsString>) -> Result<Command, String> {
    let mut format = Format::Text;
    let mut color = Color::Auto;
    let mut write_baseline = None;
    let mut since = None;
    let Some(common) = parse_flags(args, |flag, inline, rest| {
        match flag {
            "--format" => {
                format = match take_string(flag, inline, rest)?.as_str() {
                    "text" => Format::Text,
                    "json" => Format::Json,
                    "sarif" => Format::Sarif,
                    other => return Err(format!("unknown format `{other}`")),
                };
            }
            "--color" => {
                color = match take_string(flag, inline, rest)?.as_str() {
                    "auto" => Color::Auto,
                    "always" => Color::Always,
                    "never" => Color::Never,
                    other => return Err(format!("unknown color mode `{other}`")),
                };
            }
            "--write-baseline" => write_baseline = Some(take_path(flag, inline, rest)?),
            "--since" => {
                since = Some(take_string(flag, inline, rest)?);
                if since.as_deref() == Some("") {
                    return Err("`--since` needs a value".to_owned());
                }
            }
            _ => return Err(format!("unknown option `{flag}`")),
        }
        Ok(())
    })?
    else {
        return Ok(Command::Help);
    };
    if since.is_some() && write_baseline.is_some() {
        return Err("`--since` hides findings, and `--write-baseline` records all of them; use one".to_owned());
    }
    Ok(Command::Check(CheckCommand {
        root: common.root,
        format,
        color,
        selection: common.selection,
        baseline: common.baseline,
        write_baseline,
        since,
    }))
}

fn parse_fix(args: &mut impl Iterator<Item = OsString>) -> Result<Command, String> {
    let mut dry_run = false;
    let mut allow_dirty = false;
    let Some(common) = parse_flags(args, |flag, inline, _rest| {
        match flag {
            "--dry-run" => {
                reject_inline(flag, inline)?;
                dry_run = true;
            }
            "--allow-dirty" => {
                reject_inline(flag, inline)?;
                allow_dirty = true;
            }
            _ => return Err(format!("unknown option `{flag}`")),
        }
        Ok(())
    })?
    else {
        return Ok(Command::Help);
    };
    Ok(Command::Fix(FixCommand {
        root: common.root,
        selection: common.selection,
        baseline: common.baseline,
        dry_run,
        allow_dirty,
    }))
}

/// Parses flags shared by `check` and `fix`, delegating subcommand-specific flags to `on_flag`.
/// Returns `Ok(None)` when `-h`/`--help` is encountered.
fn parse_flags<I: Iterator<Item = OsString>>(
    args: &mut I,
    mut on_flag: impl FnMut(&str, Option<&OsStr>, &mut I) -> Result<(), String>,
) -> Result<Option<CommonFlags>, String> {
    let mut common = CommonFlags::default();
    let mut end_of_options = false;
    while let Some(arg) = args.next() {
        if !end_of_options && arg == "--" {
            end_of_options = true;
            continue;
        }
        if end_of_options || !arg.as_encoded_bytes().starts_with(b"-") {
            if common.root.is_none() {
                common.root = Some(PathBuf::from(arg));
                continue;
            }
            return Err(format!("unexpected argument `{}`", arg.to_string_lossy()));
        }
        let (flag, inline) = split_flag(arg)?;
        let (flag, inline) = (flag.as_str(), inline.as_deref());
        match flag {
            "-h" | "--help" => {
                reject_inline(flag, inline)?;
                return Ok(None);
            }
            "--profile" => common.selection.profile = Some(take_string(flag, inline, args)?),
            "--only" => push_rules(&mut common.selection.only, &take_string(flag, inline, args)?),
            "--ignore" => push_rules(&mut common.selection.ignore, &take_string(flag, inline, args)?),
            "--baseline" => common.baseline = Some(take_path(flag, inline, args)?),
            _ => on_flag(flag, inline, args)?,
        }
    }
    Ok(Some(common))
}

/// Splits `--flag=value` into the flag and its inline value. The flag must be UTF-8; the value need not be, so
/// `--baseline=<path>` takes the same paths as `--baseline <path>`.
fn split_flag(arg: OsString) -> Result<(String, Option<OsString>), String> {
    let raw = match arg.into_string() {
        Ok(arg) => {
            return Ok(match arg.split_once('=') {
                Some((flag, value)) => (flag.to_owned(), Some(value.into())),
                None => (arg, None),
            });
        }
        Err(raw) => raw,
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;

        let mut parts = raw.as_bytes().splitn(2, |&byte| byte == b'=');
        if let (Some(flag), Some(value)) = (parts.next(), parts.next())
            && let Ok(flag) = std::str::from_utf8(flag)
        {
            return Ok((flag.to_owned(), Some(OsStr::from_bytes(value).to_owned())));
        }
    }
    Err(format!("invalid UTF-8 option `{}`", raw.to_string_lossy()))
}

fn reject_inline(flag: &str, inline: Option<&OsStr>) -> Result<(), String> {
    if inline.is_some() { Err(format!("`{flag}` does not take a value")) } else { Ok(()) }
}

fn take_value(
    flag: &str,
    inline: Option<&OsStr>,
    args: &mut impl Iterator<Item = OsString>,
) -> Result<OsString, String> {
    inline.map(OsStr::to_owned).or_else(|| args.next()).ok_or_else(|| format!("`{flag}` needs a value"))
}

fn take_path(flag: &str, inline: Option<&OsStr>, args: &mut impl Iterator<Item = OsString>) -> Result<PathBuf, String> {
    take_value(flag, inline, args).map(PathBuf::from)
}

fn take_string(
    flag: &str,
    inline: Option<&OsStr>,
    args: &mut impl Iterator<Item = OsString>,
) -> Result<String, String> {
    take_value(flag, inline, args)?
        .into_string()
        .map_err(|raw| format!("invalid UTF-8 value for `{flag}`: `{}`", raw.to_string_lossy()))
}

fn push_rules(list: &mut Option<Vec<String>>, value: &str) {
    list.get_or_insert_default()
        .extend(value.split(',').map(str::trim).filter(|rule| !rule.is_empty()).map(str::to_owned));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().copied().map(OsString::from).collect()
    }

    #[test]
    fn parses_help_version_and_subcommands() {
        assert!(matches!(parse(os_args(&["--help"])), Ok(Command::Help)));
        assert!(matches!(parse(os_args(&["-V"])), Ok(Command::Version)));
        assert!(matches!(parse(os_args(&["check", "--help"])), Ok(Command::Help)));
        assert!(matches!(parse(os_args(&["fix", "-h"])), Ok(Command::Help)));

        let err = parse(os_args(&["fix", "--dry-run=foo"])).unwrap_err();
        assert!(err.contains("does not take a value"), "{err}");

        let err = parse(os_args(&["check", "--help=1"])).unwrap_err();
        assert!(err.contains("does not take a value"), "{err}");
    }

    #[test]
    fn rejects_malformed_flags_and_accumulates_rule_lists() {
        for (args, expected) in [
            (&["check", "--format"][..], "`--format` needs a value"),
            (&["check", "--dry-run"], "unknown option `--dry-run`"),
            (&["fix", "--format=json"], "unknown option `--format`"),
            (&["check", "a", "b"], "unexpected argument `b`"),
            (&["check", "--since="], "`--since` needs a value"),
            (&["check", "--since", "main", "--write-baseline", "b.json"], "`--since` hides findings"),
            (&["fix", "--since", "main"], "unknown option `--since`"),
        ] {
            let err = parse(os_args(args)).unwrap_err();
            assert!(err.contains(expected), "{args:?}: {err}");
        }
        let Command::Check(cmd) =
            parse(os_args(&["check", "--only", "a, b", "--only=c", "--format", "json", "--format=sarif"])).unwrap()
        else {
            panic!("expected check command");
        };
        assert_eq!(cmd.selection.only, Some(vec!["a".to_owned(), "b".to_owned(), "c".to_owned()]));
        assert_eq!(cmd.format, Format::Sarif);
    }

    #[test]
    fn supports_double_dash_end_of_options() {
        let Command::Check(cmd) = parse(os_args(&["check", "--format=json", "--", "-dash-dir"])).unwrap() else {
            panic!("expected check command");
        };
        assert_eq!(cmd.format, Format::Json);
        assert_eq!(cmd.root.as_deref(), Some(Path::new("-dash-dir")));
    }

    #[cfg(unix)]
    #[test]
    fn accepts_non_utf8_paths_and_rejects_non_utf8_flags() {
        use std::os::unix::ffi::OsStringExt;

        let bad_path = OsString::from_vec(vec![b'/', b't', b'm', b'p', b'/', 0xff]);
        let Command::Check(cmd) =
            parse(vec![OsString::from("check"), OsString::from("--baseline"), bad_path.clone(), bad_path.clone()])
                .unwrap()
        else {
            panic!("expected check command");
        };
        assert_eq!(cmd.baseline, Some(PathBuf::from(&bad_path)));
        assert_eq!(cmd.root, Some(PathBuf::from(&bad_path)));

        let mut inline = b"--baseline=".to_vec();
        inline.extend_from_slice(bad_path.as_encoded_bytes());
        let Command::Fix(cmd) = parse(vec![OsString::from("fix"), OsString::from_vec(inline)]).unwrap() else {
            panic!("expected fix command");
        };
        assert_eq!(cmd.baseline, Some(PathBuf::from(&bad_path)));

        let bad_flag = OsString::from_vec(vec![b'-', b'-', 0xff]);
        let err = parse(vec![OsString::from("check"), bad_flag]).unwrap_err();
        assert!(err.contains("invalid UTF-8 option"), "{err}");

        let bad_format = OsString::from_vec(b"--format=\xff".to_vec());
        let err = parse(vec![OsString::from("check"), bad_format]).unwrap_err();
        assert!(err.contains("invalid UTF-8 value for `--format`"), "{err}");
    }
}
