use tsrs_ast::{self as ast, Kind, Node, NodeFlags, Symbol};
use tsrs_checker::Checker;
use tsrs_core::P;

use super::blocking::declared_in_module;
use super::{
    Extractor, ascend_parens, callee_function, declared_in_libs, is_async_fn, member_or_ident, own_params, owner_name,
    static_member_names, string_literal,
};
use crate::facts::{ClockCall, ClockRead, DelayArg, FileKind, SymbolKey, TestDelayCall, WaitHelper};

const WIDE_MARGIN_MS: f64 = 10_000.0;

impl Extractor<'_> {
    /// In a test or support file: tracks fake-timer installation helpers and intra-file helper call edges, and in
    /// test files also records clock reads, `date_mocked`, and test cases.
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
        if self.facts.kind == FileKind::Test {
            self.test_call(call);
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

    /// Recognizes a project function or arrow/function-expression variable (class methods are excluded) whose body
    /// is a single sleep wrapper around `new Promise((resolve, ...) => setTimeout(cb, param))` or
    /// `timers/promises.setTimeout(param, ...)`.
    pub(super) fn wait_helper(&mut self, decl: P<Node>, func: P<Node>) {
        let params = own_params(func);
        if params.is_empty() {
            return;
        }
        let Some(expr) = single_wait_expr(func) else {
            return;
        };
        let delay_param = match expr.kind() {
            Kind::NewExpression => self.promise_set_timeout_param(expr, params),
            Kind::CallExpression => self.promised_set_timeout_param(expr, params),
            _ => None,
        };
        if let Some(delay_param) = delay_param
            && let Some(key) = self.decl_key(decl)
        {
            self.facts.wait_helpers.push(WaitHelper { key, delay_param });
        }
    }

    fn promise_set_timeout_param(&mut self, new_expr: P<Node>, params: &[P<Node>]) -> Option<usize> {
        let callee = new_expr.expression().map(ast::skip_parentheses)?;
        if callee.kind() != Kind::Identifier || callee.text() != "Promise" {
            return None;
        }
        let executor = ast::skip_parentheses(*new_expr.arguments().first()?);
        if !matches!(executor.kind(), Kind::ArrowFunction | Kind::FunctionExpression) {
            return None;
        }
        let exec_body = executor.body()?;
        let call_expr = if exec_body.kind() == Kind::Block {
            let [stmt] = exec_body.statements() else {
                return None;
            };
            if !matches!(stmt.kind(), Kind::ExpressionStatement | Kind::ReturnStatement) {
                return None;
            }
            stmt.expression()?
        } else {
            exec_body
        };
        let mut call = ast::skip_parentheses(call_expr);
        if call.kind() == Kind::VoidExpression {
            call = ast::skip_parentheses(call.expression()?);
        }
        if call.kind() != Kind::CallExpression {
            return None;
        }
        let target = call.expression().and_then(member_or_ident).filter(|n| n.kind() == Kind::Identifier)?;
        let symbol = self.resolve(target).filter(|&s| declared_in_libs(s))?;
        if symbol.name() != "setTimeout" || declared_in_module(symbol, "timers/promises") {
            return None;
        }
        let [cb, delay, ..] = call.arguments() else {
            return None;
        };
        if is_hang_guard_callback(*cb) {
            return None;
        }
        if let Some(reject_sym) = own_params(executor).get(1).and_then(|param| param.symbol())
            && references_symbol(self.checker, *cb, reject_sym)
        {
            return None;
        }
        self.param_index(*delay, params)
    }

    fn promised_set_timeout_param(&mut self, call: P<Node>, params: &[P<Node>]) -> Option<usize> {
        let target = call.expression().and_then(member_or_ident).filter(|n| n.kind() == Kind::Identifier)?;
        if !self.has_aliased_import && target.text() != "setTimeout" {
            return None;
        }
        let first_arg = ast::skip_parentheses(*call.arguments().first()?);
        if first_arg.kind() != Kind::Identifier {
            return None;
        }
        let arg_name = first_arg.text();
        if !params.iter().any(|p| p.name().is_some_and(|n| n.kind() == Kind::Identifier && n.text() == arg_name)) {
            return None;
        }
        let symbol = self.resolve(target).filter(|&s| declared_in_libs(s))?;
        if symbol.name() != "setTimeout" || !declared_in_module(symbol, "timers/promises") {
            return None;
        }
        self.param_index(first_arg, params)
    }

    fn param_index(&mut self, expr: P<Node>, params: &[P<Node>]) -> Option<usize> {
        let ident = ast::skip_parentheses(expr);
        if ident.kind() != Kind::Identifier {
            return None;
        }
        let sym = self.checker.get_symbol_at_location_exported(ident)?;
        params.iter().position(|&param| param.symbol() == Some(sym))
    }

    /// In a test file: a call that reads the clock or waits, mocks `Date.now`, or declares a test case.
    fn test_call(&mut self, call: P<Node>) {
        let Some(callee) = call.expression().map(ast::skip_parentheses) else {
            return;
        };
        if is_test_case_callee(callee) {
            self.facts.test_cases = true;
        }
        let Some(name) = member_or_ident(callee).filter(|name| name.kind() == Kind::Identifier) else {
            return;
        };
        match name.text() {
            "setSystemTime" => self.facts.date_mocked = true,
            "spyOn" if spies_on_date_now(call) => self.facts.date_mocked = true,
            _ => {}
        }
        let check_clock =
            self.has_aliased_import || matches!(name.text(), "now" | "hrtime" | "setTimeout" | "setInterval");
        let mut resolved = None;
        if check_clock {
            resolved = self.resolve(name);
            if let Some(symbol) = resolved.filter(|&symbol| declared_in_libs(symbol)) {
                let call_name = match symbol.name() {
                    "now" if owner_name(symbol) == Some("DateConstructor") && !self.benign_date_now(call) => {
                        ClockCall::DateNow
                    }
                    "hrtime" => ClockCall::Hrtime,
                    "setTimeout" if self.waits(call, Timer::Timeout, symbol) => ClockCall::SetTimeout,
                    "setInterval" if self.waits(call, Timer::Interval, symbol) => ClockCall::SetInterval,
                    _ => return,
                };
                self.facts.clock_reads.push(ClockRead { call: call_name, at: self.loc(call) });
                return;
            }
        }
        self.record_test_delay_call(call, name, resolved);
    }

    fn record_test_delay_call(&mut self, call: P<Node>, name: P<Node>, pre_resolved: Option<P<Symbol>>) {
        let numeric_args: Vec<(usize, f64)> = call
            .arguments()
            .iter()
            .enumerate()
            .filter_map(|(param, &arg)| const_number(arg).filter(|&ms| ms > 0.0).map(|ms| (param, ms)))
            .collect();
        if numeric_args.is_empty() {
            return;
        }
        if polls(call) {
            return;
        }
        let Some(symbol) = pre_resolved.or_else(|| self.resolve(name)).filter(|&sym| !declared_in_libs(sym)) else {
            return;
        };
        let Some((resolved, key)) = self.resolve_callable_or_method(symbol) else {
            return;
        };
        if resolved.declarations().first().copied().and_then(callee_function).is_none() {
            return;
        }
        let mut raced: Option<bool> = None;
        let args = numeric_args
            .into_iter()
            .map(|(param, delay)| {
                let raced_long = delay >= 1_000.0 && *raced.get_or_insert_with(|| self.raced_delay_call(call));
                DelayArg { param, raced_long }
            })
            .collect();
        self.facts.test_delay_calls.push(TestDelayCall { callee: key, at: self.loc(call), args });
    }

    /// Whether a `setTimeout` or `setInterval` call waits for real time: it has a delay other than `0`, and it is not
    /// a guard that fails a hanging test or a timeout raced against the real work.
    fn waits(&mut self, call: P<Node>, timer: Timer, symbol: P<Symbol>) -> bool {
        // `setTimeout(ms)` from `timers/promises` takes the delay first.
        let promised = declared_in_module(symbol, "timers/promises");
        let Some(delay) = call.arguments().get(usize::from(!promised)).map(|&delay| ast::skip_parentheses(delay))
        else {
            return false;
        };
        // The scanner gives numeric literals their canonical text, so `0.0`, `0x0` and `0_0` read `0` here too.
        if delay.kind() == Kind::NumericLiteral && delay.text() == "0" {
            return false;
        }
        if self.defaults_to_zero(delay) || polls(call) {
            return false;
        }
        if timer == Timer::Interval {
            return true;
        }
        if !promised && call.arguments().first().is_some_and(|&callback| is_hang_guard_callback(callback)) {
            return false;
        }
        !(const_number(delay).is_some_and(|ms| ms >= 1_000.0) && self.raced_timeout(call, promised))
    }

    /// Whether `delay` is a parameter with the default `0`: `tick = (ms = 0) => ...`. Calls that pass a longer delay count
    /// on their own.
    fn defaults_to_zero(&mut self, delay: P<Node>) -> bool {
        delay.kind() == Kind::Identifier
            && self.resolve_decl(delay).is_some_and(|declaration| {
                declaration.kind() == Kind::Parameter && declaration.initializer().and_then(const_number) == Some(0.0)
            })
    }

    fn raced_timeout(&mut self, call: P<Node>, promised: bool) -> bool {
        inside_promise_race(call)
            || local_timeout_promise_decl(call, promised).is_some_and(|decl| self.local_binding_raced(decl))
    }

    fn raced_delay_call(&mut self, call: P<Node>) -> bool {
        inside_promise_race(call)
            || ascend_parens(call)
                .filter(|&(parent, init)| {
                    parent.kind() == Kind::VariableDeclaration && parent.initializer() == Some(init)
                })
                .is_some_and(|(decl, _)| self.local_binding_raced(decl))
    }

    fn local_binding_raced(&mut self, decl: P<Node>) -> bool {
        let Some((decl_name, symbol, block)) = local_const_binding(decl) else {
            return false;
        };
        let mut refs = Vec::new();
        collect_local_refs(self.checker, block, decl_name, symbol, &mut refs);
        refs.into_iter().any(directly_inside_promise_race)
    }

    /// `Date.now()` used to build unique string IDs, construct a `new Date(...)` fixture, populate an object-literal
    /// timestamp field (`{ ts: Date.now() }`), or offset by a wide margin (`>= 10_000` ms or `>= 10` s) does not
    /// cause clock flakiness.
    fn benign_date_now(&mut self, call: P<Node>) -> bool {
        self.benign_date_now_from(call, DateNowState::default(), 0)
    }

    fn benign_date_now_from(&mut self, start: P<Node>, mut state: DateNowState, depth: u32) -> bool {
        const MAX_LOCAL_CONST_DEPTH: u32 = 2;
        let mut node = start;
        while let Some(parent) = node.parent() {
            match parent.kind() {
                Kind::ParenthesizedExpression => {
                    node = parent;
                }
                Kind::TemplateSpan => return true,
                Kind::PropertyAssignment if !state.narrow_offset && parent.initializer() == Some(node) => return true,
                Kind::ShorthandPropertyAssignment
                    if !state.narrow_offset
                        && parent.name() == Some(node)
                        && parent.as_shorthand_property_assignment().object_assignment_initializer().is_none()
                        && parent.parent().is_some_and(|gp| gp.kind() == Kind::ObjectLiteralExpression) =>
                {
                    return true;
                }
                Kind::VariableDeclaration if depth < MAX_LOCAL_CONST_DEPTH && parent.initializer() == Some(node) => {
                    let Some((decl_name, symbol, block)) = local_const_binding(parent) else {
                        return false;
                    };
                    let mut refs = Vec::new();
                    collect_local_refs(self.checker, block, decl_name, symbol, &mut refs);
                    return !refs.is_empty()
                        && refs.into_iter().all(|reference| self.benign_date_now_from(reference, state, depth + 1));
                }
                Kind::PropertyAccessExpression
                    if !state.narrow_offset
                        && parent.expression() == Some(node)
                        && parent.name().is_some_and(|name| name.text() == "toString") =>
                {
                    return true;
                }
                Kind::CallExpression => {
                    let callee = parent.expression().map(ast::skip_parentheses);
                    if !state.narrow_offset && callee.is_some_and(is_string_call) {
                        return true;
                    }
                    if !state.narrow_offset && callee.is_some_and(is_math_rounding_call) {
                        node = parent;
                        continue;
                    }
                    return false;
                }
                Kind::NewExpression => {
                    return parent.expression() != Some(node)
                        && parent
                            .expression()
                            .map(ast::skip_parentheses)
                            .is_some_and(|callee| callee.kind() == Kind::Identifier && callee.text() == "Date");
                }
                Kind::BinaryExpression => {
                    let data = parent.as_binary_expression();
                    let other = if data.left == node { data.right.get() } else { data.left };
                    let other = ast::skip_parentheses(other);
                    match data.operator_token.kind() {
                        Kind::PlusToken
                            if !state.narrow_offset
                                && matches!(
                                    other.kind(),
                                    Kind::StringLiteral
                                        | Kind::NoSubstitutionTemplateLiteral
                                        | Kind::TemplateExpression
                                ) =>
                        {
                            return true;
                        }
                        Kind::SlashToken
                            if !state.narrow_offset
                                && state.unit == Unit::Milliseconds
                                && data.left == node
                                && const_number(other) == Some(1000.0) =>
                        {
                            state.unit = Unit::Seconds;
                            node = parent;
                        }
                        Kind::AsteriskToken
                            if !state.narrow_offset
                                && state.unit == Unit::Milliseconds
                                && const_number(other) == Some(1000.0) =>
                        {
                            state.unit = Unit::Microseconds;
                            node = parent;
                        }
                        Kind::PlusToken | Kind::MinusToken => {
                            let wide_margin = match state.unit {
                                Unit::Seconds => WIDE_MARGIN_MS / 1000.0,
                                Unit::Milliseconds => WIDE_MARGIN_MS,
                                Unit::Microseconds => WIDE_MARGIN_MS * 1000.0,
                            };
                            if const_number(other).is_some_and(|value| value.abs() >= wide_margin) {
                                return true;
                            }
                            // Still walk up to see if `new Date(Date.now() + 1000)` wraps it, but do not treat a
                            // narrow-margin offset as a benign fixture property.
                            state.narrow_offset = true;
                            node = parent;
                        }
                        _ => return false,
                    }
                }
                _ => return false,
            }
        }
        false
    }
}

#[derive(Default, Clone, Copy)]
struct DateNowState {
    unit: Unit,
    narrow_offset: bool,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Seconds,
    #[default]
    Milliseconds,
    Microseconds,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Timer {
    Timeout,
    Interval,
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

fn spies_on_date_now(call: P<Node>) -> bool {
    let [object, method, ..] = call.arguments() else {
        return false;
    };
    let object = ast::skip_parentheses(*object);
    object.kind() == Kind::Identifier && object.text() == "Date" && string_literal(*method) == Some("now")
}

/// If `decl` is a block-scoped `const x = ...` with a simple identifier name, returns `(name, symbol, block)`.
fn local_const_binding(decl: P<Node>) -> Option<(P<Node>, P<Symbol>, P<Node>)> {
    if decl.kind() != Kind::VariableDeclaration || !ast::get_combined_node_flags(decl).intersects(NodeFlags::Constant) {
        return None;
    }
    let name = decl.name().filter(|n| n.kind() == Kind::Identifier)?;
    let symbol = decl.symbol()?;
    let list = decl.parent().filter(|n| n.kind() == Kind::VariableDeclarationList)?;
    let stmt = list.parent().filter(|n| n.kind() == Kind::VariableStatement)?;
    let block = stmt.parent().filter(|n| n.kind() == Kind::Block)?;
    Some((name, symbol, block))
}

/// Collects identifier references to `symbol` inside `root` (including nested callbacks), excluding `decl_name`.
fn collect_local_refs(
    checker: &mut Checker,
    root: P<Node>,
    decl_name: P<Node>,
    symbol: P<Symbol>,
    out: &mut Vec<P<Node>>,
) {
    root.for_each_child(&mut |child| {
        if child.kind() == Kind::Identifier {
            if child != decl_name {
                let parent = child.parent();
                let shorthand =
                    parent.is_some_and(|p| p.kind() == Kind::ShorthandPropertyAssignment && p.name() == Some(child));
                let skip = (ast::is_declaration_name(child) && !shorthand)
                    || parent.is_some_and(|p| p.kind() == Kind::PropertyAccessExpression && p.name() == Some(child));
                if !skip {
                    let resolved = if shorthand {
                        checker.get_shorthand_assignment_value_symbol(parent)
                    } else {
                        checker.get_symbol_at_location_exported(child)
                    };
                    if resolved == Some(symbol) {
                        out.push(child);
                    }
                }
            }
            return false;
        }
        collect_local_refs(checker, child, decl_name, symbol, out);
        false
    });
}

/// Returns the `VariableDeclaration` binding a timeout promise when `call` is either directly `const t = setTimeout(ms)`
/// (for `timers/promises`) or inside the executor of `const t = new Promise((r) => ... setTimeout(...) ...)`.
fn local_timeout_promise_decl(call: P<Node>, promised: bool) -> Option<P<Node>> {
    if promised
        && let Some((parent, init)) = ascend_parens(call)
        && parent.kind() == Kind::VariableDeclaration
        && parent.initializer() == Some(init)
    {
        return Some(parent);
    }
    let mut cur = call.parent();
    let executor = loop {
        let node = cur?;
        match node.kind() {
            Kind::ArrowFunction | Kind::FunctionExpression => break node,
            Kind::FunctionDeclaration
            | Kind::MethodDeclaration
            | Kind::GetAccessor
            | Kind::SetAccessor
            | Kind::Constructor
            | Kind::SourceFile => return None,
            _ => cur = node.parent(),
        }
    };
    let (new_expr, executor_arg) = ascend_parens(executor)?;
    if new_expr.kind() != Kind::NewExpression
        || !new_expr
            .expression()
            .map(ast::skip_parentheses)
            .is_some_and(|callee| callee.kind() == Kind::Identifier && callee.text() == "Promise")
        || !new_expr.arguments().contains(&executor_arg)
    {
        return None;
    }
    let (decl, init) = ascend_parens(new_expr)?;
    (decl.kind() == Kind::VariableDeclaration && decl.initializer() == Some(init)).then_some(decl)
}

fn directly_inside_promise_race(node: P<Node>) -> bool {
    let mut cur = node.parent();
    while let Some(ancestor) = cur {
        if ancestor.kind() == Kind::CallExpression
            && ancestor.expression().and_then(static_member_names) == Some(("Promise", "race"))
        {
            return true;
        }
        if matches!(
            ancestor.kind(),
            Kind::ArrowFunction
                | Kind::FunctionExpression
                | Kind::FunctionDeclaration
                | Kind::MethodDeclaration
                | Kind::GetAccessor
                | Kind::SetAccessor
                | Kind::Constructor
                | Kind::Block
                | Kind::SourceFile
        ) {
            return false;
        }
        cur = ancestor.parent();
    }
    false
}

fn is_string_call(callee: P<Node>) -> bool {
    callee.kind() == Kind::Identifier && callee.text() == "String"
}

fn is_math_rounding_call(callee: P<Node>) -> bool {
    matches!(static_member_names(callee), Some(("Math", "floor" | "round" | "trunc")))
}

fn const_number(node: P<Node>) -> Option<f64> {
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

/// Whether a wait is the step of a loop that ends as soon as its condition holds: `while (!ready()) await sleep(5)`. The
/// test waits for the event, not for the time. A loop that only counts does not check anything.
fn polls(wait: P<Node>) -> bool {
    std::iter::successors(wait.parent(), |node| node.parent()).take_while(|node| !is_test_body(*node)).any(|node| {
        let condition = match node.kind() {
            Kind::WhileStatement | Kind::DoStatement => node.expression(),
            Kind::ForStatement => node.as_for_statement().condition(),
            _ => return false,
        };
        let checks =
            condition.is_some_and(|condition| condition.kind() != Kind::TrueKeyword && !counts(node, condition));
        checks || may_leave(node)
    })
}

/// `it("...", async () => { ... })`: a loop around it repeats the test.
fn is_test_body(node: P<Node>) -> bool {
    node.kind() == Kind::CallExpression && node.expression().is_some_and(is_test_case_callee)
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

/// A `setTimeout` callback that rejects, throws, aborts or kills a child process is a hang timeout guard, not a
/// sleep-and-pray wait.
fn is_hang_guard_callback(node: P<Node>) -> bool {
    let fails = match node.kind() {
        Kind::ThrowStatement => true,
        Kind::CallExpression => {
            node.expression().map(ast::skip_parentheses).is_some_and(|callee| match callee.kind() {
                Kind::Identifier => callee.text() == "reject",
                Kind::PropertyAccessExpression => {
                    callee.name().is_some_and(|name| matches!(name.text(), "abort" | "kill" | "destroy"))
                }
                _ => false,
            })
        }
        _ => false,
    };
    fails || node.for_each_child(&mut |child| is_hang_guard_callback(child))
}

fn inside_promise_race(node: P<Node>) -> bool {
    std::iter::successors(node.parent(), |node| node.parent()).any(|ancestor| {
        ancestor.kind() == Kind::CallExpression
            && ancestor.expression().and_then(static_member_names) == Some(("Promise", "race"))
    })
}

fn single_wait_expr(func: P<Node>) -> Option<P<Node>> {
    let body = func.body()?;
    let raw = if body.kind() == Kind::Block {
        let [stmt] = body.statements() else {
            return None;
        };
        match stmt.kind() {
            Kind::ReturnStatement => stmt.expression()?,
            Kind::ExpressionStatement if is_async_fn(func) => {
                let inner = ast::skip_parentheses(stmt.expression()?);
                if inner.kind() != Kind::AwaitExpression {
                    return None;
                }
                inner
            }
            _ => return None,
        }
    } else {
        body
    };
    let mut expr = ast::skip_parentheses(raw);
    while expr.kind() == Kind::AwaitExpression {
        expr = ast::skip_parentheses(expr.expression()?);
    }
    Some(expr)
}

fn references_symbol(checker: &mut Checker, node: P<Node>, target: P<Symbol>) -> bool {
    if node.kind() == Kind::Identifier {
        let skip = ast::is_declaration_name(node)
            || node.parent().is_some_and(|p| p.kind() == Kind::PropertyAccessExpression && p.name() == Some(node));
        return !skip && checker.get_symbol_at_location_exported(node) == Some(target);
    }
    node.for_each_child(&mut |child| references_symbol(checker, child, target))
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
    fn promised_set_timeout_takes_the_delay_first() {
        let facts = analyze_files(
            "promised-timeout",
            &[
                (
                    "src/timers.d.ts",
                    r#"declare module "node:timers/promises" { export function setTimeout(ms: number): Promise<void>; }"#,
                ),
                (
                    "src/a.test.ts",
                    "import { setTimeout } from 'node:timers/promises';\nexport async function settle() { await setTimeout(50); }\n",
                ),
            ],
        );
        let file = facts.files.iter().find(|file| file.path == "src/a.test.ts").unwrap();
        let calls: Vec<_> = file.clock_reads.iter().map(|read| read.call.label()).collect();
        assert_eq!(calls, ["setTimeout"]);
    }

    #[test]
    fn numeric_literals_count_in_any_spelling() {
        let source = "export function tick(f: () => void) {\n\
                      setTimeout(f, 0.0); setTimeout(f, 0x0); setTimeout(f, 0e0); setTimeout(f, 0_0);\n\
                      setInterval(f, 0b0); setTimeout(f, 0.5); setInterval(f, 10);\n\
                      return [Date.now() + 10_000, Date.now() + 1_0];\n}\n";
        let facts = analyze_files("numeric-spellings", &[("src/a.test.ts", source)]);
        let file = facts.files.iter().find(|file| file.path == "src/a.test.ts").unwrap();
        let calls: Vec<_> = file.clock_reads.iter().map(|read| (read.call.label(), read.at.column)).collect();
        assert_eq!(calls, [("setTimeout", 22), ("setInterval", 42), ("Date.now", 30)]);
    }

    #[test]
    fn local_const_date_now_and_raced_timeouts_respect_edge_cases() {
        let facts = analyze_files(
            "clock-local-const",
            &[
                (
                    "src/timers.d.ts",
                    r#"declare module "node:timers/promises" { export function setTimeout(ms: number): Promise<void>; }"#,
                ),
                (
                    "src/a.test.ts",
                    r#"
                    import { setTimeout as delay } from "node:timers/promises";

                    export async function cases(work: () => Promise<void>, use: (v: unknown) => void) {
                        const promised = delay(5_000);
                        await Promise.race([work(), promised]);

                        const now = Date.now();
                        use(() => new Date(now + 60_000));

                        const nowSec = Math.floor(Date.now() / 1000);
                        use(nowSec + 100);

                        const nested = new Promise((r) => {
                            const inner = () => setTimeout(r, 5_000);
                            inner();
                        });
                        await Promise.race([work(), nested]);

                        const unused = Date.now();
                        void 0;
                    }
                    "#,
                ),
            ],
        );
        let file = facts.files.iter().find(|file| file.path == "src/a.test.ts").unwrap();
        let calls: Vec<_> = file.clock_reads.iter().map(|read| (read.call.label(), read.at.line)).collect();
        // Only the nested-function setTimeout (line 15) and the unused Date.now (line 20) should fire.
        assert_eq!(calls, [("setTimeout", 15), ("Date.now", 20)]);
    }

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

    #[test]
    fn wait_helpers_detect_promise_and_timers_promises_and_exclude_hang_guards() {
        let facts = analyze_files(
            "wait-helpers",
            &[
                (
                    "src/timers.d.ts",
                    r#"declare module "node:timers/promises" { export function setTimeout(ms: number): Promise<void>; }"#,
                ),
                (
                    "src/helpers.ts",
                    r#"
                    import { setTimeout as delay } from "node:timers/promises";

                    export const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
                    export function labeledSleep(_label: string, ms: number) {
                        return new Promise((r) => { setTimeout(r, ms); });
                    }
                    export const nap = (ms: number) => delay(ms);
                    export const rejectAfter = (ms: number) =>
                        new Promise((_, reject) => setTimeout(() => reject(new Error("timeout")), ms));
                    export const failAfter = (ms: number) =>
                        new Promise((_, fail) => setTimeout(fail, ms));
                    "#,
                ),
            ],
        );
        let file = facts.files.iter().find(|f| f.path == "src/helpers.ts").unwrap();
        let helpers: Vec<_> = file.wait_helpers.iter().map(|h| (&*h.key.name, h.delay_param)).collect();
        assert_eq!(helpers, [("sleep", 0), ("labeledSleep", 1), ("nap", 0)]);
    }
}
