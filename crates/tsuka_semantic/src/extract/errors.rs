use std::collections::BTreeMap;

use tsrs_ast::{self as ast, Kind, Node, NodeFlags, Symbol};
use tsrs_core::P;

use super::{Extractor, is_equality, member_or_ident, own_params, source_text, static_member_names, string_literal};
use crate::facts::{
    CatchHelperCall, ErrorMessage, ErrorTextCheck, ParamErrorTextCheck, SymbolKey, TextMatchMethod, ThrownError,
};

struct TextMatch {
    method: TextMatchMethod,
    needles: Vec<String>,
    case_insensitive: bool,
}

struct ErrorTextScope<'a> {
    error_param: &'a SymbolKey,
    text_vars: &'a BTreeMap<SymbolKey, bool>,
}

struct CatchScope<'a> {
    text: ErrorTextScope<'a>,
    try_callees: &'a [SymbolKey],
    inline_throws: &'a [ThrownError],
}

impl Extractor<'_> {
    pub(super) fn throw_statement(&mut self, stmt: P<Node>) {
        let expr = stmt.as_throw_statement().expression();
        if let Some(thrown) = self.extract_thrown(expr, stmt) {
            self.facts.thrown_errors.push(thrown);
        }
    }

    pub(super) fn promise_reject_call(&mut self, call: P<Node>) {
        if call.expression().and_then(static_member_names) == Some(("Promise", "reject"))
            && let Some(&first) = call.arguments().first()
            && let Some(thrown) = self.extract_thrown(first, call)
        {
            self.facts.thrown_errors.push(thrown);
        }
    }

    pub(super) fn promise_executor(&mut self, new_expr: P<Node>) {
        let mut thrown = Vec::new();
        self.collect_promise_executor_throws(new_expr, &mut thrown);
        self.facts.thrown_errors.extend(thrown);
    }

    fn collect_promise_executor_throws(&mut self, new_expr: P<Node>, out: &mut Vec<ThrownError>) {
        let Some(callee) = new_expr.expression().map(ast::skip_parentheses) else {
            return;
        };
        if callee.kind() != Kind::Identifier || callee.text() != "Promise" {
            return;
        }
        let Some(&executor) = new_expr.arguments().first() else {
            return;
        };
        let executor = ast::skip_parentheses(executor);
        if !matches!(executor.kind(), Kind::ArrowFunction | Kind::FunctionExpression) {
            return;
        }
        let Some(&reject_param) = executor.parameters().get(1) else {
            return;
        };
        if reject_param.name().is_none_or(|name| name.kind() != Kind::Identifier) {
            return;
        }
        let Some(reject_sym) = reject_param.symbol() else {
            return;
        };
        let Some(body) = executor.body() else {
            return;
        };
        self.collect_reject_calls(body, reject_sym, out);
    }

    fn collect_reject_calls(&mut self, node: P<Node>, reject_sym: P<Symbol>, out: &mut Vec<ThrownError>) {
        if node.kind() == Kind::CallExpression
            && let Some(callee) = node.expression().map(ast::skip_parentheses)
            && callee.kind() == Kind::Identifier
            && self.checker.get_symbol_at_location_exported(callee) == Some(reject_sym)
            && let Some(&first_arg) = node.arguments().first()
            && let Some(thrown) = self.extract_thrown(first_arg, node)
        {
            out.push(thrown);
        }
        node.for_each_child(&mut |child| {
            self.collect_reject_calls(child, reject_sym, out);
            false
        });
    }

    pub(super) fn try_statement(&mut self, try_stmt: P<Node>) {
        let data = try_stmt.as_try_statement();
        let Some(catch) = data.catch_clause else {
            return;
        };
        let catch_data = catch.as_catch_clause();
        let Some(var_decl) = catch_data.variable_declaration else {
            return;
        };
        let Some(param_key) = self.decl_key(var_decl) else {
            return;
        };
        self.scan_catch_body(data.try_block, &param_key, catch_data.block);
    }

    /// Handles `someCall().catch((e) => { if (e.message.includes("...")) ... })`.
    pub(super) fn dot_catch_call(&mut self, call: P<Node>) {
        let Some(callee) = call.expression().map(ast::skip_parentheses) else {
            return;
        };
        if callee.kind() != Kind::PropertyAccessExpression || callee.name().is_none_or(|name| name.text() != "catch") {
            return;
        }
        let Some(receiver) = callee.expression() else {
            return;
        };
        let Some(&handler) = call.arguments().first() else {
            return;
        };
        let handler = ast::skip_parentheses(handler);
        if !matches!(handler.kind(), Kind::ArrowFunction | Kind::FunctionExpression) {
            return;
        }
        let Some(&param) = handler.parameters().first() else {
            return;
        };
        let Some(param_key) = self.decl_key(param) else {
            return;
        };
        let Some(body) = handler.body() else {
            return;
        };
        self.scan_catch_body(receiver, &param_key, body);
    }

    /// Scans a project function or method's parameters for error-message text checks (`param.message`,
    /// `String(param)`, `param.toString()`) so error-object helpers called from `catch` blocks are checked.
    pub(super) fn scan_param_error_checks(&mut self, function: P<Node>, holder: &SymbolKey) {
        let Some(body) = function.body() else {
            return;
        };
        for (param_index, &param) in own_params(function).iter().enumerate() {
            if param.as_parameter_declaration().dot_dot_dot_token().is_some() {
                continue;
            }
            let Some(name) = param.name().filter(|name| name.kind() == Kind::Identifier) else {
                continue;
            };
            if !body_reads_param_error_text(body, name.text()) {
                continue;
            }
            let Some(param_key) = self.decl_key(param) else {
                continue;
            };
            let mut text_vars = BTreeMap::new();
            self.collect_text_vars(body, &param_key, &mut text_vars);
            let scope = ErrorTextScope { error_param: &param_key, text_vars: &text_vars };
            self.find_param_error_checks(body, holder, param_index, &scope);
        }
    }

    fn extract_thrown(&mut self, expr: P<Node>, site: P<Node>) -> Option<ThrownError> {
        let expr = ast::skip_parentheses(expr);
        let (msg_node, error_class) = match expr.kind() {
            Kind::NewExpression | Kind::CallExpression => {
                let error_class = expr
                    .expression()
                    .map(ast::skip_parentheses)
                    .and_then(|callee| self.resolve(callee))
                    .and_then(|sym| self.symbol_decl_key(sym));
                let first_arg = expr.arguments().first().copied()?;
                (first_arg, error_class)
            }
            _ => (expr, None),
        };
        let message = extract_message(msg_node)?;
        Some(ThrownError { from: self.enclosing_key().cloned(), at: self.loc(site), message, error_class })
    }

    fn collect_try_sources(
        &mut self,
        node: P<Node>,
        callees: &mut Vec<SymbolKey>,
        inline_throws: &mut Vec<ThrownError>,
    ) {
        match node.kind() {
            Kind::CallExpression => {
                if let Some(target) = node.expression().and_then(member_or_ident)
                    && let Some(sym) = self.resolve(target)
                    && let Some(key) = self.callable_or_method_key(sym)
                {
                    callees.push(key);
                }
            }
            Kind::ThrowStatement => {
                let expr = node.as_throw_statement().expression();
                if let Some(thrown) = self.extract_thrown(expr, node) {
                    inline_throws.push(thrown);
                }
            }
            Kind::NewExpression => {
                self.collect_promise_executor_throws(node, inline_throws);
            }
            _ => {}
        }
        if ast::is_function_like(node) || ast::is_class_like(node) {
            return;
        }
        node.for_each_child(&mut |child| {
            self.collect_try_sources(child, callees, inline_throws);
            false
        });
    }

    fn scan_catch_body(&mut self, source: P<Node>, catch_param: &SymbolKey, body: P<Node>) {
        let mut try_callees = Vec::new();
        let mut inline_throws = Vec::new();
        self.collect_try_sources(source, &mut try_callees, &mut inline_throws);
        try_callees.sort();
        try_callees.dedup();
        if try_callees.is_empty() && inline_throws.is_empty() {
            return;
        }
        // Maps local variable SymbolKey -> `case_insensitive` flag if derived from catch error text.
        let mut text_vars: BTreeMap<SymbolKey, bool> = BTreeMap::new();
        self.collect_text_vars(body, catch_param, &mut text_vars);
        let scope = CatchScope {
            text: ErrorTextScope { error_param: catch_param, text_vars: &text_vars },
            try_callees: &try_callees,
            inline_throws: &inline_throws,
        };
        self.find_error_checks(body, &scope);
    }

    fn collect_text_vars(&mut self, node: P<Node>, error_param: &SymbolKey, text_vars: &mut BTreeMap<SymbolKey, bool>) {
        if node.kind() == Kind::VariableDeclaration
            && let Some(init) = node.initializer()
            && let Some(ci) = self.error_text_expr(init, error_param, text_vars, 0)
            && let Some(var_key) = self.decl_key(node)
        {
            text_vars.insert(var_key, ci);
        }
        if ast::is_function_like(node) || ast::is_class_like(node) {
            return;
        }
        node.for_each_child(&mut |child| {
            self.collect_text_vars(child, error_param, text_vars);
            false
        });
    }

    fn find_error_checks(&mut self, node: P<Node>, scope: &CatchScope<'_>) {
        if node.kind() == Kind::CallExpression {
            self.record_catch_helper_call(node, scope);
        }
        if let Some(m) = self.match_text_check(node, &scope.text) {
            self.facts.error_text_checks.push(ErrorTextCheck {
                at: self.loc(node),
                method: m.method,
                needles: m.needles,
                case_insensitive: m.case_insensitive,
                try_callees: scope.try_callees.to_vec(),
                inline_throws: scope.inline_throws.to_vec(),
                holder: self.enclosing_key().cloned(),
            });
        }
        if ast::is_function_like(node) || ast::is_class_like(node) {
            return;
        }
        node.for_each_child(&mut |child| {
            self.find_error_checks(child, scope);
            false
        });
    }

    fn record_catch_helper_call(&mut self, call: P<Node>, scope: &CatchScope<'_>) {
        let mut matched_indices = Vec::new();
        for (param_index, &arg) in call.arguments().iter().enumerate() {
            if arg.kind() == Kind::SpreadElement {
                break;
            }
            if self.is_error_param(arg, scope.text.error_param) {
                matched_indices.push(param_index);
            }
        }
        if matched_indices.is_empty() {
            return;
        }
        let Some(helper) = call
            .expression()
            .and_then(member_or_ident)
            .and_then(|target| self.resolve(target))
            .and_then(|sym| self.callable_or_method_key(sym))
        else {
            return;
        };
        for param_index in matched_indices {
            self.facts.catch_helper_calls.push(CatchHelperCall {
                helper: helper.clone(),
                param_index,
                try_callees: scope.try_callees.to_vec(),
                inline_throws: scope.inline_throws.to_vec(),
            });
        }
    }

    fn find_param_error_checks(
        &mut self,
        node: P<Node>,
        holder: &SymbolKey,
        param_index: usize,
        scope: &ErrorTextScope<'_>,
    ) {
        if let Some(m) = self.match_text_check(node, scope) {
            self.facts.param_error_checks.push(ParamErrorTextCheck {
                holder: holder.clone(),
                param_index,
                at: self.loc(node),
                method: m.method,
                needles: m.needles,
                case_insensitive: m.case_insensitive,
            });
        }
        if ast::is_function_like(node) || ast::is_class_like(node) {
            return;
        }
        node.for_each_child(&mut |child| {
            self.find_param_error_checks(child, holder, param_index, scope);
            false
        });
    }

    fn match_text_check(&mut self, node: P<Node>, scope: &ErrorTextScope<'_>) -> Option<TextMatch> {
        match node.kind() {
            Kind::CallExpression => self.check_text_call(node, scope),
            Kind::BinaryExpression => self.check_text_equality(node, scope),
            Kind::CaseClause => self.check_text_case(node, scope),
            _ => None,
        }
    }

    fn check_text_equality(&mut self, binary: P<Node>, scope: &ErrorTextScope<'_>) -> Option<TextMatch> {
        let data = binary.as_binary_expression();
        if !is_equality(data.operator_token.kind()) {
            return None;
        }
        let (left, right) = (data.left, data.right.get());
        let (case_insensitive, needle_node) =
            if let Some(ci) = self.error_text_expr(left, scope.error_param, scope.text_vars, 0) {
                (ci, right)
            } else {
                let ci = self.error_text_expr(right, scope.error_param, scope.text_vars, 0)?;
                (ci, left)
            };
        let needle = self.const_needle_string(needle_node)?.to_owned();
        Some(TextMatch { method: TextMatchMethod::Equals, needles: vec![needle], case_insensitive })
    }

    fn check_text_case(&mut self, clause: P<Node>, scope: &ErrorTextScope<'_>) -> Option<TextMatch> {
        let switch = clause.parent()?.parent()?;
        let expr = switch.expression()?;
        let case_insensitive = self.error_text_expr(expr, scope.error_param, scope.text_vars, 0)?;
        let needle = clause.expression().and_then(|node| self.const_needle_string(node))?.to_owned();
        Some(TextMatch { method: TextMatchMethod::Equals, needles: vec![needle], case_insensitive })
    }

    fn check_text_call(&mut self, call: P<Node>, scope: &ErrorTextScope<'_>) -> Option<TextMatch> {
        let callee = call.expression().map(ast::skip_parentheses)?;
        if callee.kind() != Kind::PropertyAccessExpression {
            return None;
        }
        let method_name = callee.name()?.text();
        let receiver = ast::skip_parentheses(callee.expression()?);
        if method_name == "test"
            && let Some(regex_node) = self.const_needle_regex(receiver)
        {
            let arg = *call.arguments().first()?;
            let ci_expr = self.error_text_expr(arg, scope.error_param, scope.text_vars, 0)?;
            let (needles, ci_regex) = plain_regex_needles(source_text(regex_node))?;
            return Some(TextMatch {
                method: TextMatchMethod::RegexTest,
                needles,
                case_insensitive: ci_expr || ci_regex,
            });
        }
        let method = match method_name {
            "includes" => TextMatchMethod::Includes,
            "startsWith" => TextMatchMethod::StartsWith,
            "endsWith" => TextMatchMethod::EndsWith,
            _ => return None,
        };
        let case_insensitive = self.error_text_expr(receiver, scope.error_param, scope.text_vars, 0)?;
        let needle = self.const_needle_string(*call.arguments().first()?)?.to_owned();
        Some(TextMatch { method, needles: vec![needle], case_insensitive })
    }

    /// Reads a string literal directly or through one hop to a `const` variable initializer (catch side only).
    fn const_needle_string(&mut self, node: P<Node>) -> Option<&'static str> {
        if let Some(lit) = string_literal(node) {
            return Some(lit);
        }
        let inner = peel_type_wrappers(node)?;
        if inner.kind() != Kind::Identifier {
            return None;
        }
        let decl = self.resolve_decl(inner)?;
        if decl.kind() != Kind::VariableDeclaration
            || !ast::get_combined_node_flags(decl).intersects(NodeFlags::Constant)
        {
            return None;
        }
        string_literal(decl.initializer()?)
    }

    /// Reads a `RegularExpressionLiteral` directly or through one hop to a `const` variable initializer.
    fn const_needle_regex(&mut self, node: P<Node>) -> Option<P<Node>> {
        let inner = peel_type_wrappers(node)?;
        if inner.kind() == Kind::RegularExpressionLiteral {
            return Some(inner);
        }
        if inner.kind() != Kind::Identifier {
            return None;
        }
        let decl = self.resolve_decl(inner)?;
        if decl.kind() != Kind::VariableDeclaration
            || !ast::get_combined_node_flags(decl).intersects(NodeFlags::Constant)
        {
            return None;
        }
        let init = peel_type_wrappers(decl.initializer()?)?;
        (init.kind() == Kind::RegularExpressionLiteral).then_some(init)
    }

    /// Returns `Some(case_insensitive)` if `expr` evaluates to the caught error's message text
    /// (`e.message`, `String(e)`, `e.toString()`, `e instanceof Error ? e.message : String(e)`,
    /// optionally chained with `.toLowerCase()` / `.toUpperCase()` / `.trim()`).
    fn error_text_expr(
        &mut self,
        expr: P<Node>,
        error_param: &SymbolKey,
        text_vars: &BTreeMap<SymbolKey, bool>,
        depth: u32,
    ) -> Option<bool> {
        const MAX_DEPTH: u32 = 32;
        if depth > MAX_DEPTH {
            return None;
        }
        let expr = ast::skip_parentheses(expr);
        match expr.kind() {
            Kind::Identifier if !text_vars.is_empty() => {
                let key = self.identifier_decl_key(expr)?;
                text_vars.get(&key).copied()
            }
            Kind::PropertyAccessExpression => {
                let name = expr.name()?.text();
                if name != "message" {
                    return None;
                }
                let obj = ast::skip_parentheses(expr.expression()?);
                self.is_error_param(obj, error_param).then_some(false)
            }
            Kind::CallExpression => {
                let callee = expr.expression().map(ast::skip_parentheses)?;
                if callee.kind() == Kind::Identifier && callee.text() == "String" {
                    let arg = *expr.arguments().first()?;
                    return self.is_error_param(ast::skip_parentheses(arg), error_param).then_some(false);
                }
                if callee.kind() != Kind::PropertyAccessExpression {
                    return None;
                }
                let method = callee.name()?.text();
                let recv = ast::skip_parentheses(callee.expression()?);
                match method {
                    "toString" => self.is_error_param(recv, error_param).then_some(false),
                    "toLowerCase" | "toUpperCase" => {
                        self.error_text_expr(recv, error_param, text_vars, depth + 1).map(|_| true)
                    }
                    "trim" | "trimStart" | "trimEnd" => self.error_text_expr(recv, error_param, text_vars, depth + 1),
                    _ => None,
                }
            }
            Kind::ConditionalExpression => {
                let data = expr.as_conditional_expression();
                self.error_text_expr(data.when_true, error_param, text_vars, depth + 1)
                    .or_else(|| self.error_text_expr(data.when_false, error_param, text_vars, depth + 1))
            }
            _ => None,
        }
    }

    fn is_error_param(&mut self, node: P<Node>, error_param: &SymbolKey) -> bool {
        let mut node = ast::skip_parentheses(node);
        while matches!(node.kind(), Kind::AsExpression | Kind::TypeAssertionExpression | Kind::NonNullExpression) {
            let Some(inner) = node.expression() else {
                return false;
            };
            node = ast::skip_parentheses(inner);
        }
        node.kind() == Kind::Identifier
            && node.text() == &*error_param.name
            && self.identifier_decl_key(node).as_ref() == Some(error_param)
    }

    fn identifier_decl_key(&mut self, ident: P<Node>) -> Option<SymbolKey> {
        let sym = self.checker.get_symbol_at_location_exported(ident)?;
        self.symbol_decl_key(sym)
    }
}

fn peel_type_wrappers(mut node: P<Node>) -> Option<P<Node>> {
    node = ast::skip_parentheses(node);
    while matches!(node.kind(), Kind::AsExpression | Kind::SatisfiesExpression) {
        node = ast::skip_parentheses(node.expression()?);
    }
    Some(node)
}

fn peels_to_ident(mut node: P<Node>, name: &str) -> bool {
    node = ast::skip_parentheses(node);
    while matches!(node.kind(), Kind::AsExpression | Kind::TypeAssertionExpression | Kind::NonNullExpression) {
        let Some(inner) = node.expression() else {
            return false;
        };
        node = ast::skip_parentheses(inner);
    }
    node.kind() == Kind::Identifier && node.text() == name
}

fn body_reads_param_error_text(node: P<Node>, param_name: &str) -> bool {
    match node.kind() {
        Kind::PropertyAccessExpression
            if node.name().is_some_and(|name| name.text() == "message")
                && node.expression().is_some_and(|expr| peels_to_ident(expr, param_name)) =>
        {
            return true;
        }
        Kind::CallExpression => {
            if let Some(callee) = node.expression().map(ast::skip_parentheses) {
                if callee.kind() == Kind::Identifier
                    && callee.text() == "String"
                    && node.arguments().first().is_some_and(|&arg| peels_to_ident(arg, param_name))
                {
                    return true;
                }
                if callee.kind() == Kind::PropertyAccessExpression
                    && callee.name().is_some_and(|name| name.text() == "toString")
                    && callee.expression().is_some_and(|recv| peels_to_ident(recv, param_name))
                {
                    return true;
                }
            }
        }
        _ => {}
    }
    if ast::is_function_like(node) || ast::is_class_like(node) {
        return false;
    }
    let mut found = false;
    node.for_each_child(&mut |child| {
        if body_reads_param_error_text(child, param_name) {
            found = true;
            return true;
        }
        false
    });
    found
}

/// Extracts a static string message (exact literal or template/`+` chunks) from `node`.
fn extract_message(node: P<Node>) -> Option<ErrorMessage> {
    let node = ast::skip_parentheses(node);
    if let Some(exact) = string_literal(node) {
        return (!exact.is_empty()).then(|| ErrorMessage::Exact(exact.to_owned()));
    }
    let mut parts = Vec::new();
    collect_static_chunks(node, &mut parts);
    (!parts.is_empty()).then_some(ErrorMessage::Parts(parts))
}

pub(super) fn collect_static_chunks(root: P<Node>, out: &mut Vec<String>) {
    const MAX_DEPTH: u32 = 32;
    let mut work = vec![(root, 0u32)];
    while let Some((mut cur, depth)) = work.pop() {
        // Peel left-associative `+` chains iteratively so long `"a" + "b" + ...` chains stay O(1) stack.
        loop {
            cur = ast::skip_parentheses(cur);
            if cur.kind() == Kind::BinaryExpression {
                let data = cur.as_binary_expression();
                if data.operator_token.kind() == Kind::PlusToken {
                    if depth < MAX_DEPTH {
                        work.push((data.right.get(), depth + 1));
                    }
                    cur = data.left;
                    continue;
                }
            }
            break;
        }
        if let Some(lit) = string_literal(cur) {
            if !lit.is_empty() {
                out.push(lit.to_owned());
            }
            continue;
        }
        if cur.kind() == Kind::TemplateExpression {
            let data = cur.as_template_expression();
            let head = data.head.text();
            if !head.is_empty() {
                out.push(head.to_owned());
            }
            for &span in data.template_spans().nodes() {
                let chunk = span.as_template_span().literal.text();
                if !chunk.is_empty() {
                    out.push(chunk.to_owned());
                }
            }
        }
    }
}

/// Parses a plain literal regex or plain alternation such as `/busy/i` or `/not found|rate limited/i`.
/// Rejects the entire regex if any regex metacharacter other than `|` appears or if any alternation branch is empty.
fn plain_regex_needles(raw: &str) -> Option<(Vec<String>, bool)> {
    let rest = raw.strip_prefix('/')?;
    let slash = rest.rfind('/')?;
    let body = rest.get(..slash)?;
    let flags = rest.get(slash + 1..)?;
    if body.is_empty()
        || body
            .chars()
            .any(|ch| matches!(ch, '.' | '*' | '+' | '?' | '^' | '$' | '[' | ']' | '(' | ')' | '{' | '}' | '\\'))
    {
        return None;
    }
    let ci = flags.contains('i');
    let mut needles = Vec::new();
    for branch in body.split('|') {
        if branch.is_empty() {
            return None;
        }
        if ErrorTextCheck::is_valid_needle(branch) {
            needles.push(branch.to_owned());
        }
    }
    (!needles.is_empty()).then_some((needles, ci))
}
