use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::facts::{
    BodyShape, Call, Class, FileFacts, FileKind, Function, ImportBinding, Interface, Location, NullCleanup, Package,
    ProgramFacts, Ref, RefKind, SymbolKey,
};

pub(crate) struct Index<'a> {
    pub(crate) facts: &'a ProgramFacts,
    pub(crate) functions: BTreeMap<&'a SymbolKey, &'a Function>,
    pub(crate) classes: BTreeMap<&'a SymbolKey, &'a Class>,
    pub(crate) interfaces: BTreeMap<&'a SymbolKey, &'a Interface>,
    pub(crate) implementers: BTreeMap<&'a SymbolKey, Vec<&'a Class>>,
    pub(crate) extended_interfaces: BTreeSet<&'a SymbolKey>,
    /// The class that declares each member.
    owners: BTreeMap<&'a SymbolKey, &'a Class>,
    tests: BTreeSet<&'a str>,
    calls: BTreeMap<&'a SymbolKey, Vec<&'a Call>>,
    refs: BTreeMap<&'a SymbolKey, Vec<&'a Ref>>,
    sent_as_text: BTreeSet<&'a SymbolKey>,
    null_cleanups: BTreeMap<&'a SymbolKey, Vec<&'a NullCleanup>>,
    reassigned_nullish: BTreeSet<&'a SymbolKey>,
    import_bindings: BTreeMap<&'a SymbolKey, Vec<&'a ImportBinding>>,
    structural_reads: BTreeSet<&'a str>,
    fitted_reads: BTreeSet<&'a SymbolKey>,
    fitted_reads_in_prod: BTreeSet<&'a SymbolKey>,
    untyped_reads: BTreeSet<&'a str>,
    untyped_reads_in_prod: BTreeSet<&'a str>,
    whole_reads: BTreeSet<&'a SymbolKey>,
    whole_reads_in_prod: BTreeSet<&'a SymbolKey>,
    open_origin: BTreeSet<&'a SymbolKey>,
    name_compares: BTreeSet<&'a str>,
}

impl<'a> Index<'a> {
    pub(crate) fn new(facts: &'a ProgramFacts) -> Self {
        // References outnumber all other facts, so grouping them takes as long as the rest of the index.
        std::thread::scope(|scope| {
            let refs = scope.spawn(|| refs_by_target(facts));
            let index = Self::without_refs(facts);
            let refs = refs.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            Index { refs, ..index }
        })
    }

    fn without_refs(facts: &'a ProgramFacts) -> Self {
        let mut index = Index {
            facts,
            functions: BTreeMap::new(),
            classes: BTreeMap::new(),
            interfaces: BTreeMap::new(),
            implementers: BTreeMap::new(),
            extended_interfaces: BTreeSet::new(),
            owners: BTreeMap::new(),
            tests: BTreeSet::new(),
            calls: BTreeMap::new(),
            refs: BTreeMap::new(),
            sent_as_text: BTreeSet::new(),
            null_cleanups: BTreeMap::new(),
            reassigned_nullish: BTreeSet::new(),
            import_bindings: BTreeMap::new(),
            structural_reads: BTreeSet::new(),
            fitted_reads: BTreeSet::new(),
            fitted_reads_in_prod: BTreeSet::new(),
            untyped_reads: BTreeSet::new(),
            untyped_reads_in_prod: BTreeSet::new(),
            whole_reads: BTreeSet::new(),
            whole_reads_in_prod: BTreeSet::new(),
            open_origin: BTreeSet::new(),
            name_compares: BTreeSet::new(),
        };
        for file in &facts.files {
            index.functions.extend(file.functions.iter().map(|function| (&function.key, function)));
            index.classes.extend(file.classes.iter().map(|class| (&class.key, class)));
            index.interfaces.extend(file.interfaces.iter().map(|interface| (&interface.key, interface)));
            index.extended_interfaces.extend(&file.extended_interfaces);
            index.reassigned_nullish.extend(&file.reassigned_nullish);
            index.sent_as_text.extend(&file.sent_as_text);
            if matches!(file.kind, FileKind::Test | FileKind::Support) {
                index.tests.insert(&file.path);
            }
            for call in &file.calls {
                index.calls.entry(&call.callee).or_default().push(call);
            }
            for cleanup in &file.null_cleanups {
                index.null_cleanups.entry(&cleanup.param).or_default().push(cleanup);
            }
            for binding in &file.import_bindings {
                index.import_bindings.entry(&binding.target).or_default().push(binding);
            }
            index.structural_reads.extend(file.structural_reads.iter().map(String::as_str));
            index.fitted_reads.extend(&file.fitted_reads);
            index.untyped_reads.extend(file.untyped_reads.iter().map(String::as_str));
            index.whole_reads.extend(&file.whole_reads);
            index.open_origin.extend(&file.open_origin);
            if file.is_production() {
                index.fitted_reads_in_prod.extend(&file.fitted_reads);
                index.untyped_reads_in_prod.extend(file.untyped_reads.iter().map(String::as_str));
                index.whole_reads_in_prod.extend(&file.whole_reads);
            }
            index.name_compares.extend(file.name_compares.iter().map(String::as_str));
        }
        for &class in index.classes.values() {
            index.owners.extend(class.members.iter().map(|member| (&member.key, class)));
            if let Some(base) = &class.extends {
                index.implementers.entry(base).or_default().push(class);
            }
            for entry in &class.implements {
                index.implementers.entry(&entry.target).or_default().push(class);
            }
        }
        for interface in index.interfaces.values() {
            index.extended_interfaces.extend(&interface.extends);
        }
        // Propagate `whole_reads`, `whole_reads_in_prod`, and `open_origin` (seeded with `public_inputs`)
        // transitively through interface containment edges (`Outer -> Inner`).
        propagate_contained(&index.interfaces, &mut index.whole_reads);
        propagate_contained(&index.interfaces, &mut index.whole_reads_in_prod);
        index.open_origin.extend(&facts.public_inputs);
        propagate_contained(&index.interfaces, &mut index.open_origin);
        index
    }

    /// Files that are not tests, support code or generated code.
    pub(crate) fn production_files(&self) -> impl Iterator<Item = &'a FileFacts> + use<'a> {
        self.facts.files.iter().filter(|file| file.is_production())
    }

    /// Groups of two or more functions with the same code.
    pub(crate) fn exact_copies(&self) -> impl Iterator<Item = Vec<&'a BodyShape>> {
        let mut groups: BTreeMap<u64, Vec<&BodyShape>> = BTreeMap::new();
        for body in self.production_files().flat_map(|file| &file.bodies) {
            if let Some(hash) = body.hash.filter(|_| !self.is_sent_as_text(&body.key)) {
                groups.entry(hash).or_default().push(body);
            }
        }
        let groups = groups.into_values().flat_map(by_contract).filter(|copies| copies.len() > 1);
        groups.map(|mut copies| {
            copies.sort_by_key(|&body| {
                (body.nested, !self.is_public(&body.key), !body.exported, body.deprecated, &body.at)
            });
            copies
        })
    }

    pub(crate) fn calls_of(&self, key: &SymbolKey) -> &[&'a Call] {
        self.calls.get(key).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn refs_of(&self, key: &SymbolKey) -> &[&'a Ref] {
        self.refs.get(key).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn null_cleanups_of(&self, key: &SymbolKey) -> &[&'a NullCleanup] {
        self.null_cleanups.get(key).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn is_reassigned_nullish(&self, key: &SymbolKey) -> bool {
        self.reassigned_nullish.contains(key)
    }

    pub(crate) fn import_bindings_of(&self, key: &SymbolKey) -> &[&'a ImportBinding] {
        self.import_bindings.get(key).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn owner_of(&self, member: &SymbolKey) -> Option<&'a Class> {
        self.owners.get(member).copied()
    }

    /// The class whose `this` a function uses.
    pub(crate) fn class_of(&self, body: &BodyShape) -> Option<&'a Class> {
        self.owner_of(&body.key).or_else(|| self.classes.get(body.class.as_ref()?).copied())
    }

    /// Whether code sends the text of the function elsewhere, where nothing that it could call would be there.
    pub(crate) fn is_sent_as_text(&self, function: &SymbolKey) -> bool {
        self.sent_as_text.contains(function)
    }

    pub(crate) fn in_test(&self, at: &Location) -> bool {
        self.tests.contains(at.file.as_ref())
    }

    pub(crate) fn is_public(&self, key: &SymbolKey) -> bool {
        self.facts.public.contains(key)
    }

    pub(crate) fn is_public_input(&self, key: &SymbolKey) -> bool {
        self.facts.public_inputs.contains(key)
    }

    pub(crate) fn is_open_origin(&self, key: &SymbolKey) -> bool {
        self.open_origin.contains(key)
    }

    pub(crate) fn propagate_contained(&self, set: &mut BTreeSet<&'a SymbolKey>) {
        propagate_contained(&self.interfaces, set);
    }

    pub(crate) fn used_as_value(&self, key: &SymbolKey) -> bool {
        self.refs_of(key).iter().any(|reference| matches!(reference.kind, RefKind::Read | RefKind::Escape))
    }

    /// Whether code may read the property `name` without naming a particular class member.
    pub(crate) fn read_structurally(&self, name: &str) -> bool {
        self.structural_reads.contains(name)
    }

    /// Whether code may read the class field `field` without naming it: through a type its class fits, or through
    /// a type that says nothing about the classes it holds.
    pub(crate) fn field_read_structurally(&self, field: &SymbolKey) -> bool {
        self.fitted_reads.contains(field) || self.untyped_reads.contains(&*field.name)
    }

    pub(crate) fn field_read_structurally_in_prod(&self, field: &SymbolKey) -> bool {
        self.fitted_reads_in_prod.contains(field) || self.untyped_reads_in_prod.contains(&*field.name)
    }

    pub(crate) fn read_whole(&self, class: &SymbolKey) -> bool {
        self.whole_reads.contains(class)
    }

    pub(crate) fn read_whole_in_prod(&self, key: &SymbolKey) -> bool {
        self.whole_reads_in_prod.contains(key)
    }

    pub(crate) fn name_compared(&self, name: &str) -> bool {
        self.name_compares.contains(name)
    }

    fn package(&self, file: &str) -> Option<(&str, &Package)> {
        let packages = &self.facts.packages;
        let mut dir = file;
        while let Some((above, _)) = dir.rsplit_once('/') {
            if let Some((key, package)) = packages.get_key_value(above) {
                return Some((key, package));
            }
            dir = above;
        }
        packages.get_key_value("").map(|(key, package)| (key.as_str(), package))
    }

    /// Whether code in `from` can import from `to`: from its own package or from one that it depends on.
    pub(crate) fn reaches(&self, from: &str, to: &str) -> bool {
        match (self.package(from), self.package(to)) {
            (Some((dir, package)), Some((other_dir, other))) => {
                dir == other_dir || package.dependencies.contains(&other.name)
            }
            (None, None) => true,
            _ => false,
        }
    }

    /// Whether both can import from a third package of the project.
    pub(crate) fn has_common_dependency(&self, a: &str, b: &str) -> bool {
        let (Some((_, a)), Some((_, b))) = (self.package(a), self.package(b)) else {
            return false;
        };
        let both_use = |own: &Package| a.dependencies.contains(&own.name) && b.dependencies.contains(&own.name);
        self.facts.packages.values().any(both_use)
    }

    /// Walks `start` and its project `extends` chain up to 32 classes deep, stopping on any cycle.
    pub(crate) fn ancestors(&self, start: &SymbolKey) -> impl Iterator<Item = &'a Class> + use<'_, 'a> {
        let mut seen = BTreeSet::new();
        std::iter::successors(self.classes.get(start).copied(), move |class| {
            seen.insert(&class.key);
            class.extends.as_ref().filter(|base| !seen.contains(base)).and_then(|base| self.classes.get(base).copied())
        })
        .take(32)
    }

    /// Transitive project subclasses extending `root`, guarded against cycles.
    pub(crate) fn subclasses(&self, root: &SymbolKey) -> Vec<&'a Class> {
        let Some((&root_key, _)) = self.implementers.get_key_value(root) else {
            return Vec::new();
        };
        let mut seen = BTreeSet::from([root_key]);
        let mut stack = vec![root_key];
        let mut result = Vec::new();
        while let Some(cur) = stack.pop() {
            let Some(children) = self.implementers.get(cur) else {
                continue;
            };
            for &sub in children {
                if sub.extends.as_ref() == Some(cur) && seen.insert(&sub.key) {
                    result.push(sub);
                    stack.push(&sub.key);
                }
            }
        }
        result
    }
}

/// Splits copies that promise different things: a caller of one cannot call the other. A copy that promises nothing
/// beyond its code goes with the first.
fn by_contract(copies: Vec<&BodyShape>) -> Vec<Vec<&BodyShape>> {
    let mut groups: Vec<(Option<u64>, Vec<&BodyShape>)> = Vec::new();
    // Those that promise something first, so that the others can go with them.
    let (declared, inferred): (Vec<_>, Vec<_>) = copies.into_iter().partition(|copy| copy.contract.is_some());
    for copy in declared {
        match groups.iter_mut().find(|(contract, _)| *contract == copy.contract) {
            Some((_, group)) => group.push(copy),
            None => groups.push((copy.contract, vec![copy])),
        }
    }
    match groups.first_mut() {
        Some((_, first)) => first.extend(inferred),
        None => groups.push((None, inferred)),
    }
    groups.into_iter().map(|(_, group)| group).collect()
}

fn refs_by_target(facts: &ProgramFacts) -> BTreeMap<&SymbolKey, Vec<&Ref>> {
    let mut refs: BTreeMap<&SymbolKey, Vec<&Ref>> = BTreeMap::new();
    for reference in facts.files.iter().flat_map(|file| &file.refs) {
        refs.entry(&reference.to).or_default().push(reference);
    }
    refs
}

fn propagate_contained<'a>(interfaces: &BTreeMap<&'a SymbolKey, &'a Interface>, set: &mut BTreeSet<&'a SymbolKey>) {
    let mut stack: Vec<&'a SymbolKey> = set.iter().copied().collect();
    while let Some(cur) = stack.pop() {
        let Some(iface) = interfaces.get(cur) else {
            continue;
        };
        for child in &iface.contained_types {
            if set.insert(child) {
                stack.push(child);
            }
        }
    }
}
