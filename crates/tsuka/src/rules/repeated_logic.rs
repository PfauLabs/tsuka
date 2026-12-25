use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::code::CodeKind;
use tsuka_semantic::facts::{Class, Location, SymbolKey};

use super::{Check, callable_key, callable_name, distinct_keys, snippet};
use crate::index::Index;
use crate::repeat::{self, Block, Code, Codes, Family, Form, Need, Param, Place, Repeat, Twins};
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "repeated-logic",
    profile: Profile::Experimental,
    category: "Duplication",
    summary: "Functions that differ in a few places, code that repeats an existing function, and shared blocks.",
    check: Check(check),
    checks_tests: false,
};

/// Long expressions are cut in messages.
const MAX_TEXT: usize = 48;
/// How many differences of one copy a message lists.
const MAX_DIFFERENCES: usize = 4;
/// How many places a finding lists.
const MAX_PLACES: usize = 6;

fn check(index: &Index<'_>) -> Vec<Finding> {
    let codes = Codes::new(index);
    let repeats = repeat::find(&codes);
    let wording = Wording { index };
    let families = repeats.families.iter().filter_map(|family| wording.family(family));
    let calls = repeats.calls.iter().filter_map(|repeat| wording.call(repeat));
    let blocks = repeats.blocks.iter().filter_map(|block| wording.block(block));
    let directory = |code: &Code<'_>| code.file().rsplit_once('/').map_or("", |(directory, _)| directory).to_owned();
    let mut directories: BTreeMap<_, Vec<&Twins<'_, '_>>> = BTreeMap::new();
    for twins in &repeats.files {
        directories.entry((directory(twins.first), directory(twins.second))).or_default().push(twins);
    }
    let files = directories.values().filter_map(|pairs| wording.files(pairs));
    let mut findings: Vec<Finding> = families.chain(calls).chain(blocks).chain(files).collect();
    distinct_keys(&mut findings);
    findings
}

struct Wording<'a> {
    index: &'a Index<'a>,
}

impl Wording<'_> {
    fn name(&self, code: &Code<'_>) -> String {
        callable_name(self.index, &code.body.key)
    }

    fn key(&self, code: &Code<'_>) -> String {
        callable_key(self.index, &code.body.key)
    }

    fn at(&self, place: &Place<'_, '_>) -> Location {
        place.code.location(place.nodes.start, place.nodes.start)
    }

    /// `a`, `b` and `c`. Functions of the same name, such as two handlers called `run`, come with where they are.
    fn names<'c>(&self, codes: impl Iterator<Item = &'c Code<'c>>) -> String {
        const SHOWN: usize = 4;
        let codes: Vec<_> = codes.collect();
        let named = codes.iter().enumerate().map(|(at, code)| {
            let (name, file, line) = (self.name(code), code.file(), code.body.at.line);
            let is_same = |other: &&&Code<'_>| self.name(other) == name;
            let same: Vec<&str> = codes.iter().take(at).filter(is_same).map(|other| other.file()).collect();
            let is_near = codes.first().is_some_and(|first| first.file() == file);
            match same.contains(&file) {
                _ if same.is_empty() => format!("`{name}`"),
                _ if is_near => format!("`{name}` on line {line}"),
                true => format!("`{name}` in {file}:{line}"),
                false => format!("`{name}` in {file}"),
            }
        });
        let mut names: Vec<String> = named.take(SHOWN).collect();
        let last = match codes.len().saturating_sub(SHOWN) {
            0 => names.pop().unwrap_or_default(),
            more => format!("{more} more"),
        };
        if names.is_empty() { last } else { format!("{} and {last}", names.join(", ")) }
    }

    /// `src/a.ts:12-20`.
    fn span(&self, place: &Place<'_, '_>) -> String {
        let at = place.code.location(place.nodes.start, place.last);
        if at.line == at.end_line {
            format!("{}:{}", at.file, at.line)
        } else {
            format!("{}:{}-{}", at.file, at.line, at.end_line)
        }
    }

    fn family(&self, family: &Family<'_, '_>) -> Option<Finding> {
        let center = family.center;
        let (second, _) = family.others.first()?;
        let name = self.name(center);
        let names = self.names(family.members());
        let places = family.params.len();
        let mut evidence = vec![format!(
            "{} of the {} nodes of `{name}` are in all of them",
            family.shared,
            center.size(center.block())
        )];
        for (other, params) in family.others.iter().take(MAX_PLACES) {
            let at = &other.body.at;
            evidence.push(format!("{at}: `{}`{}", self.name(other), differences(params)));
        }
        evidence.extend(more(family.others.len()));
        Some(Finding {
            rule: &RULE,
            key: format!("{}~{}", self.key(center), self.key(second)),
            at: center.body.at.clone(),
            message: match places {
                0 => format!("{names} are the same code"),
                1 => format!("{names} are the same code but for 1 place"),
                _ => format!("{names} are the same code but for {places} places"),
            },
            evidence,
            fix: format!(
                "write the code once, as a {}{} {}, and call it from each",
                self.noun(family.members()),
                takes(&family.params),
                self.home(family.members())
            ),
            legit_if: "the functions are alike by chance and each will change for reasons of its own".to_owned(),
            autofix: Vec::new(),
        })
    }

    fn call(&self, repeat: &Repeat<'_, '_>) -> Option<Finding> {
        let helper = repeat.helper;
        let ((first, _), others) = repeat.hosts.split_first()?;
        let name = self.name(helper);
        let file = &helper.body.at.file;
        let mut evidence = vec![format!("each place has the body of `{name}`, which is at {}", helper.body.at)];
        for (place, arguments) in repeat.hosts.iter().take(MAX_PLACES) {
            let list = |nodes: &[usize]| {
                nodes.iter().map(|&at| snippet(place.code.text(at), MAX_TEXT)).collect::<Vec<_>>().join(", ")
            };
            let wait = if helper.body.is_async { "await " } else { "" };
            let types =
                if arguments.types.is_empty() { String::new() } else { format!("<{}>", list(&arguments.types)) };
            let call = format!("{wait}{name}{types}({})", list(&arguments.values));
            evidence.push(format!("{}: `{call}` in `{}`", self.span(place), self.name(place.code)));
        }
        evidence.extend(more(repeat.hosts.len()));
        let is_near = repeat.hosts.iter().all(|(place, _)| place.code.body.at.file == *file);
        let others_named = repeat.hosts.iter().filter(|(place, _)| place.code.body.key.name != helper.body.key.name);
        let is_general = others_named.map(|(place, _)| place.code.file()).collect::<BTreeSet<_>>().len() > 2;
        Some(Finding {
            rule: &RULE,
            key: format!("{}->{}", self.key(first.code), self.key(helper)),
            at: self.at(first),
            message: match others.len() {
                0 => format!("`{}` writes out what `{name}` in {file} does", self.name(first.code)),
                1 => format!("`{}` and 1 other place write out what `{name}` in {file} does", self.name(first.code)),
                others => format!(
                    "`{}` and {others} other places write out what `{name}` in {file} does",
                    self.name(first.code)
                ),
            },
            evidence,
            fix: match (is_near, helper.body.exported) {
                (true, _) => format!("call `{name}` instead"),
                // `isValidPositivePid` says little to code that checks a version.
                _ if is_general => {
                    format!("move `{name}` to a shared module, by a name that fits every use, and call it")
                }
                (false, true) => format!("import `{name}` from `{file}` and call it instead"),
                (false, false) => {
                    format!("export `{name}` from `{file}`, or move it to a shared module, and call it instead")
                }
            },
            legit_if: format!("this code should not follow when `{name}` changes"),
            autofix: Vec::new(),
        })
    }

    fn block(&self, block: &Block<'_, '_>) -> Option<Finding> {
        let (second, _) = block.others.first()?;
        let name = self.name(block.first.code);
        let functions: BTreeSet<&Code<'_>> = block.places().map(|place| place.code).collect();
        let (what, them) = match block.length {
            _ if block.form == Form::Element => ("JSX".to_owned(), "it"),
            _ if block.form == Form::Expression => ("an expression".to_owned(), "it"),
            1 => ("a statement".to_owned(), "it"),
            length => (format!("{length} statements"), "them"),
        };
        let mut evidence = vec![format!("{}: `{name}`", self.span(&block.first))];
        for (place, params) in block.others.iter().take(MAX_PLACES) {
            evidence.push(format!("{}: `{}`{}", self.span(place), self.name(place.code), differences(params)));
        }
        evidence.extend(more(block.others.len()));
        Some(Finding {
            rule: &RULE,
            // By its first statement: two functions may share several blocks.
            key: format!(
                "{}~{}({})",
                self.key(block.first.code),
                self.key(second.code),
                snippet(block.first.code.text(block.first.nodes.start), MAX_TEXT)
            ),
            at: self.at(&block.first),
            message: if functions.len() == 1 {
                format!("`{name}` repeats {what} in {} places", block.others.len() + 1)
            } else {
                format!("{} share {what}", self.names(functions.into_iter()))
            },
            evidence,
            fix: format!(
                "extract {them} into a {}{}{} {}, and use it in each",
                if block.form == Form::Element {
                    "component"
                } else {
                    self.noun(block.places().map(|place| place.code))
                },
                takes(&block.params),
                match block.gives_back() {
                    values if values.is_empty() => String::new(),
                    values => {
                        let word = if block.params.is_empty() { "that" } else { "and" };
                        format!(" {word} gives back {},", values.join(" and "))
                    }
                },
                self.home(block.places().map(|place| place.code))
            ),
            legit_if: "the places are alike by chance and each will change for reasons of its own".to_owned(),
            autofix: Vec::new(),
        })
    }

    /// Files of two directories that go in pairs, or of one.
    fn files(&self, pairs: &[&Twins<'_, '_>]) -> Option<Finding> {
        let (&pair, others) = pairs.split_first()?;
        let (first, second) = (pair.first.file(), pair.second.file());
        let both = format!("{first} and {second}");
        let evidence = pairs.iter().take(MAX_PLACES).map(|twins| {
            let (name, lines) = (self.name(twins.first), twins.lines);
            let (at, other) = (&twins.first.body.at, &twins.second.body.at);
            format!("{} of {lines} lines of code are in both files, such as `{name}` at {at} and {other}", twins.shared)
        });
        let evidence: Vec<String> = evidence.chain(more(pairs.len())).collect();
        Some(Finding {
            rule: &RULE,
            key: format!("{first}~{second}"),
            at: pair.first.body.at.clone(),
            message: match others.len() {
                0 => format!("{both} are mostly the same code"),
                1 => format!("{both} are mostly the same code, and so is 1 more pair of files beside them"),
                more => format!("{both} are mostly the same code, and so are {more} more pairs of files beside them"),
            },
            evidence,
            fix: "keep what both have in one module, and in each file only what differs".to_owned(),
            legit_if: "one is a copy that is kept apart on purpose, such as a fork for another protocol".to_owned(),
            autofix: Vec::new(),
        })
    }

    /// The class that keeps what uses `this`: that of all the members, or one between them and the class that they
    /// all extend, since the fields and `super` of the members are not there in that one.
    fn class_of(&self, members: &[&Code<'_>]) -> Option<String> {
        let shared = |class: fn(&Class) -> Option<&SymbolKey>| {
            let of = |code: &&Code<'_>| self.index.class_of(code.body).and_then(class);
            let first = members.first().and_then(of)?;
            members.iter().all(|code| of(code) == Some(first)).then_some(first)
        };
        if !members.iter().any(|code| code.has(0..code.len(), CodeKind::This)) {
            return None;
        }
        let own = shared(|class| Some(&class.key)).map(|class| format!("in class `{}`", class.name));
        let base = || shared(|class| class.extends.as_ref());
        own.or_else(|| Some(format!("in a class between them and `{}`", base()?.name)))
    }

    fn noun<'c>(&self, members: impl Iterator<Item = &'c Code<'c>>) -> &'static str {
        if self.class_of(&members.collect::<Vec<_>>()).is_some() { "method" } else { "function" }
    }

    /// Where a function for code of all of these can live.
    fn home<'c>(&self, members: impl Iterator<Item = &'c Code<'c>>) -> String {
        let members: Vec<_> = members.collect();
        if let Some(class) = self.class_of(&members) {
            return class;
        }
        let files: BTreeSet<&str> = members.iter().map(|code| &*code.body.at.file).collect();
        // In the package that all the others depend on, if one of them is.
        let is_shared = files.iter().any(|home| files.iter().all(|file| self.index.reaches(file, home)));
        // The files are sorted, so what the first and the last have in common, all have.
        let (first, last) = (files.first().copied().unwrap_or(""), files.last().copied().unwrap_or(""));
        let same = first.split_inclusive('/').zip(last.split_inclusive('/')).take_while(|(x, y)| x == y);
        let common: String = same.map(|(part, _)| part).collect();
        match common.strip_suffix('/') {
            _ if files.len() == 1 => "in this file".to_owned(),
            _ if !is_shared => "in a package that they all depend on".to_owned(),
            // `src` alone says nothing.
            Some(dir) if dir.contains('/') => format!("in a module of `{dir}`"),
            _ => "in a shared module".to_owned(),
        }
    }
}

/// How many places are not listed.
fn more(places: usize) -> Option<String> {
    let left = places.saturating_sub(MAX_PLACES);
    (left > 0).then(|| format!("and {left} more"))
}

/// ` has "h" for "m"`, or nothing.
fn differences(params: &[Param]) -> String {
    let texts = params.iter().map(|param| {
        let text = |text: &str| format!("`{}`", snippet(text, MAX_TEXT));
        match (param.a.as_str(), param.b.as_str()) {
            ("", "") => "another type".to_owned(),
            (a, b) if a == b => format!("its own {}", text(a)),
            (a, "") => format!("nothing for {}", text(a)),
            ("", b) => format!("{} on top", text(b)),
            (a, b) => format!("{} for {}", text(b), text(a)),
        }
    });
    let mut texts: Vec<String> = texts.collect();
    let more = texts.len().saturating_sub(MAX_DIFFERENCES);
    if more > 0 {
        texts.truncate(MAX_DIFFERENCES);
        texts.push(format!("and {more} more"));
    }
    if texts.is_empty() { String::new() } else { format!(" has {}", texts.join(", ")) }
}

/// What the shared function takes for the differences.
fn takes(params: &[Param]) -> String {
    let parts: Vec<String> = params
        .iter()
        .take(MAX_DIFFERENCES)
        .map(|param| {
            let text = snippet(if param.a.is_empty() { &param.b } else { &param.a }, MAX_TEXT);
            match param.need {
                // `t("Save")` stays with its text, and so does an object that has it.
                Need::Key if text.starts_with(['<', '{']) || text.ends_with([')', '`']) => {
                    format!("a value for `{text}`")
                }
                Need::Value => format!("a value for `{text}`"),
                Need::Key => format!("a name or function for `{text}`"),
                Need::Type if text.is_empty() => "a type that fits all of them".to_owned(),
                Need::Type => format!("a type for `{text}`"),
                Need::Function => format!("a callback for `{text}`"),
                Need::Base => format!("a base class with `{text}`"),
                Need::Part | Need::Step | Need::Impossible => format!("an option for `{text}`"),
            }
        })
        .collect();
    let more = match params.len().saturating_sub(MAX_DIFFERENCES) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    if parts.is_empty() { String::new() } else { format!(" that takes {}{more}", parts.join(", ")) }
}
