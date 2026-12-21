use tsrs_ast::{self as ast, Kind, Node, NodeFlags};
use tsrs_checker::types::TypeFlags;
use tsrs_core::P;

use super::{Extractor, contains_ascii_ci, declared_in_libs, is_top_level_var, member_or_ident, source_text};
use crate::facts::{ConfigField, ConfigLoad, ConfigType, SymbolKey};

const CONFIG_SUFFIXES: &[&str] = &[
    "Config",
    "Configuration",
    "Settings",
    "Options",
    "Opts",
    "Env",
    "Environment",
    "Args",
    "Arguments",
    "Cli",
    "Flags",
    "Preferences",
    "Prefs",
    "ConfigSchema",
    "SettingsSchema",
    "OptionsSchema",
    "EnvSchema",
];

const ZOD_PARSE_METHODS: &[&str] = &["parse", "safeParse", "parseAsync", "safeParseAsync"];
const STRONG_CONFIG_LOADERS: &[&str] = &["cleanEnv", "cosmiconfig", "cosmiconfigSync", "convict", "dotenv"];
const GENERIC_LOADER_EXACT: &[&str] = &["opts", "options", "config", "env", "flags", "args", "parse"];
const GENERIC_LOADER_PREFIXES: &[&str] =
    &["parse", "load", "read", "decode", "getconfig", "getoptions", "getsettings", "getenv"];

impl Extractor<'_> {
    pub(super) fn config_interface(&mut self, interface: P<Node>) {
        if interface.flags().contains(NodeFlags::Ambient)
            || interface.symbol().is_none_or(|sym| sym.declarations().len() != 1)
        {
            return;
        }
        let Some(key) = self.decl_key(interface) else {
            return;
        };
        let fields = self.property_signature_fields(interface.members());
        self.push_config_type(key, fields);
    }

    pub(super) fn config_type_alias(&mut self, alias: P<Node>) {
        if alias.flags().contains(NodeFlags::Ambient) {
            return;
        }
        let Some(body) = alias.as_type_alias_declaration().type_.get() else {
            return;
        };
        let body = ast::skip_type_parentheses(body);
        if body.kind() != Kind::TypeLiteral {
            return;
        }
        let Some(key) = self.decl_key(alias) else {
            return;
        };
        let fields = self.property_signature_fields(body.members());
        self.push_config_type(key, fields);
    }

    pub(super) fn config_class(&mut self, class: P<Node>) {
        if class.flags().contains(NodeFlags::Ambient) || ast::has_decorators(class) {
            return;
        }
        let Some(key) = self.decl_key(class) else {
            return;
        };
        let mut fields = Vec::new();
        for &member in class.members() {
            match member.kind() {
                Kind::PropertyDeclaration => {
                    if !ast::has_decorators(member)
                        && let Some(field) = self.config_field(member)
                    {
                        fields.push(field);
                    }
                }
                Kind::Constructor => {
                    for &param in member.parameters() {
                        if ast::is_parameter_property_declaration(param, member)
                            && let Some(field) = self.config_field(param)
                        {
                            fields.push(field);
                        }
                    }
                }
                _ => {}
            }
        }
        self.push_config_type(key, fields);
    }

    /// Detects module-level `const AppConfigSchema = z.object({ ... })` (including chained `.strict()` / `.partial()`).
    pub(super) fn config_zod_schema(&mut self, declaration: P<Node>) {
        // Explicit `z.ZodType<SomeInterface>` annotations mean parsed values carry `SomeInterface`'s field symbols,
        // not the object literal's property assignments; `config_load_call` tracks `SomeInterface` directly.
        if declaration.type_node().is_some() || !is_top_level_var(declaration) {
            return;
        }
        let Some(init) = declaration.initializer() else {
            return;
        };
        let Some(shape) = self.zod_object_shape(init) else {
            return;
        };
        let Some(key) = self.decl_key(declaration) else {
            return;
        };
        let mut fields = Vec::new();
        for &prop in shape.as_object_literal_expression().properties.nodes() {
            if prop.kind() != Kind::PropertyAssignment {
                continue;
            }
            let Some(name) = prop.name().filter(|n| n.kind() != Kind::ComputedPropertyName) else {
                continue;
            };
            let Some(field_key) = self.decl_key(prop) else {
                continue;
            };
            let nested = prop.initializer().map_or_else(Vec::new, |expr| self.zod_nested_schemas(expr));
            fields.push(ConfigField {
                key: field_key,
                at: self.loc(name),
                deprecated: ast::is_deprecated_declaration(prop),
                nested,
            });
        }
        self.push_config_type(key, fields);
    }

    /// Records production calls that load or parse a configuration type (`ConfigSchema.parse(...)`,
    /// `loadConfig<AppConfig>()`, `toml.parse(...)`, `envalid.cleanEnv(...)`, etc.).
    pub(super) fn config_load_call(&mut self, call: P<Node>) {
        let Some(callee) = call.expression().map(ast::skip_parentheses) else {
            return;
        };
        // 1. `ConfigSchema.parse(input)` / `.safeParse(...)` (skip when explicit type args like `parser.parse<AppConfig>`)
        if call.type_arguments().is_empty()
            && callee.kind() == Kind::PropertyAccessExpression
            && callee.name().is_some_and(|name| ZOD_PARSE_METHODS.contains(&name.text()))
            && let Some(receiver) = callee.expression()
            && let Some(schema_decl) =
                self.resolve_chained_ident_decl(receiver).filter(|d| d.kind() == Kind::VariableDeclaration)
        {
            let strong_source = call.arguments().first().is_some_and(|&arg| is_env_or_config_input(arg));
            if let Some(type_node) = schema_decl.type_node() {
                // `const Schema: z.ZodType<MyConfig> = ...`: load targets `MyConfig`.
                for target in self.type_node_targets(type_node) {
                    self.facts.config_loads.push(ConfigLoad { target, at: self.loc(call), strong_source });
                }
            } else if let Some(target) = self.decl_key(schema_decl) {
                self.facts.config_loads.push(ConfigLoad { target, at: self.loc(call), strong_source });
            }
            return;
        }
        // 2. Generic config/options loader call `loadConfig<AppConfig>(...)`, `hub.opts<HubOptions>()`, etc.
        if !call.type_arguments().is_empty() {
            let strong_source = is_strong_loader_text(source_text(callee));
            if strong_source || is_generic_config_loader_name(callee) {
                for &arg in call.type_arguments() {
                    for target in self.type_node_targets(arg) {
                        self.facts.config_loads.push(ConfigLoad { target, at: self.loc(call), strong_source });
                    }
                }
            }
            return;
        }
        // 3. Non-generic strong config loader call `loadConfig()`, `readAppConfig()`, `cleanEnv(...)`, etc.
        if let Some(name) = member_or_ident(callee).map(|n| n.text())
            && is_non_generic_config_loader_name(name)
        {
            let return_type = self.checker.get_type_at_location(call);
            let mut targets = Vec::new();
            self.collect_type_targets(return_type, 0, &mut targets);
            targets.sort();
            targets.dedup();
            for target in targets {
                self.facts.config_loads.push(ConfigLoad { target, at: self.loc(call), strong_source: false });
            }
        }
    }

    /// Records `JSON.parse(...) as AppConfig` / `yaml.parse(...) as AppConfig` assertions in production code.
    pub(super) fn config_load_assertion(&mut self, node: P<Node>) {
        let Some(expr) = node.expression().map(ast::skip_parentheses) else {
            return;
        };
        if expr.kind() != Kind::CallExpression {
            return;
        }
        let Some(callee) = expr.expression().map(ast::skip_parentheses) else {
            return;
        };
        let callee_text = source_text(callee);
        let strong_source = is_strong_loader_text(callee_text);
        if !strong_source && callee_text != "JSON.parse" {
            return;
        }
        if let Some(type_node) = node.type_node() {
            for target in self.type_node_targets(type_node) {
                self.facts.config_loads.push(ConfigLoad { target, at: self.loc(node), strong_source });
            }
        }
    }

    fn config_field(&mut self, member: P<Node>) -> Option<ConfigField> {
        let name = member.name().filter(|n| n.kind() != Kind::ComputedPropertyName)?;
        let key = self.decl_key(member)?;
        let nested = member.type_node().map_or_else(Vec::new, |t| self.type_node_targets(t));
        Some(ConfigField { key, at: self.loc(name), deprecated: ast::is_deprecated_declaration(member), nested })
    }

    fn type_node_targets(&mut self, type_node: P<Node>) -> Vec<SymbolKey> {
        let mut out = Vec::new();
        self.collect_type_node_targets(type_node, 0, &mut out);
        out.sort();
        out.dedup();
        out
    }

    fn collect_type_node_targets(&mut self, node: P<Node>, depth: u32, out: &mut Vec<SymbolKey>) {
        if depth > 4 {
            return;
        }
        let node = ast::skip_type_parentheses(node);
        match node.kind() {
            // Primitive, literal, and callable type syntax can never reference a project config type.
            Kind::StringKeyword
            | Kind::NumberKeyword
            | Kind::BooleanKeyword
            | Kind::BigIntKeyword
            | Kind::SymbolKeyword
            | Kind::VoidKeyword
            | Kind::UndefinedKeyword
            | Kind::NullKeyword
            | Kind::NeverKeyword
            | Kind::AnyKeyword
            | Kind::UnknownKeyword
            | Kind::ObjectKeyword
            | Kind::IntrinsicKeyword
            | Kind::ThisType
            | Kind::LiteralType
            | Kind::TemplateLiteralType
            | Kind::FunctionType
            | Kind::ConstructorType => {}
            Kind::TypeLiteral if node.members().is_empty() => {}
            Kind::ArrayType => {
                self.collect_type_node_targets(node.as_array_type_node().element_type(), depth + 1, out);
            }
            Kind::UnionType => {
                for &member in node.as_union_type_node().types().nodes() {
                    self.collect_type_node_targets(member, depth + 1, out);
                }
            }
            Kind::IntersectionType => {
                for &member in node.as_intersection_type_node().types().nodes() {
                    self.collect_type_node_targets(member, depth + 1, out);
                }
            }
            Kind::TupleType => {
                for &element in node.as_tuple_type_node().elements().nodes() {
                    self.collect_type_node_targets(element, depth + 1, out);
                }
            }
            Kind::NamedTupleMember => {
                self.collect_type_node_targets(node.as_named_tuple_member().type_(), depth + 1, out);
            }
            Kind::OptionalType => {
                self.collect_type_node_targets(node.as_optional_type_node().type_(), depth + 1, out);
            }
            Kind::RestType => {
                self.collect_type_node_targets(node.as_rest_type_node().type_(), depth + 1, out);
            }
            Kind::TypeReference => {
                let tr = node.as_type_reference_node();
                if let Some(decl) = self.resolve_decl(tr.type_name)
                    && let Some(key) = self.decl_key(decl)
                {
                    out.push(key);
                    if decl.kind() == Kind::TypeAliasDeclaration
                        && let Some(rhs) = decl.as_type_alias_declaration().type_.get()
                    {
                        self.collect_type_node_targets(rhs, depth + 1, out);
                    }
                }
                for &arg in node.type_arguments() {
                    self.collect_type_node_targets(arg, depth + 1, out);
                }
            }
            _ => {
                let t = self.checker.get_type_from_type_node_exported(node);
                self.collect_type_targets(t, depth, out);
            }
        }
    }

    fn collect_type_targets(&mut self, t: P<tsrs_checker::Type>, depth: u32, out: &mut Vec<SymbolKey>) {
        if depth > 4 {
            return;
        }
        if t.flags().intersects(TypeFlags::UnionOrIntersection) {
            for &part in t.types() {
                self.collect_type_targets(part, depth + 1, out);
            }
            return;
        }
        if let Some(alias) = t.alias().and_then(|alias| alias.symbol())
            && let Some(key) = self.symbol_decl_key(alias)
        {
            out.push(key);
        }
        if let Some(sym) = t.symbol()
            && let Some(key) = self.symbol_decl_key(sym)
        {
            out.push(key);
        }
        for &arg in self.reference_arguments(t) {
            self.collect_type_targets(arg, depth + 1, out);
        }
    }

    /// Unwraps chained calls on `z.object({ ... })` (`.strict()`, `.partial()`, `.default(...)`, `.refine(...)`, etc.)
    /// and returns the `{ ... }` object literal when the root call resolves to a `.d.ts` `z.object` declaration.
    pub(super) fn zod_object_shape(&mut self, expr: P<Node>) -> Option<P<Node>> {
        let mut cur = ast::skip_parentheses(expr);
        for _ in 0..8 {
            if cur.kind() != Kind::CallExpression {
                return None;
            }
            let callee = cur.expression().map(ast::skip_parentheses)?;
            if callee.kind() != Kind::PropertyAccessExpression {
                return None;
            }
            let method = callee.name()?.text();
            if matches!(method, "passthrough" | "catchall") {
                return None;
            }
            if method == "object"
                && let [shape, ..] = cur.arguments()
                && ast::skip_parentheses(*shape).kind() == Kind::ObjectLiteralExpression
            {
                let is_zod = callee
                    .name()
                    .and_then(|name| self.resolve(name))
                    .is_some_and(|sym| declared_in_libs(sym) && is_zod_symbol(sym));
                if is_zod {
                    return Some(ast::skip_parentheses(*shape));
                }
            }
            cur = ast::skip_parentheses(callee.expression()?);
        }
        None
    }

    fn property_signature_fields(&mut self, members: &[P<Node>]) -> Vec<ConfigField> {
        members
            .iter()
            .filter(|member| member.kind() == Kind::PropertySignature)
            .filter_map(|&member| self.config_field(member))
            .collect()
    }

    fn push_config_type(&mut self, key: SymbolKey, fields: Vec<ConfigField>) {
        if !fields.is_empty() {
            let config_named = is_config_name(&key.name);
            self.facts.config_types.push(ConfigType { key, config_named, fields });
        }
    }

    fn zod_nested_schemas(&mut self, expr: P<Node>) -> Vec<SymbolKey> {
        let mut out = Vec::new();
        self.collect_zod_nested_schemas(expr, 0, &mut out);
        out.sort();
        out.dedup();
        out
    }

    fn collect_zod_nested_schemas(&mut self, expr: P<Node>, depth: u32, out: &mut Vec<SymbolKey>) {
        if depth > 6 {
            return;
        }
        let expr = ast::skip_parentheses(expr);
        match expr.kind() {
            Kind::Identifier => {
                if let Some(decl) = self.resolve_decl(expr)
                    && let Some(key) = self.decl_key(decl)
                {
                    out.push(key);
                }
            }
            Kind::CallExpression => {
                let Some(callee) = expr.expression().map(ast::skip_parentheses) else {
                    return;
                };
                if let Some(name) = member_or_ident(callee).map(|n| n.text()) {
                    let args = expr.arguments();
                    match name {
                        "array" | "optional" | "nullable" => {
                            if let Some(&arg) = args.first() {
                                self.collect_zod_nested_schemas(arg, depth + 1, out);
                            }
                        }
                        "record" => match args {
                            [only] => self.collect_zod_nested_schemas(*only, depth + 1, out),
                            [_, value, ..] => self.collect_zod_nested_schemas(*value, depth + 1, out),
                            [] => {}
                        },
                        "union" | "tuple" => {
                            if let Some(&arg) = args.first() {
                                let arg = ast::skip_parentheses(arg);
                                if arg.kind() == Kind::ArrayLiteralExpression {
                                    for &elem in arg.as_array_literal_expression().elements.nodes() {
                                        self.collect_zod_nested_schemas(elem, depth + 1, out);
                                    }
                                }
                            }
                        }
                        "discriminatedUnion" => {
                            if let Some(&arg) = args.get(1) {
                                let arg = ast::skip_parentheses(arg);
                                if arg.kind() == Kind::ArrayLiteralExpression {
                                    for &elem in arg.as_array_literal_expression().elements.nodes() {
                                        self.collect_zod_nested_schemas(elem, depth + 1, out);
                                    }
                                }
                            }
                        }
                        "intersection" => {
                            for &arg in args.iter().take(2) {
                                self.collect_zod_nested_schemas(arg, depth + 1, out);
                            }
                        }
                        _ => {}
                    }
                }
                if callee.kind() == Kind::PropertyAccessExpression
                    && let Some(receiver) = callee.expression()
                {
                    self.collect_zod_nested_schemas(receiver, depth + 1, out);
                }
            }
            _ => {}
        }
    }

    fn resolve_chained_ident_decl(&mut self, expr: P<Node>) -> Option<P<Node>> {
        let mut cur = ast::skip_parentheses(expr);
        for _ in 0..6 {
            match cur.kind() {
                Kind::Identifier => return self.resolve_decl(cur),
                Kind::CallExpression => {
                    let callee = cur.expression().map(ast::skip_parentheses)?;
                    if callee.kind() == Kind::PropertyAccessExpression {
                        cur = ast::skip_parentheses(callee.expression()?);
                        continue;
                    }
                    return None;
                }
                _ => return None,
            }
        }
        None
    }
}

fn is_generic_config_loader_name(callee: P<Node>) -> bool {
    let Some(name) = member_or_ident(callee).map(|n| n.text()) else {
        return false;
    };
    GENERIC_LOADER_EXACT.iter().any(|exact| name.eq_ignore_ascii_case(exact))
        || GENERIC_LOADER_PREFIXES.iter().any(|prefix| starts_with_ascii_ci(name, prefix.as_bytes()))
}

fn is_non_generic_config_loader_name(name: &str) -> bool {
    is_strong_loader_text(name)
        || (["load", "read", "parse"].iter().any(|prefix| starts_with_ascii_ci(name, prefix.as_bytes()))
            && ends_with_ascii_ci(name, b"config"))
}

fn starts_with_ascii_ci(text: &str, prefix: &[u8]) -> bool {
    text.as_bytes().get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn ends_with_ascii_ci(text: &str, suffix: &[u8]) -> bool {
    text.len()
        .checked_sub(suffix.len())
        .and_then(|start| text.as_bytes().get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
}

fn is_config_name(name: &str) -> bool {
    CONFIG_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
}

pub(super) fn is_zod_symbol(symbol: P<tsrs_ast::Symbol>) -> bool {
    symbol.declarations().iter().any(|&decl| {
        let mut cur = decl.parent();
        while let Some(node) = cur {
            if node.kind() == Kind::ModuleDeclaration
                && node.name().is_some_and(|n| contains_ascii_ci(n.text(), b"zod"))
            {
                return true;
            }
            cur = node.parent();
        }
        ast::get_source_file_of_node(decl).is_some_and(|file| contains_ascii_ci(file.file_name(), b"zod"))
    })
}

fn is_env_or_config_input(arg: P<Node>) -> bool {
    let text = source_text(arg);
    text.contains("process.env")
        || text.contains("import.meta.env")
        || text.contains("Deno.env")
        || text.contains("Bun.env")
        || contains_ascii_ci(text, b"config")
}

fn is_strong_loader_text(text: &str) -> bool {
    STRONG_CONFIG_LOADERS.iter().any(|name| text.contains(name))
        || contains_word_ci(text, b"toml")
        || contains_word_ci(text, b"yaml")
        || contains_ascii_ci(text, b"loadconfig")
        || contains_ascii_ci(text, b"readconfig")
        || contains_ascii_ci(text, b"parseconfig")
}

/// Whether `text` contains the lowercase ASCII `word` as a word of an identifier, in any case: `parseToml`,
/// `TOML.parse` and `smol_toml` do, `customLoader` does not.
fn contains_word_ci(text: &str, word: &[u8]) -> bool {
    let bytes = text.as_bytes();
    (0..bytes.len()).any(|start| {
        let Some((head, tail)) = bytes.split_at_checked(start) else {
            return false;
        };
        let Some((window, rest)) = tail.split_at_checked(word.len()) else {
            return false;
        };
        window.eq_ignore_ascii_case(word)
            && (window.first().is_some_and(u8::is_ascii_uppercase)
                || head.last().is_none_or(|byte| !byte.is_ascii_lowercase()))
            && rest.first().is_none_or(|byte| !byte.is_ascii_lowercase())
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{is_non_generic_config_loader_name, is_strong_loader_text};
    use crate::{FileOverride, Options, analyze_overlay};

    #[test]
    fn strong_loaders_name_the_format_as_a_word() {
        for text in ["toml.parse", "TOML.parse", "parseToml", "smol_toml.parse", "jsYaml.load", "parseYAMLFile"] {
            assert!(is_strong_loader_text(text), "{text}");
        }
        for text in ["customLoader", "atomLayer.get", "bottomLine", "Tomlinson.read"] {
            assert!(!is_strong_loader_text(text), "{text}");
        }
    }

    #[test]
    fn non_generic_config_loader_names() {
        for name in [
            "loadConfig",
            "loadAppConfig",
            "readServerConfig",
            "parseRuntimeConfig",
            "cleanEnv",
            "parseToml",
            "cosmiconfigSync",
        ] {
            assert!(is_non_generic_config_loader_name(name), "{name}");
        }
        for name in ["getConfig", "getAppConfig", "load", "parse", "read", "config", "fetchConfig"] {
            assert!(!is_non_generic_config_loader_name(name), "{name}");
        }
    }

    #[test]
    fn zod_combinators_extract_nested_schemas() {
        let dir = crate::tests::TempDir::new("zod-combinators");
        let overlay = BTreeMap::from([
            ("tsconfig.json".to_owned(), FileOverride::Replace(r#"{ "include": ["src"] }"#.to_owned())),
            (
                "src/zod.d.ts".to_owned(),
                FileOverride::Replace(
                    r#"
                    declare module "zod" {
                        export interface ZodType<T> {
                            optional(): ZodType<T | undefined>;
                            default(v: T): ZodType<T>;
                            partial(): ZodType<Partial<T>>;
                            min(n: number): ZodType<T>;
                        }
                        export const z: {
                            string(): ZodType<string>;
                            object<T>(shape: T): ZodType<T>;
                            array<T>(item: ZodType<T>): ZodType<T[]>;
                            record<V>(value: ZodType<V>): ZodType<Record<string, V>>;
                            record<K, V>(key: ZodType<K>, value: ZodType<V>): ZodType<Record<string, V>>;
                            optional<T>(item: ZodType<T>): ZodType<T | undefined>;
                            nullable<T>(item: ZodType<T>): ZodType<T | null>;
                            union<T>(items: readonly ZodType<T>[]): ZodType<T>;
                            discriminatedUnion<T>(key: string, items: readonly ZodType<T>[]): ZodType<T>;
                            tuple<T>(items: readonly ZodType<T>[]): ZodType<T>;
                            intersection<A, B>(a: ZodType<A>, b: ZodType<B>): ZodType<A & B>;
                        };
                    }
                    "#
                    .to_owned(),
                ),
            ),
            (
                "src/config.ts".to_owned(),
                FileOverride::Replace(
                    r#"
                    import { z } from "zod";
                    const A = z.object({ a: z.string() });
                    const B = z.object({ b: z.string() });
                    const C = z.object({ c: z.string() });
                    const D = z.object({ d: z.string() });
                    const E = z.object({ e: z.string() });
                    const F = z.object({ f: z.string() });
                    const G = z.object({ g: z.string() });
                    const H = z.object({ h: z.string() });
                    export const RootConfig = z.object({
                        arr: z.array(A.partial()).min(1),
                        rec: z.record(z.string(), B).optional(),
                        opt: z.optional(C),
                        nul: z.nullable(D),
                        uni: z.union([E, F]),
                        disc: z.discriminatedUnion("kind", [G]),
                        tup: z.tuple([H]),
                        inter: z.intersection(A, B),
                    });
                    "#
                    .to_owned(),
                ),
            ),
        ]);
        let facts = analyze_overlay(dir.path(), &Options { checkers: Some(1) }, &overlay).unwrap();
        let file = facts.files.iter().find(|f| f.path == "src/config.ts").unwrap();
        let root = file.config_types.iter().find(|c| &*c.key.name == "RootConfig").unwrap();
        let nested_by_field: BTreeMap<&str, Vec<&str>> =
            root.fields.iter().map(|f| (&*f.key.name, f.nested.iter().map(|k| &*k.name).collect())).collect();
        assert_eq!(nested_by_field["arr"], ["A"]);
        assert_eq!(nested_by_field["rec"], ["B"]);
        assert_eq!(nested_by_field["opt"], ["C"]);
        assert_eq!(nested_by_field["nul"], ["D"]);
        assert_eq!(nested_by_field["uni"], ["E", "F"]);
        assert_eq!(nested_by_field["disc"], ["G"]);
        assert_eq!(nested_by_field["tup"], ["H"]);
        assert_eq!(nested_by_field["inter"], ["A", "B"]);
    }
}
