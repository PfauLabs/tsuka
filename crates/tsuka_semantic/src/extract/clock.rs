use tsrs_ast::{self as ast, Kind, Node};
use tsrs_core::P;

use super::{Extractor, ascend_parens, member_or_ident, static_member_names, string_literal};
use crate::facts::{FileKind, SymbolKey};

impl Extractor<'_> {
    /// In a test or support file: tracks fake-timer installation helpers and intra-file helper call edges, and in
    /// test files also whether there are test cases.
    pub(super) fn test_or_support_call(&mut self, call: P<Node>) {
        if is_fake_timers_call(call) {
            self.record_fake_timers_site(call);
        }
        if let Some(caller) = self.enclosing_helper_key(call)
            && let Some(target) = call.expression().and_then(member_or_ident)
            && let Some(sym) = self.resolve(target)
            && let Some(callee) = self.callable_or_method_key(sym)
            && callee.file == self.path
            && callee != caller
        {
            self.test_helper_edges.push((caller, callee));
        }
        if self.facts.kind == FileKind::Test && call.expression().is_some_and(is_test_case_callee) {
            self.facts.test_cases = true;
        }
    }

    /// In a test or support file: detects direct monkey-patching of global timer properties
    /// (`globalThis.setTimeout = ...`, `Date.now = ...`, etc.).
    pub(super) fn test_or_support_assignment(&mut self, binary: P<Node>) {
        if is_global_timer_assignment(binary) {
            self.record_fake_timers_site(binary);
        }
    }

    /// Propagates `fake_timer_helpers` backwards along intra-file helper call edges so wrapper helpers
    /// (e.g. `runWithFakedTimers` calling `overwriteGlobals`) are recognized as installing fake timers.
    pub(super) fn propagate_fake_timer_helpers(&mut self) {
        if self.facts.fake_timer_helpers.is_empty() || self.test_helper_edges.is_empty() {
            return;
        }
        loop {
            let mut changed = false;
            for (caller, callee) in &self.test_helper_edges {
                if self.facts.fake_timer_helpers.contains(callee)
                    && self.facts.fake_timer_helpers.insert(caller.clone())
                {
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    fn record_fake_timers_site(&mut self, node: P<Node>) {
        if let Some(helper) = self.enclosing_helper_key(node) {
            self.facts.fake_timer_helpers.insert(helper);
        } else if self.facts.kind == FileKind::Test {
            self.facts.fake_timers = true;
        }
    }

    /// Key of the innermost named function, method, or variable-bound function enclosing `node` (skipping anonymous
    /// callbacks such as `beforeEach(() => ...)` or `it("...", () => ...)`).
    fn enclosing_helper_key(&mut self, node: P<Node>) -> Option<SymbolKey> {
        let mut cur = ast::get_containing_function(node);
        while let Some(func) = cur {
            match func.kind() {
                Kind::FunctionDeclaration | Kind::MethodDeclaration => return self.decl_key(func),
                Kind::ArrowFunction | Kind::FunctionExpression => {
                    if let Some((parent, child)) = ascend_parens(func)
                        && parent.kind() == Kind::VariableDeclaration
                        && parent.initializer() == Some(child)
                    {
                        return self.decl_key(parent);
                    }
                }
                _ => {}
            }
            cur = ast::get_containing_function(func);
        }
        None
    }
}

fn is_fake_timers_call(call: P<Node>) -> bool {
    let Some(callee) = call.expression().map(ast::skip_parentheses) else {
        return false;
    };
    if member_or_ident(callee).is_some_and(|name| name.kind() == Kind::Identifier && name.text() == "useFakeTimers") {
        return true;
    }
    is_define_global_timer_property(call)
}

fn is_define_global_timer_property(call: P<Node>) -> bool {
    if call.expression().and_then(static_member_names) != Some(("Object", "defineProperty")) {
        return false;
    }
    let [target, prop, ..] = call.arguments() else {
        return false;
    };
    let target = ast::skip_parentheses(*target);
    if target.kind() != Kind::Identifier {
        return false;
    }
    let Some(prop_name) = string_literal(*prop) else {
        return false;
    };
    (is_global_object_name(target.text()) && is_global_timer_prop(prop_name))
        || (target.text() == "Date" && prop_name == "now")
}

fn is_global_timer_assignment(binary: P<Node>) -> bool {
    let data = binary.as_binary_expression();
    if data.operator_token.kind() != Kind::EqualsToken {
        return false;
    }
    let left = ast::skip_parentheses(data.left);
    if let Some((obj, prop)) = static_member_names(left) {
        return (is_global_object_name(obj) && is_global_timer_prop(prop)) || (obj == "Date" && prop == "now");
    }
    left.kind() == Kind::PropertyAccessExpression
        && left.name().is_some_and(|name| name.text() == "now")
        && left
            .expression()
            .and_then(static_member_names)
            .is_some_and(|(obj, prop)| is_global_object_name(obj) && prop == "Date")
}

fn is_global_object_name(name: &str) -> bool {
    matches!(name, "globalThis" | "global" | "window")
}

fn is_global_timer_prop(name: &str) -> bool {
    matches!(name, "setTimeout" | "setInterval" | "Date")
}

pub(super) fn const_number(node: P<Node>) -> Option<f64> {
    const_number_capped(node, 0)
}

fn const_number_capped(node: P<Node>, depth: u32) -> Option<f64> {
    const MAX_DEPTH: u32 = 32;
    if depth > MAX_DEPTH {
        return None;
    }
    let node = ast::skip_parentheses(node);
    match node.kind() {
        Kind::NumericLiteral => node.text().parse().ok(),
        Kind::PrefixUnaryExpression => {
            let data = node.as_prefix_unary_expression();
            let value = const_number_capped(data.operand, depth + 1)?;
            match data.operator {
                Kind::MinusToken => Some(-value),
                Kind::PlusToken => Some(value),
                _ => None,
            }
        }
        Kind::BinaryExpression => {
            let data = node.as_binary_expression();
            let left = const_number_capped(data.left, depth + 1)?;
            let right = const_number_capped(data.right.get(), depth + 1)?;
            match data.operator_token.kind() {
                Kind::AsteriskToken => Some(left * right),
                Kind::SlashToken if right != 0.0 => Some(left / right),
                Kind::PlusToken => Some(left + right),
                Kind::MinusToken => Some(left - right),
                _ => None,
            }
        }
        _ => None,
    }
}

/// A loop that only counts: `for (let i = 0; i < 3; i++)`. One that ends when something has happened polls for it.
pub(super) fn is_step_loop(node: P<Node>) -> bool {
    let condition = match node.kind() {
        Kind::WhileStatement => node.expression(),
        Kind::ForStatement => node.as_for_statement().condition(),
        _ => None,
    };
    condition.is_some_and(|condition| counts(node, condition)) && !may_leave(node)
}

/// Whether `condition` only looks at a number that `node`, its loop, steps: `i < 3` or `i--`, but not `rows.length < 3`.
fn counts(node: P<Node>, condition: P<Node>) -> bool {
    let condition = ast::skip_parentheses(condition);
    let sides = match condition.kind() {
        Kind::BinaryExpression => {
            let data = condition.as_binary_expression();
            if matches!(data.operator_token.kind(), Kind::AmpersandAmpersandToken | Kind::BarBarToken) {
                return false;
            }
            [Some(data.left), Some(data.right.get())]
        }
        _ => [Some(condition), None],
    };
    sides.into_iter().flatten().any(|side| {
        let counter = stepped(side).unwrap_or(side);
        counter.kind() == Kind::Identifier && steps(node, counter.text())
    })
}

/// `i` of `i++`, `--i` or `i += 1`.
fn stepped(node: P<Node>) -> Option<P<Node>> {
    let is_step = |operator| matches!(operator, Kind::PlusPlusToken | Kind::MinusMinusToken);
    match node.kind() {
        Kind::PrefixUnaryExpression => {
            let data = node.as_prefix_unary_expression();
            is_step(data.operator).then_some(data.operand)
        }
        Kind::PostfixUnaryExpression => {
            let data = node.as_postfix_unary_expression();
            is_step(data.operator).then_some(data.operand)
        }
        Kind::BinaryExpression => {
            let data = node.as_binary_expression();
            matches!(
                data.operator_token.kind(),
                Kind::PlusEqualsToken | Kind::MinusEqualsToken | Kind::AsteriskEqualsToken | Kind::SlashEqualsToken
            )
            .then_some(data.left)
        }
        _ => None,
    }
}

fn steps(node: P<Node>, counter: &str) -> bool {
    stepped(node).is_some_and(|name| name.kind() == Kind::Identifier && name.text() == counter)
        || node.for_each_child(&mut |child| steps(child, counter))
}

/// Whether a `break` or `return` may end the loop.
fn may_leave(node: P<Node>) -> bool {
    matches!(node.kind(), Kind::BreakStatement | Kind::ReturnStatement)
        || (!ast::is_function_like(node) && node.for_each_child(&mut |child| may_leave(child)))
}

/// Whether `callee` invokes `it`, `test`, `describe` or `suite` (including `.only`, `.each(...)`,
/// parenthesized expressions, and conditional expressions like `(isLinux ? test : test.skip)`).
pub(super) fn is_test_case_callee(node: P<Node>) -> bool {
    is_test_case_callee_capped(node, 0)
}

fn is_test_case_callee_capped(node: P<Node>, depth: u32) -> bool {
    const MAX_DEPTH: u32 = 32;
    if depth > MAX_DEPTH {
        return false;
    }
    match node.kind() {
        Kind::Identifier => matches!(node.text(), "it" | "test" | "describe" | "suite"),
        Kind::ParenthesizedExpression | Kind::PropertyAccessExpression | Kind::CallExpression => {
            node.expression().is_some_and(|inner| is_test_case_callee_capped(inner, depth + 1))
        }
        // describe.each`...`
        Kind::TaggedTemplateExpression => {
            is_test_case_callee_capped(node.as_tagged_template_expression().tag, depth + 1)
        }
        Kind::ConditionalExpression => {
            let data = node.as_conditional_expression();
            is_test_case_callee_capped(data.when_true, depth + 1)
                || is_test_case_callee_capped(data.when_false, depth + 1)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::analyze_files;

    #[test]
    fn conditional_and_chained_test_callees_mark_test_cases() {
        let facts = analyze_files(
            "test-callee-shapes",
            &[
                (
                    "src/cond.test.ts",
                    "declare const isLinux: boolean;\n\
                     declare const test: ((n: string, f: () => void) => void) & { skip(n: string, f: () => void): void };\n\
                     (isLinux ? test : test.skip)('a', () => {});\n",
                ),
                (
                    "src/each.test.ts",
                    "declare const it: { each(rows: number[]): (n: string, f: () => void) => void };\n\
                     it.each([1, 2])('row', () => {});\n",
                ),
                (
                    "src/suite.test.ts",
                    "declare function suite(n: string, f: () => void): void;\nsuite('s', () => {});\n",
                ),
                ("src/setup.ts", "declare const vi: { useFakeTimers(): void };\nvi.useFakeTimers();\n"),
            ],
        );
        let has_cases = |path: &str| facts.files.iter().find(|f| f.path == path).unwrap().test_cases;
        assert!(has_cases("src/cond.test.ts"));
        assert!(has_cases("src/each.test.ts"));
        assert!(has_cases("src/suite.test.ts"));
        assert!(!has_cases("src/setup.ts"));
    }
}
