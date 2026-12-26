//! Tests that sleep for a fixed time and then check what has happened in it. The result depends on how fast the machine is.

use tsrs_ast::{self as ast, Kind, Node};
use tsrs_core::P;

use super::blocking::declared_in_module;
use super::clock::{const_number, is_step_loop, is_test_case_callee};
use super::{
    Extractor, ascend_parens, declared_in_libs, member_or_ident, own_params, source_text, static_member_names,
    string_literal, token_pos_in,
};
use crate::facts::{FileKind, HelperDelay, SleepCall, SleepHelper};

/// A sleep this short gives promises that are settled already a turn. It hardly costs time and seldom comes up short.
const YIELD_MS: f64 = 20.0;

/// A sleep that is not needed at all costs time from here on.
const NOTICEABLE_MS: f64 = 100.0;

/// What a check says about the time before it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Claim {
    /// Something has happened: `expect(send).toHaveBeenCalled()`, `expect(calls).toBeGreaterThan(before)`.
    Happened,
    /// Something has not.
    Nothing,
    /// Something has happened so many times, and maybe no more.
    Count,
    /// There is something, as `expect(done).toBe(true)` says. It may have been there before.
    Present,
    /// A value, which may be the one from before.
    Value,
}

/// How long a sleep takes.
enum Sleep {
    /// A delay of the call of `setTimeout` here.
    Fixed(P<Node>),
    Param(usize),
    /// A call of a project function, which may be a sleep helper.
    Call(P<Node>),
}

/// A call of `expect(...)`, or of a chain such as `expect(...).to.be`, that states something.
struct Check {
    actual: P<Node>,
    negated: bool,
    matcher: &'static str,
    args: &'static [P<Node>],
}

impl Extractor<'_> {
    /// In a test file: a fixed sleep with a check of its effect right after it.
    pub(super) fn sleeps_before_checks(&mut self, statements: &'static [P<Node>]) {
        for (position, &statement) in statements.iter().enumerate() {
            let Some(sleep) = self.sleep_statement(statement) else {
                continue;
            };
            let before = position.checked_sub(1).and_then(|before| statements.get(before));
            let after = statements.get(position + 1..).unwrap_or_default();
            if !self.is_needless(&sleep, statement, after) && !self.checks_an_effect(statement, before, after) {
                continue;
            }
            match sleep {
                Sleep::Fixed(at) => {
                    let at = self.loc(at);
                    self.facts.fixed_sleeps.push(at);
                }
                Sleep::Call(call) => self.sleep_call(call),
                Sleep::Param(_) => {}
            }
        }
    }

    /// `await waitFor(() => expect(tooltip()).toBeVisible())` waits long enough by itself, unless it holds from the start.
    fn is_needless(&mut self, sleep: &Sleep, statement: P<Node>, after: &[P<Node>]) -> bool {
        let &Sleep::Fixed(timer) = sleep else {
            return false;
        };
        let delay = timer.arguments().last().and_then(|&delay| self.number(delay));
        delay.is_some_and(|delay| delay >= NOTICEABLE_MS)
            && enclosing_test(statement).is_some()
            && after.first().is_some_and(|&next| {
                next.kind() == Kind::ExpressionStatement
                    && waits_for_an_effect(next)
                    && !source_text(next).contains(".not.")
            })
    }

    fn number(&mut self, node: P<Node>) -> Option<f64> {
        const_number(node).or_else(|| self.resolve_const_initializer(node).and_then(const_number))
    }

    fn sleep_call(&mut self, call: P<Node>) {
        let Some(name) = call.expression().and_then(member_or_ident) else {
            return;
        };
        let Some(symbol) = self.resolve(name).filter(|&symbol| !declared_in_libs(symbol)) else {
            return;
        };
        if let Some(callee) = self.callable_or_method_key(symbol) {
            let at = self.loc(call);
            let args = call.arguments().iter().map(|&arg| !is_yield(arg)).collect();
            self.facts.sleep_calls.push(SleepCall { callee, at, args });
        }
    }

    /// A function that ends with a sleep: `sleep(ms)`, or a `flush()` of a test.
    pub(super) fn sleep_helper(&mut self, declaration: P<Node>, function: P<Node>) {
        let delay = match self.sleep_at_end(function, own_params(function)) {
            Some(Sleep::Fixed(_)) if matches!(self.facts.kind, FileKind::Test | FileKind::Support) => {
                HelperDelay::Fixed
            }
            Some(Sleep::Param(index)) => {
                let default = own_params(function).get(index).and_then(|param| param.initializer());
                HelperDelay::Param { index, by_default: default.is_some_and(|value| !is_yield(value)) }
            }
            _ => return,
        };
        if let Some(key) = self.decl_key(declaration) {
            self.facts.sleep_helpers.push(SleepHelper { key, delay });
        }
    }

    fn sleep_at_end(&mut self, function: P<Node>, params: &[P<Node>]) -> Option<Sleep> {
        let body = function.body()?;
        if body.kind() != Kind::Block {
            return self.sleep(body, params);
        }
        let last = *body.statements().last()?;
        match last.kind() {
            Kind::ReturnStatement => self.sleep(last.expression()?, params),
            Kind::ExpressionStatement => {
                let expression = ast::skip_parentheses(last.expression()?);
                if expression.kind() == Kind::AwaitExpression { self.sleep(expression, params) } else { None }
            }
            _ => None,
        }
    }

    fn sleep_statement(&mut self, statement: P<Node>) -> Option<Sleep> {
        match statement.kind() {
            Kind::ExpressionStatement => {
                let expression = ast::skip_parentheses(statement.expression()?);
                if expression.kind() == Kind::AwaitExpression { self.sleep(expression, &[]) } else { None }
            }
            Kind::ForStatement | Kind::WhileStatement if is_step_loop(statement) => {
                let body = if statement.kind() == Kind::ForStatement {
                    statement.as_for_statement().statement()
                } else {
                    statement.as_while_statement().statement()
                };
                let last = if body.kind() == Kind::Block {
                    let statements = body.statements();
                    statements.iter().copied().find(|&inner| inner.kind() == Kind::ExpressionStatement)?
                } else {
                    body
                };
                self.sleep_statement(last)
            }
            _ => None,
        }
    }

    /// The sleep that `expression` is: `new Promise((resolve) => setTimeout(resolve, 50))`, `setTimeout(50)` of
    /// `timers/promises`, a call of a helper, or one of these in `act(...)`.
    fn sleep(&mut self, expression: P<Node>, params: &[P<Node>]) -> Option<Sleep> {
        let mut expression = ast::skip_parentheses(expression);
        while expression.kind() == Kind::AwaitExpression {
            expression = ast::skip_parentheses(expression.expression()?);
        }
        if expression.kind() == Kind::NewExpression {
            return self.promise_sleep(expression, params);
        }
        if expression.kind() != Kind::CallExpression {
            return None;
        }
        let name = expression.expression().and_then(member_or_ident)?;
        if name.text() == "act" {
            let callback = ast::skip_parentheses(*expression.arguments().first()?);
            return matches!(callback.kind(), Kind::ArrowFunction | Kind::FunctionExpression)
                .then(|| self.sleep_at_end(callback, params))?;
        }
        let promised = self
            .resolve(name)
            .is_some_and(|symbol| symbol.name() == "setTimeout" && declared_in_module(symbol, "timers/promises"));
        if promised {
            return self.delay(*expression.arguments().first()?, expression, params);
        }
        Some(Sleep::Call(expression))
    }

    fn promise_sleep(&mut self, promise: P<Node>, params: &[P<Node>]) -> Option<Sleep> {
        if promise.expression().and_then(identifier_text) != Some("Promise") {
            return None;
        }
        let executor = ast::skip_parentheses(*promise.arguments().first()?);
        if !matches!(executor.kind(), Kind::ArrowFunction | Kind::FunctionExpression) {
            return None;
        }
        let resolve = own_params(executor).first()?.name()?;
        let timer = ast::skip_parentheses(only_expression(executor.body()?)?);
        let timer = if timer.kind() == Kind::VoidExpression { timer.expression()? } else { timer };
        if timer.kind() != Kind::CallExpression {
            return None;
        }
        let name = timer.expression().and_then(member_or_ident).filter(|name| name.text() == "setTimeout")?;
        // Without the types of Node it is not declared at all.
        if self.resolve(name).is_some_and(|symbol| !declared_in_libs(symbol)) {
            return None;
        }
        let &[callback, delay, ..] = timer.arguments() else {
            return None;
        };
        let callback = ast::skip_parentheses(callback);
        let resolves = |node: P<Node>| node.kind() == Kind::Identifier && node.text() == resolve.text();
        let only_resolves = resolves(callback)
            || (callback.kind() == Kind::ArrowFunction
                && callback.body().and_then(only_expression).is_some_and(|call| {
                    call.kind() == Kind::CallExpression && call.expression().is_some_and(resolves)
                }));
        if only_resolves { self.delay(delay, timer, params) } else { None }
    }

    fn delay(&mut self, delay: P<Node>, timer: P<Node>, params: &[P<Node>]) -> Option<Sleep> {
        let delay = ast::skip_parentheses(delay);
        if self.number(delay).is_some_and(|delay| delay <= YIELD_MS) {
            return None;
        }
        if delay.kind() == Kind::Identifier {
            let symbol = self.checker.get_symbol_at_location_exported(delay)?;
            if let Some(index) = params.iter().position(|param| param.symbol() == Some(symbol)) {
                return Some(Sleep::Param(index));
            }
        }
        Some(Sleep::Fixed(timer))
    }

    /// Whether the checks right after `sleep` say that something has happened, and none that nothing more has.
    fn checks_an_effect(&mut self, sleep: P<Node>, before: Option<&P<Node>>, after: &[P<Node>]) -> bool {
        let Some(test) = enclosing_test(sleep) else {
            return false;
        };
        // Nothing has started before the first statement, and an effect that the test has waited for is there already: the
        // sleep gives something else a chance to go wrong.
        if before.is_none_or(|&statement| waits_for_an_effect(statement)) {
            return false;
        }
        let mut happened = None;
        let mut is_first = true;
        let mut read = Vec::new();
        for &statement in after {
            if statement.kind() == Kind::VariableStatement && !contains_await(statement) {
                read.push(statement);
                continue;
            }
            if statement.kind() != Kind::ExpressionStatement {
                break;
            }
            // `expect(await store.renew()).toBe(true)` is about a call of its own.
            let Some(check) = statement.expression().and_then(check).filter(|check| !contains_await(check.actual))
            else {
                break;
            };
            // The same as before the sleep: still so.
            if stated_before(test, sleep, source_text(statement).trim_end_matches(';'))
                || self.is_unchanged(&check, sleep)
            {
                return false;
            }
            // A value that is read but not checked is for a comparison later on: the sleep lets things settle.
            if !are_all_used(&std::mem::take(&mut read), statement) {
                return false;
            }
            let about = root_identifier(check.actual).map(|root| root.text());
            match check.claim() {
                // How many parts the thing that has happened has is no limit, but how often another one has is.
                Claim::Count if happened != Some(about) => return false,
                Claim::Count => {}
                Claim::Nothing => return false,
                claim => {
                    // A first check without news is of the state from before, and so may the ones after it be.
                    let is_new = match claim {
                        Claim::Happened => true,
                        Claim::Present => self.was_absent(check.actual, test, sleep),
                        _ => is_first && check.args.iter().any(|&arg| names_something_new(arg, sleep)),
                    };
                    if is_new && !self.reads_clock(check.actual, 0) {
                        happened = happened.or(Some(about));
                    }
                }
            }
            is_first = false;
        }
        happened.is_some()
    }

    /// Whether `node` measures time with `Date.now()`, itself or in a constant that it names.
    fn reads_clock(&mut self, node: P<Node>, depth: u32) -> bool {
        const MAX_DEPTH: u32 = 3;
        if node.kind() == Kind::Identifier {
            return depth < MAX_DEPTH
                && self.resolve_const_initializer(node).is_some_and(|value| self.reads_clock(value, depth + 1));
        }
        is_date_now(node)
            || (!ast::is_function_like(node) && node.for_each_child(&mut |child| self.reads_clock(child, depth)))
    }

    /// `expect(pulls).toBe(before)`, where `const before = pulls` comes before `sleep`.
    fn is_unchanged(&mut self, check: &Check, sleep: P<Node>) -> bool {
        let value = check.args.first().and_then(|&expected| self.resolve_const_initializer(expected));
        !check.matcher.starts_with("toBeGreater")
            && value.is_some_and(|value| {
                is_same_file(value, sleep)
                    && value.pos() < sleep.pos()
                    && source_text(value).contains(source_text(check.actual))
            })
    }

    /// Whether the value of `node` was not there before `sleep`: a variable of the test starts as `false`, without a value or
    /// empty, or a check before says so.
    fn was_absent(&mut self, node: P<Node>, test: P<Node>, sleep: P<Node>) -> bool {
        if denied_before(test, sleep, source_text(node)) {
            return true;
        }
        let Some(declaration) = root_identifier(node).and_then(|root| self.resolve_decl(root)) else {
            return false;
        };
        if declaration.kind() != Kind::VariableDeclaration
            || !is_same_file(declaration, sleep)
            || declaration.pos() > sleep.pos()
        {
            return false;
        }
        let Some(start) = declaration.initializer().map(ast::skip_parentheses) else {
            return ast::skip_parentheses(node).kind() == Kind::Identifier;
        };
        is_nothing(start) || (start.kind() == Kind::ObjectLiteralExpression && lacks(start, node))
    }
}

impl Check {
    /// `toBe(false)`, `toEqual([])`.
    fn expects_nothing(&self) -> bool {
        self.args.first().is_some_and(|&arg| is_nothing(ast::skip_parentheses(arg)))
            || matches!(
                self.matcher,
                "toBeNull" | "toBeUndefined" | "toBeFalsy" | "false" | "null" | "undefined" | "empty"
            )
    }

    fn claim(&self) -> Claim {
        // Of a request that has not ended.
        let waits = |name: &str| ["isPending", "isLoading", "isFetching", "pending", "loading"].contains(&name);
        if self.expects_nothing() || member_or_ident(self.actual).is_some_and(|name| waits(name.text())) {
            return if self.negated { Claim::Value } else { Claim::Nothing };
        }
        // `expect(send.calledOnce).to.be.true`
        if member_or_ident(self.actual).is_some_and(|name| name.text().starts_with("called")) {
            return if self.negated { Claim::Nothing } else { Claim::Happened };
        }
        let expected = self.args.first().map(|&arg| ast::skip_parentheses(arg));
        let is = |kind: Kind| expected.is_some_and(|arg| arg.kind() == kind);
        match self.matcher {
            _ if self.negated => Claim::Nothing,
            "toBeLessThan" | "toBeLessThanOrEqual" | "below" | "most" | "lessThan" | "lt" | "lte" => Claim::Nothing,
            "toHaveLength" | "toHaveBeenCalledTimes" | "toBeCalledTimes" | "lengthOf" | "callCount" => Claim::Count,
            "toBe" | "toEqual" | "toStrictEqual" | "equal" | "eq" | "eql" => {
                if is(Kind::TrueKeyword) {
                    Claim::Present
                } else if is(Kind::NumericLiteral) {
                    Claim::Count
                } else {
                    Claim::Value
                }
            }
            "toMatchSnapshot" | "toMatchInlineSnapshot" | "toBeTruthy" | "toBeDefined" | "toHaveAttribute" | "true" => {
                Claim::Present
            }
            "toBeGreaterThan" if is(Kind::NumericLiteral) => Claim::Present,
            "toBeGreaterThan"
            | "toBeGreaterThanOrEqual"
            | "above"
            | "least"
            | "greaterThan"
            | "gt"
            | "gte"
            | "toBeCalled"
            | "toBeCalledWith"
            | "toHaveBeenCalled"
            | "toHaveBeenCalledWith"
            | "toHaveBeenLastCalledWith"
            | "called"
            | "calledWith" => Claim::Happened,
            _ => Claim::Value,
        }
    }
}

/// The check that `expression` makes with `expect`. An awaited one, `await expect(page).toMatch("Saved")`, waits itself.
fn check(expression: P<Node>) -> Option<Check> {
    let mut node = ast::skip_parentheses(expression);
    let args = if node.kind() == Kind::CallExpression { node.arguments() } else { &[] };
    let mut matcher = None;
    let mut negated = false;
    loop {
        match node.kind() {
            Kind::PropertyAccessExpression => {
                let name = node.name()?.text();
                negated |= name == "not";
                matcher = matcher.or(Some(name));
                node = ast::skip_parentheses(node.expression()?);
            }
            Kind::CallExpression => {
                let callee = ast::skip_parentheses(node.expression()?);
                if identifier_text(callee) == Some("expect") || static_member_names(callee) == Some(("expect", "soft"))
                {
                    return Some(Check { actual: *node.arguments().first()?, negated, matcher: matcher?, args });
                }
                node = callee;
            }
            _ => return None,
        }
    }
}

fn identifier_text(node: P<Node>) -> Option<&'static str> {
    let node = ast::skip_parentheses(node);
    (node.kind() == Kind::Identifier).then(|| node.text())
}

fn is_yield(delay: P<Node>) -> bool {
    const_number(delay).is_some_and(|value| value <= YIELD_MS)
}

/// `await vi.waitFor(...)`, `const row = await screen.findByText("Saved")`.
fn waits_for_an_effect(node: P<Node>) -> bool {
    if node.kind() == Kind::AwaitExpression {
        return node.expression().map(ast::skip_parentheses).is_some_and(|call| {
            call.kind() == Kind::CallExpression
                && call.expression().and_then(member_or_ident).is_some_and(|name| {
                    name.text() == "waitFor"
                        || name.text().starts_with("findBy")
                        || name.text().starts_with("findAllBy")
                })
        });
    }
    !ast::is_function_like(node) && node.for_each_child(&mut |child| waits_for_an_effect(child))
}

fn is_date_now(node: P<Node>) -> bool {
    node.kind() == Kind::CallExpression && node.expression().and_then(static_member_names) == Some(("Date", "now"))
}

/// `x` of `expect(new Date(x.at).getTime())`.
fn root_identifier(node: P<Node>) -> Option<P<Node>> {
    let node = ast::skip_parentheses(node);
    match node.kind() {
        Kind::Identifier => Some(node),
        Kind::NewExpression => root_identifier(*node.arguments().first()?),
        Kind::CallExpression => {
            let callee = ast::skip_parentheses(node.expression()?);
            match static_member_names(callee) {
                Some(("Date" | "Number" | "Math", _)) => root_identifier(*node.arguments().first()?),
                _ if callee.kind() == Kind::Identifier => root_identifier(*node.arguments().first()?),
                _ => root_identifier(callee),
            }
        }
        Kind::PropertyAccessExpression
        | Kind::ElementAccessExpression
        | Kind::NonNullExpression
        | Kind::AsExpression => root_identifier(node.expression()?),
        _ => None,
    }
}

fn only_expression(body: P<Node>) -> Option<P<Node>> {
    if body.kind() != Kind::Block {
        return Some(ast::skip_parentheses(body));
    }
    let &[statement] = body.statements() else {
        return None;
    };
    matches!(statement.kind(), Kind::ExpressionStatement | Kind::ReturnStatement)
        .then(|| statement.expression().map(ast::skip_parentheses))?
}

fn contains_await(node: P<Node>) -> bool {
    node.kind() == Kind::AwaitExpression
        || (!ast::is_function_like(node) && node.for_each_child(&mut |child| contains_await(child)))
}

/// The body of the test, or of the function that a test calls, that `node` is in. Another callback, such as one of
/// `waitFor(...)` or of a mock, runs at a time of its own, and a skipped test never does.
fn enclosing_test(node: P<Node>) -> Option<P<Node>> {
    let function = ast::get_containing_function(node)?;
    let Some((parent, _)) = ascend_parens(function).filter(|(parent, _)| parent.kind() == Kind::CallExpression) else {
        return Some(function);
    };
    let callee = parent.expression()?;
    let is_test =
        is_test_case_callee(callee) || parent.arguments().first().is_some_and(|&title| string_literal(title).is_some());
    (is_test && !is_skipped(parent)).then_some(function)
}

/// Whether `it.skip(...)` or `describe.skip(...)` is `node` or around it.
fn is_skipped(node: P<Node>) -> bool {
    std::iter::successors(Some(node), |node| node.parent()).any(|node| {
        node.kind() == Kind::CallExpression
            && node.expression().is_some_and(|callee| {
                matches!(static_member_names(callee), Some((_, "skip" | "todo")))
                    || identifier_text(callee).is_some_and(|name| matches!(name, "xit" | "xtest" | "xdescribe"))
            })
    })
}

fn is_same_file(a: P<Node>, b: P<Node>) -> bool {
    ast::get_source_file_of_node(a) == ast::get_source_file_of_node(b)
}

fn text_before(node: P<Node>) -> &'static str {
    let Some(file) = ast::get_source_file_of_node(node) else {
        return "";
    };
    file.text().get(..token_pos_in(file, node) as usize).unwrap_or("")
}

/// Whether an expected value has a string that the file does not have before `sleep`. The test has not put it
/// there itself, so the code has made it since.
fn names_something_new(expected: P<Node>, sleep: P<Node>) -> bool {
    if expected.kind() == Kind::StringLiteral {
        let text = expected.text();
        return !text.is_empty() && !text_before(sleep).contains(text);
    }
    expected.for_each_child(&mut |child| names_something_new(child, sleep))
}

/// `false`, `null`, `0`, `""`, `[]`, `new Map()`: what a variable holds until something happens.
fn is_nothing(value: P<Node>) -> bool {
    match value.kind() {
        Kind::FalseKeyword | Kind::NullKeyword => true,
        Kind::NumericLiteral => value.text() == "0",
        Kind::Identifier => value.text() == "undefined",
        Kind::ArrayLiteralExpression => value.elements().is_empty(),
        Kind::NewExpression => value.arguments().is_empty(),
        Kind::AsExpression => value.expression().map(ast::skip_parentheses).is_some_and(is_nothing),
        _ => string_literal(value) == Some(""),
    }
}

/// Whether the object literal `start` has nothing for `state.done`, the member of it that `node` reads.
fn lacks(start: P<Node>, node: P<Node>) -> bool {
    let member = std::iter::successors(Some(ast::skip_parentheses(node)), |node| match node.kind() {
        Kind::PropertyAccessExpression | Kind::NonNullExpression | Kind::CallExpression => {
            node.expression().map(ast::skip_parentheses)
        }
        _ => None,
    })
    .filter(|node| node.kind() == Kind::PropertyAccessExpression)
    .last();
    let Some(name) = member.and_then(|member| member.name()) else {
        return false;
    };
    start
        .properties()
        .iter()
        .find(|property| property.name().is_some_and(|known| known.text() == name.text()))
        .is_none_or(|property| {
            property.kind() == Kind::PropertyAssignment
                && property.initializer().map(ast::skip_parentheses).is_some_and(is_nothing)
        })
}

/// Whether the test has checked before `sleep` that `actual` is not there: `expect(row).not.toHaveAttribute("data-open")`.
fn denied_before(node: P<Node>, sleep: P<Node>, actual: &str) -> bool {
    if node.pos() >= sleep.pos() {
        return false;
    }
    (node.kind() == Kind::CallExpression
        && check(node)
            .is_some_and(|check| (check.negated != check.expects_nothing()) && source_text(check.actual) == actual))
        || node.for_each_child(&mut |child| denied_before(child, sleep, actual))
}

/// Whether each of `read`, the declarations before `check`, has a name that a later one or `check` uses.
fn are_all_used(read: &[P<Node>], check: P<Node>) -> bool {
    read.iter().enumerate().all(|(position, declaration)| {
        let later = read.get(position + 1..).unwrap_or_default().iter().copied().chain([check]);
        let texts: Vec<&str> = later.map(source_text).collect();
        let list = declaration.as_variable_statement().declaration_list;
        list.as_variable_declaration_list().declarations().nodes().iter().any(|declaration| {
            declaration.name().is_some_and(|name| {
                name.kind() != Kind::Identifier || texts.iter().any(|text| text.contains(name.text()))
            })
        })
    })
}

/// Whether the test made the same check before `sleep`.
fn stated_before(node: P<Node>, sleep: P<Node>, text: &str) -> bool {
    if node.pos() >= sleep.pos() {
        return false;
    }
    (node.kind() == Kind::CallExpression && source_text(node) == text)
        || node.for_each_child(&mut |child| stated_before(child, sleep, text))
}

#[cfg(test)]
mod tests {
    use super::super::tests::analyze_files;
    use crate::facts::HelperDelay;

    const TIMERS: (&str, &str) = (
        "src/timers.d.ts",
        r#"declare module "node:timers/promises" { export function setTimeout(ms: number): Promise<void>; }"#,
    );

    #[test]
    fn functions_that_end_with_a_sleep_are_helpers() {
        let facts = analyze_files(
            "sleep-helpers",
            &[
                TIMERS,
                (
                    "src/helpers.test.ts",
                    r#"
                    import { setTimeout as delay } from "node:timers/promises";

                    export const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
                    export function labeled(_label: string, ms = 50) {
                        return new Promise<void>((r) => { setTimeout(() => r(), ms); });
                    }
                    export const nap = (ms = 0) => delay(ms);
                    export const flush = async () => { await delay(30); };
                    export const later = (run: () => void) => new Promise((r) => setTimeout(() => { run(); r(1); }, 30));
                    export const failAfter = (ms: number) => new Promise((_, fail) => setTimeout(fail, ms));
                    "#,
                ),
            ],
        );
        let file = facts.files.iter().find(|file| file.path == "src/helpers.test.ts").unwrap();
        let helpers: Vec<_> = file.sleep_helpers.iter().map(|helper| (&*helper.key.name, helper.delay)).collect();
        let param = |index, by_default| HelperDelay::Param { index, by_default };
        assert_eq!(
            helpers,
            [
                ("sleep", param(0, false)),
                ("labeled", param(1, true)),
                ("nap", param(0, false)),
                ("flush", HelperDelay::Fixed)
            ]
        );
    }
}
