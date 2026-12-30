// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

pub mod ast;
pub mod captures;
pub mod common;
pub mod format;
pub mod items;
pub mod visit;

use crate::lexer::token::Span as TokenSpan;
use crate::lexer::token::{Token, TokenKind};
use crate::parser::ast::*;
use crate::parser::common::{merge_token_spans, to_ast_span};

/// Distinguishes a source parse failure from a caller-requested interruption.
/// A cancelled parse must not be rendered as a source diagnostic.
#[derive(Debug, Eq, PartialEq)]
pub enum CancellableParseError {
    Parse(String),
    Cancelled,
}

/// `[T; EXPR]` (D-033): the parser stores a placeholder length that names a
/// hidden module constant `__array_len_<id>` holding EXPR, and
/// `semantic::resolve_array_lengths` replaces it with the constant's value
/// before semantic analysis. Placeholders are the top 2^32 values of `u64`
/// (no real array is that long); ids are unique in the process, so spans may
/// move (target views) and files may be parsed separately.
pub fn unresolved_array_length_id(len: u64) -> Option<u64> {
    (len > u64::MAX - (1 << 32)).then(|| u64::MAX - len)
}

/// The hidden module constant of placeholder `id`.
pub fn array_length_const_name(id: u64) -> String {
    format!("__array_len_{id}")
}

/// The object of a field, element or method access, or the target of an
/// assignment: `(p.a).b` is `p.a.b` and `(p.a) = v` is `p.a = v`, so that
/// moves and borrows of the place are seen as such (plan C20iv).
pub(crate) fn accessed(object: Expr) -> Expr {
    let mut place = &object;
    while let ExprKind::Group(inner) = &place.node {
        place = inner;
    }
    if !matches!(place.node, ExprKind::Ident(_) | ExprKind::Field { .. } | ExprKind::Index { .. }) {
        return object;
    }
    let mut object = object;
    while let ExprKind::Group(inner) = object.node {
        object = *inner;
    }
    object
}

fn next_array_length_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % (1 << 32)
}

/// Deepest expression tree the parser accepts: nesting (parentheses,
/// prefix operators, arguments) plus operator chains (`a + b + ...`).
/// Deeper trees would exhaust the compiler's stack in later passes.
pub const MAX_EXPRESSION_DEPTH: usize = 4000;

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    /// Nesting of `parse_expr` calls in the current expression.
    expr_depth: usize,
    /// Hidden module constants holding non-literal array lengths (D-033).
    array_length_items: Vec<Item>,
    /// Binary operators folded since the outermost `parse_expr` began.
    expr_folds: usize,
    source: Option<String>,
    source_files: Vec<crate::semantic::types::SourceFile>,
    /// Expression statements closed by `}` without `;`, with the error to report
    /// unless the enclosing function body consumes them as its tail (D-017).
    unterminated_tails: Vec<(Span, String)>,
    /// Trait bounds read by `parse_optional_generic_params` (`K: Hash + Eq`),
    /// attached by the item parser as `@bound(K, Hash)` attributes.
    pending_bounds: Vec<(String, String, Span)>,
    /// Inside an `if`/`for`/`match` head, `Name {}` is the body that follows,
    /// not an empty struct literal (parentheses lift the restriction).
    in_condition: bool,
    /// Inside a `match` scrutinee no `Name { ... }` is a struct literal: the
    /// brace opens the arms (`match c { Red: 1 }`). Parentheses, call
    /// arguments and blocks lift the restriction.
    in_scrutinee: bool,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            pos: 0,
            source: None,
            source_files: Vec::new(),
            unterminated_tails: Vec::new(),
            expr_depth: 0,
            array_length_items: Vec::new(),
            expr_folds: 0,
            in_condition: false,
            in_scrutinee: false,
            pending_bounds: Vec::new(),
        }
    }

    pub fn new_with_source(tokens: Vec<Token>, source: &str) -> Self {
        Self {
            tokens,
            pos: 0,
            source: Some(source.to_string()),
            source_files: Vec::new(),
            unterminated_tails: Vec::new(),
            expr_depth: 0,
            array_length_items: Vec::new(),
            expr_folds: 0,
            in_condition: false,
            in_scrutinee: false,
            pending_bounds: Vec::new(),
        }
    }

    pub fn new_with_source_files(
        tokens: Vec<Token>,
        source: &str,
        source_files: Vec<crate::semantic::types::SourceFile>,
    ) -> Self {
        Self {
            tokens,
            pos: 0,
            source: Some(source.to_string()),
            source_files,
            unterminated_tails: Vec::new(),
            expr_depth: 0,
            array_length_items: Vec::new(),
            expr_folds: 0,
            in_condition: false,
            in_scrutinee: false,
            pending_bounds: Vec::new(),
        }
    }

    pub fn parse(&mut self) -> Result<Program, String> {
        self.parse_with_checkpoint(|| Ok::<(), std::convert::Infallible>(()))
            .expect("an infallible parser checkpoint cannot fail")
    }

    /// Parse while polling before each top-level item.
    ///
    /// Parsing an item is intentionally still atomic: this keeps the existing
    /// parser error-recovery contract intact while allowing large generated
    /// files to stop between declarations.
    pub fn parse_with_checkpoint<E>(
        &mut self,
        mut checkpoint: impl FnMut() -> Result<(), E>,
    ) -> Result<Result<Program, String>, E> {
        let mut items = Vec::new();
        let start = self.current_span();
        let mut first_err: Option<String> = None;

        while !self.at(TokenKind::Eof) {
            checkpoint()?;
            match self.parse_item() {
                Ok(item) => items.push(item),
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                    self.synchronize_item();
                }
            }
        }

        if let Some(err) = first_err {
            return Ok(Err(err));
        }

        let end = self.current_span();
        let span = if items.is_empty() {
            None
        } else {
            Some(to_ast_span(merge_token_spans(start, end)))
        };
        items.append(&mut self.array_length_items);

        let mut program = Program { items, span };
        captures::desugar_mutable_captures(&mut program);
        Ok(Ok(program))
    }

    pub fn parse_cancellable(
        &mut self,
        cancellation: &crate::cancel::CancellationToken,
    ) -> Result<Program, CancellableParseError> {
        self.parse_with_checkpoint(|| cancellation.check())
            .map_err(|_| CancellableParseError::Cancelled)?
            .map_err(CancellableParseError::Parse)
    }

    fn parse_item(&mut self) -> Result<Item, String> {
        let attributes = self.parse_attributes()?;
        // Declaration modifiers are order-independent, matching methods in
        // an `impl`: both `pub unsafe fn` and `unsafe pub fn` are valid.
        let mut is_pub = false;
        let mut is_unsafe = false;
        loop {
            if self.at(TokenKind::Pub) {
                if is_pub {
                    return Err(self.err_here_with_code(
                        "E03",
                        "duplicate `pub` declaration modifier".to_string(),
                    ));
                }
                self.advance();
                is_pub = true;
            } else if self.at(TokenKind::Unsafe) {
                if is_unsafe {
                    return Err(self.err_here_with_code(
                        "E03",
                        "duplicate `unsafe` declaration modifier".to_string(),
                    ));
                }
                self.advance();
                is_unsafe = true;
            } else {
                break;
            }
        }
        if is_unsafe && !self.at(TokenKind::Fn) {
            return Err(self.err_here_with_code(
                "E03",
                "`unsafe` is only valid before a function declaration".to_string(),
            ));
        }
        match self.peek_kind() {
            TokenKind::Error(msg) => {
                Err(self.err_here_with_code("E00", format!("lexer error: {}", msg)))
            }
            TokenKind::Import => self.parse_import(is_pub, attributes),
            TokenKind::Fn => self.parse_fn(attributes, is_unsafe, is_pub),
            TokenKind::Struct => self.parse_struct(attributes, is_pub),
            TokenKind::Union => self.parse_union(attributes, is_pub),
            TokenKind::Trait => self.parse_trait(attributes, is_pub),
            TokenKind::Enum => self.parse_enum(attributes, is_pub),
            TokenKind::Impl => self.parse_impl(),
            TokenKind::Type => self.parse_type_alias(attributes, is_pub),
            TokenKind::Var => self.parse_foreign_global(attributes, is_pub),
            TokenKind::Const => self.parse_const_item(attributes, is_pub),
            other => Err(self.err_here_with_code(
                "E03",
                format!("unexpected token in item position: {}", other),
            )),
        }
    }

    pub(crate) fn parse_attributes(&mut self) -> Result<Vec<Attribute>, String> {
        let mut attrs = Vec::new();
        while self.at(TokenKind::At) {
            let at_tok = self.advance();
            let name = self.parse_ident()?;
            let start = at_tok.span;
            let mut args = Vec::new();
            if self.at(TokenKind::LParen) {
                self.advance();
                while !self.at(TokenKind::RParen) && !self.at(TokenKind::Eof) {
                    // key = value  OR  bare value
                    let first = self.advance();
                    let first_val = match first.kind {
                        TokenKind::StringLit(s) => AttrVal::Str(s),
                        TokenKind::Int(n) => AttrVal::Int(n),
                        TokenKind::Ident(s) => {
                            if self.at(TokenKind::Eq) {
                                self.advance();
                                let val_tok = self.advance();
                                let val = match val_tok.kind {
                                    TokenKind::StringLit(s) => AttrVal::Str(s),
                                    TokenKind::Int(n) => AttrVal::Int(n),
                                    TokenKind::Ident(v) => AttrVal::Ident(v),
                                    other => {
                                        return Err(self.err_tok(
                                            val_tok.span,
                                            format!("expected attribute value, found {}", other),
                                        ));
                                    }
                                };
                                args.push(AttrArg::KeyValue(s, val));
                                if self.at(TokenKind::Comma) {
                                    self.advance();
                                }
                                continue;
                            }
                            AttrVal::Ident(s)
                        }
                        other => {
                            return Err(self.err_tok(
                                first.span,
                                format!("expected attribute argument, found {}", other),
                            ));
                        }
                    };
                    args.push(AttrArg::Positional(first_val));
                    if self.at(TokenKind::Comma) {
                        self.advance();
                    }
                }
                self.expect(TokenKind::RParen)?;
            }
            let end_span = self.current_span();
            attrs.push(Attribute {
                name,
                args,
                span: to_ast_span(crate::parser::common::merge_token_spans(start, end_span)),
            });
        }
        Ok(attrs)
    }

    // ===== statements =====

    pub fn parse_stmt(&mut self) -> Result<Stmt, String> {
        if self.at(TokenKind::At) {
            let attrs = self.parse_attributes()?;
            if attrs.len() == 1 && attrs[0].name == "cfg" && self.at(TokenKind::LBrace) {
                let condition = attrs.into_iter().next().unwrap();
                let start = condition.span;
                let body = self.parse_block()?;
                let span = Span::merge(start, body.span);
                return Ok(Spanned::new(StmtKind::CfgBlock { condition, body }, span));
            }
            // Allow attributes on var/const statements
            match self.peek_kind() {
                TokenKind::Var => return self.parse_var_stmt_with_attrs(attrs),
                TokenKind::Const => return self.parse_const_stmt_with_attrs(attrs),
                _ => return Err(self.err_here_with_code(
                    "E03",
                    "attributes on statements are only supported for @cfg blocks, var, and const"
                        .to_string(),
                )),
            }
        }
        if self.at(TokenKind::Unsafe) {
            let t = self.advance().span;
            let body = self.parse_block()?;
            let span = Span::merge(to_ast_span(t), body.span);
            return Ok(Spanned::new(StmtKind::UnsafeBlock { body }, span));
        }
        match self.peek_kind() {
            TokenKind::Var => self.parse_var_stmt(),
            TokenKind::Const => self.parse_const_stmt(),
            TokenKind::Return => self.parse_return_stmt(),
            TokenKind::If => self.parse_if_stmt(),
            TokenKind::For => self.parse_for_stmt(),
            TokenKind::Break => self.parse_break_stmt(),
            TokenKind::Continue => self.parse_continue_stmt(),
            _ => self.parse_expr_stmt(),
        }
    }

    pub fn parse_block(&mut self) -> Result<Block, String> {
        // Statements inside the body are not part of an enclosing head.
        let outer = std::mem::replace(&mut self.in_condition, false);
        let scrutinee = std::mem::replace(&mut self.in_scrutinee, false);
        let block = self.parse_block_contents();
        self.in_condition = outer;
        self.in_scrutinee = scrutinee;
        block
    }

    fn parse_block_contents(&mut self) -> Result<Block, String> {
        let lbrace = self.expect(TokenKind::LBrace)?.span;
        let mut stmts = Vec::new();
        let mut first_err: Option<String> = None;

        while !self.at(TokenKind::RBrace) {
            if self.at(TokenKind::Eof) {
                // An earlier error (such as an unterminated string that ran
                // to the end of input) explains the EOF better.
                return Err(first_err.unwrap_or_else(|| {
                    self.err_here_with_code("E04", "unexpected EOF while parsing block".to_string())
                }));
            }

            // Skip empty statements (extra semicolons).
            while self.at(TokenKind::Semicolon) {
                self.advance();
            }
            if self.at(TokenKind::RBrace) || self.at(TokenKind::Eof) {
                break;
            }

            match self.parse_stmt() {
                Ok(stmt) => stmts.push(stmt),
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                    self.synchronize_stmt();
                }
            }
        }

        let rbrace = match self.expect(TokenKind::RBrace) {
            Ok(token) => token.span,
            Err(error) => return Err(first_err.unwrap_or(error)),
        };

        if let Some(err) = first_err {
            return Err(err);
        }

        Ok(Block {
            stmts,
            span: to_ast_span(merge_token_spans(lbrace, rbrace)),
        })
    }

    /// Parse a function body whose final expression may omit `;` (D-017).
    /// In a function returning a value that expression becomes `ret expr;`;
    /// in a `void` or `!` function it stays an expression statement.
    pub(crate) fn parse_function_body(&mut self, returns_value: bool) -> Result<Block, String> {
        let outer = std::mem::take(&mut self.unterminated_tails);
        let parsed = self.parse_block().and_then(|mut body| {
            self.finalize_tail(&mut body, returns_value)?;
            match self.unterminated_tails.first() {
                Some((_, error)) => Err(error.clone()),
                None => Ok(body),
            }
        });
        self.unterminated_tails = outer;
        parsed
    }

    /// Consume the unterminated expression ending `block` and, recursively,
    /// the branches of a final `if` statement or `unsafe` block.
    fn finalize_tail(&mut self, block: &mut Block, returns_value: bool) -> Result<(), String> {
        let Some(last) = block.stmts.last_mut() else {
            return Ok(());
        };
        match &mut last.node {
            StmtKind::ExprStmt(expr) => {
                let Some(index) = self
                    .unterminated_tails
                    .iter()
                    .position(|(span, _)| *span == expr.span)
                else {
                    return Ok(());
                };
                self.unterminated_tails.remove(index);
                if returns_value {
                    let span = expr.span;
                    let StmtKind::ExprStmt(expr) =
                        std::mem::replace(&mut last.node, StmtKind::Return(None))
                    else {
                        unreachable!("matched an expression statement");
                    };
                    *last = Spanned::new(StmtKind::Return(Some(expr)), span);
                }
            }
            StmtKind::If {
                then_block,
                else_if,
                else_block,
                ..
            } => {
                if returns_value
                    && else_block.is_none()
                    && let Some(span) = std::iter::once(&*then_block)
                        .chain(else_if.iter().map(|(_, block)| block))
                        .find_map(|block| self.unterminated_tail_of(block))
                {
                    return Err(self.render_ast_diagnostic(
                        "E02",
                        "an `if` without `else` cannot produce the function's value; add an `else` branch or use `ret`"
                            .to_string(),
                        span,
                    ));
                }
                self.finalize_tail(then_block, returns_value)?;
                for (_, block) in else_if {
                    self.finalize_tail(block, returns_value)?;
                }
                if let Some(block) = else_block {
                    self.finalize_tail(block, returns_value)?;
                }
            }
            StmtKind::UnsafeBlock { body } => self.finalize_tail(body, returns_value)?,
            _ => {}
        }
        Ok(())
    }

    fn unterminated_tail_of(&self, block: &Block) -> Option<Span> {
        let Some(Spanned {
            node: StmtKind::ExprStmt(expr),
            ..
        }) = block.stmts.last()
        else {
            return None;
        };
        self.unterminated_tails
            .iter()
            .any(|(span, _)| *span == expr.span)
            .then_some(expr.span)
    }

    fn parse_var_stmt(&mut self) -> Result<Stmt, String> {
        self.parse_var_stmt_with_attrs(Vec::new())
    }

    fn parse_var_stmt_with_attrs(&mut self, attributes: Vec<Attribute>) -> Result<Stmt, String> {
        let start = self.expect(TokenKind::Var)?.span;

        let name = self.parse_ident()?;

        let ty = if self.at(TokenKind::Colon) {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };

        let value = if self.at(TokenKind::Eq) {
            self.advance();
            Some(self.parse_expr()?)
        } else {
            None
        };

        let semi = self.expect(TokenKind::Semicolon)?.span;

        Ok(Spanned::new(
            StmtKind::Var {
                name,
                ty,
                value,
                attributes,
            },
            to_ast_span(merge_token_spans(start, semi)),
        ))
    }

    fn parse_const_item(&mut self, attributes: Vec<Attribute>, public: bool) -> Result<Item, String> {
        let start = self.expect(TokenKind::Const)?.span;
        let name = self.parse_ident()?;
        if !self.at(TokenKind::Colon) {
            return Err(self.err_here_with_code(
                "E02",
                format!("module-level const `{name}` needs a type: `const {name}: T = value;`"),
            ));
        }
        self.advance();
        let ty = self.parse_type()?;
        self.expect(TokenKind::Eq)?;
        let value = self.parse_expr()?;
        let semi = self.expect(TokenKind::Semicolon)?.span;
        Ok(Spanned::new(
            ItemKind::Const {
                name,
                ty,
                value,
                attributes,
                public,
            },
            to_ast_span(merge_token_spans(start, semi)),
        ))
    }

    fn parse_const_stmt(&mut self) -> Result<Stmt, String> {
        self.parse_const_stmt_with_attrs(Vec::new())
    }

    fn parse_const_stmt_with_attrs(&mut self, attributes: Vec<Attribute>) -> Result<Stmt, String> {
        let start = self.expect(TokenKind::Const)?.span;

        let name = self.parse_ident()?;

        let ty = if self.at(TokenKind::Colon) {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };

        self.expect(TokenKind::Eq)?;
        let value = self.parse_expr()?;
        let semi = self.expect(TokenKind::Semicolon)?.span;

        Ok(Spanned::new(
            StmtKind::Const {
                name,
                ty,
                value,
                attributes,
            },
            to_ast_span(merge_token_spans(start, semi)),
        ))
    }

    fn parse_return_stmt(&mut self) -> Result<Stmt, String> {
        let start = self.expect(TokenKind::Return)?.span;

        let expr = if self.at(TokenKind::Semicolon) {
            None
        } else {
            Some(self.parse_expr()?)
        };

        let semi = self.expect(TokenKind::Semicolon)?.span;

        Ok(Spanned::new(
            StmtKind::Return(expr),
            to_ast_span(merge_token_spans(start, semi)),
        ))
    }

    fn parse_break_stmt(&mut self) -> Result<Stmt, String> {
        let start = self.expect(TokenKind::Break)?.span;
        let semi = self.expect(TokenKind::Semicolon)?.span;
        Ok(Spanned::new(
            StmtKind::Break,
            to_ast_span(merge_token_spans(start, semi)),
        ))
    }

    fn parse_continue_stmt(&mut self) -> Result<Stmt, String> {
        let start = self.expect(TokenKind::Continue)?.span;
        let semi = self.expect(TokenKind::Semicolon)?.span;
        Ok(Spanned::new(
            StmtKind::Continue,
            to_ast_span(merge_token_spans(start, semi)),
        ))
    }

    /// The head expression of `if`, `for` or `match`, followed by a block.
    fn parse_condition(&mut self) -> Result<Expr, String> {
        let outer = std::mem::replace(&mut self.in_condition, true);
        let condition = self.parse_expr();
        self.in_condition = outer;
        condition
    }

    fn parse_if_stmt(&mut self) -> Result<Stmt, String> {
        let start = self.expect(TokenKind::If)?.span;

        // Parentheses are optional: `(a) || b` is an ordinary expression.
        let condition = self.parse_condition()?;

        let then_block = self.parse_block()?;

        let mut else_if = Vec::new();
        let mut else_block = None;

        while self.at(TokenKind::Else) {
            self.advance();
            if self.at(TokenKind::If) {
                self.advance(); // consume `if`
                let else_if_condition = self.parse_condition()?;
                let else_if_then = self.parse_block()?;
                else_if.push((else_if_condition, else_if_then));
            } else {
                else_block = Some(self.parse_block()?);
                break;
            }
        }

        let end_span = else_block
            .as_ref()
            .map(|b| b.span)
            .or_else(|| else_if.last().map(|(_, b)| b.span))
            .unwrap_or(then_block.span);

        Ok(Spanned::new(
            StmtKind::If {
                condition,
                then_block,
                else_if,
                else_block,
            },
            Span::merge(to_ast_span(start), end_span),
        ))
    }

    fn parse_for_stmt(&mut self) -> Result<Stmt, String> {
        // The whole head is a condition context; `parse_block` lifts it.
        let outer = std::mem::replace(&mut self.in_condition, true);
        let statement = self.parse_for_stmt_head();
        self.in_condition = outer;
        statement
    }

    fn parse_for_stmt_head(&mut self) -> Result<Stmt, String> {
        let start = self.expect(TokenKind::For)?.span;

        // `for {}` — infinite loop
        if self.at(TokenKind::LBrace) {
            let body = self.parse_block()?;
            let end = body.span;
            return Ok(Spanned::new(
                StmtKind::For {
                    kind: ForLoop::Cond { condition: None },
                    body,
                },
                Span::merge(to_ast_span(start), end),
            ));
        }

        // `for ; cond ; upd {}` — C-style with empty init, or `for ;; {}` infinite
        if self.at(TokenKind::Semicolon) {
            self.advance(); // first `;`
            let condition = if self.at(TokenKind::Semicolon) {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect(TokenKind::Semicolon)?; // second `;`
            let update = if self.at(TokenKind::LBrace) {
                None
            } else {
                Some(self.parse_expr()?)
            };
            let body = self.parse_block()?;
            let end = body.span;
            return Ok(Spanned::new(
                StmtKind::For {
                    kind: ForLoop::CStyle {
                        init: None,
                        condition,
                        update,
                    },
                    body,
                },
                Span::merge(to_ast_span(start), end),
            ));
        }

        // `for var name [, name] : iter` or `for var name = init ; cond ; update`
        if self.at(TokenKind::Var) {
            self.advance(); // consume 'var'

            let (first_var, first_span) = self.parse_ident_with_span()?;

            // Check for comma (multiple binding vars in Each form)
            let mut vars = vec![first_var.clone()];
            let mut var_spans = vec![first_span];
            if self.at(TokenKind::Comma) {
                self.advance();
                let (name, span) = self.parse_ident_with_span()?;
                vars.push(name);
                var_spans.push(span);
            }

            if self.at(TokenKind::Colon) {
                // Each form: `for var i : 0..10` or `for var e : collection`
                self.advance(); // consume `:`
                let lhs = self.parse_logical_or()?;
                let iter = if self.at(TokenKind::DotDot) || self.at(TokenKind::DotDotEq) {
                    let inclusive = self.at(TokenKind::DotDotEq);
                    self.advance();
                    let rhs = self.parse_expr()?;
                    ForIter::Range {
                        start: Box::new(lhs),
                        end: Box::new(rhs),
                        inclusive,
                    }
                } else {
                    ForIter::Iter(Box::new(lhs))
                };
                let body = self.parse_block()?;
                let end = body.span;
                return Ok(Spanned::new(
                    StmtKind::For {
                        kind: ForLoop::Each {
                            vars,
                            var_spans,
                            iter,
                        },
                        body,
                    },
                    Span::merge(to_ast_span(start), end),
                ));
            } else if self.at(TokenKind::Eq) {
                // C-style init: `for var i = 0; i < 10; i++`
                self.advance(); // consume `=`
                let init_val = self.parse_expr()?;
                let init_span = init_val.span;
                let init_stmt = Spanned::new(
                    StmtKind::Var {
                        name: first_var,
                        ty: None,
                        value: Some(init_val),
                        attributes: Vec::new(),
                    },
                    init_span,
                );
                self.expect(TokenKind::Semicolon)?;
                let condition = if self.at(TokenKind::Semicolon) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                self.expect(TokenKind::Semicolon)?;
                let update = if self.at(TokenKind::LBrace) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                let body = self.parse_block()?;
                let end = body.span;
                return Ok(Spanned::new(
                    StmtKind::For {
                        kind: ForLoop::CStyle {
                            init: Some(Box::new(init_stmt)),
                            condition,
                            update,
                        },
                        body,
                    },
                    Span::merge(to_ast_span(start), end),
                ));
            } else {
                return Err(self.err_here_with_code(
                    "E02",
                    "expected ':' or '=' after for loop variable name".to_string(),
                ));
            }
        }

        // No `var` — parse expression first, then decide form
        let expr = self.parse_expr()?;

        // Two-var without `var`: `for i, v : collection {}`
        let extra_var = if self.at(TokenKind::Comma) {
            self.advance();
            Some(self.parse_ident_with_span()?)
        } else {
            None
        };

        // Each form without `var`: `for i : 0..10 {}` or `for i : collection {}`
        if self.at(TokenKind::Colon) {
            let first = match &expr.node {
                ExprKind::Ident(name) => name.clone(),
                _ => {
                    return Err(self.err_here_with_code(
                        "E01",
                        "expected identifier as for-loop binding variable".to_string(),
                    ));
                }
            };
            let mut vars = vec![first];
            let mut var_spans = vec![expr.span];
            if let Some((name, span)) = extra_var {
                vars.push(name);
                var_spans.push(span);
            }
            self.advance(); // consume `:`
            let lhs = self.parse_logical_or()?;
            let iter = if self.at(TokenKind::DotDot) || self.at(TokenKind::DotDotEq) {
                let inclusive = self.at(TokenKind::DotDotEq);
                self.advance();
                let rhs = self.parse_expr()?;
                ForIter::Range {
                    start: Box::new(lhs),
                    end: Box::new(rhs),
                    inclusive,
                }
            } else {
                ForIter::Iter(Box::new(lhs))
            };
            let body = self.parse_block()?;
            let end = body.span;
            return Ok(Spanned::new(
                StmtKind::For {
                    kind: ForLoop::Each {
                        vars,
                        var_spans,
                        iter,
                    },
                    body,
                },
                Span::merge(to_ast_span(start), end),
            ));
        }

        // extra_var set but no colon → invalid syntax
        if extra_var.is_some() {
            return Err(self.err_here_with_code(
                "E02",
                "expected ':' after for-loop binding variables".to_string(),
            ));
        }

        if self.at(TokenKind::LBrace) {
            // `for cond {}` — while-like or `for 1 {}`
            let body = self.parse_block()?;
            let end = body.span;
            return Ok(Spanned::new(
                StmtKind::For {
                    kind: ForLoop::Cond {
                        condition: Some(expr),
                    },
                    body,
                },
                Span::merge(to_ast_span(start), end),
            ));
        }

        if self.at(TokenKind::Semicolon) {
            // C-style with expr as init: `for expr; cond; update {}`
            self.advance(); // consume `;`
            let condition = if self.at(TokenKind::Semicolon) {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect(TokenKind::Semicolon)?;
            let update = if self.at(TokenKind::LBrace) {
                None
            } else {
                Some(self.parse_expr()?)
            };
            let body = self.parse_block()?;
            let end = body.span;
            let init_span = expr.span;
            let init_stmt = Spanned::new(StmtKind::ExprStmt(expr), init_span);
            return Ok(Spanned::new(
                StmtKind::For {
                    kind: ForLoop::CStyle {
                        init: Some(Box::new(init_stmt)),
                        condition,
                        update,
                    },
                    body,
                },
                Span::merge(to_ast_span(start), end),
            ));
        }

        Err(self.err_here_with_code(
            "E02",
            "expected '{' or ';' after for loop expression".to_string(),
        ))
    }

    fn parse_expr_stmt(&mut self) -> Result<Stmt, String> {
        let expr = self.parse_expr()?;
        if self.at(TokenKind::RBrace) {
            // Possibly a function-body tail; `parse_function_body` decides.
            let error = self.err_here_with_code(
                "E02",
                "expected ;, found } (only the final expression of a function body may omit `;`)"
                    .to_string(),
            );
            self.unterminated_tails.push((expr.span, error));
            let span = expr.span;
            return Ok(Spanned::new(StmtKind::ExprStmt(expr), span));
        }
        let semi = self.expect(TokenKind::Semicolon)?.span;
        let span = Span::merge(expr.span, to_ast_span(semi));
        Ok(Spanned::new(StmtKind::ExprStmt(expr), span))
    }

    // ===== expressions (precedence climbing) =====
    // assignment (=, right-assoc)
    // logical or (||)
    // logical and (&&)
    // equality (==, !=)
    // comparison (<, <=, >, >=)
    // term (+, -)
    // factor (*, /, %)
    // unary (!, -)
    // postfix (call, field, method-call)
    // primary

    pub fn parse_expr(&mut self) -> Result<Expr, String> {
        if self.expr_depth == 0 {
            self.expr_folds = 0;
        }
        self.expr_depth += 1;
        let result = match self.check_expression_depth() {
            Ok(()) => self.parse_assignment(),
            Err(error) => Err(error),
        };
        self.expr_depth -= 1;
        result
    }

    /// E06 when the expression tree would get deeper than
    /// [`MAX_EXPRESSION_DEPTH`].
    fn check_expression_depth(&self) -> Result<(), String> {
        if self.expr_depth + self.expr_folds > MAX_EXPRESSION_DEPTH {
            return Err(self.err_here_with_code(
                "E06",
                format!(
                    "expression nested too deeply (more than {MAX_EXPRESSION_DEPTH} levels of parentheses, operands and operators); split it with local variables"
                ),
            ));
        }
        Ok(())
    }

    /// Count one folded binary operator (the tree gets one level deeper).
    fn fold_binary(&mut self) -> Result<(), String> {
        self.expr_folds += 1;
        self.check_expression_depth()
    }

    fn parse_assignment(&mut self) -> Result<Expr, String> {
        let left = self.parse_range()?;

        if self.at(TokenKind::Eq) {
            self.advance();
            let value = self.parse_assignment()?;
            let span = Span::merge(left.span, value.span);
            return Ok(Spanned::new(
                ExprKind::Assign {
                    target: Box::new(accessed(left)),
                    value: Box::new(value),
                },
                span,
            ));
        }

        let compound_op = match self.peek_kind() {
            TokenKind::PlusEq => Some(CompoundAssignOp::Add),
            TokenKind::MinusEq => Some(CompoundAssignOp::Sub),
            TokenKind::StarEq => Some(CompoundAssignOp::Mul),
            TokenKind::SlashEq => Some(CompoundAssignOp::Div),
            TokenKind::PercentEq => Some(CompoundAssignOp::Mod),
            _ => None,
        };

        if let Some(op) = compound_op {
            self.advance();
            let value = self.parse_assignment()?;
            let span = Span::merge(left.span, value.span);
            return Ok(Spanned::new(
                ExprKind::CompoundAssign {
                    target: Box::new(accessed(left)),
                    op,
                    value: Box::new(value),
                },
                span,
            ));
        }

        Ok(left)
    }

    fn parse_range(&mut self) -> Result<Expr, String> {
        let mut range = self.parse_logical_or()?;
        while self.at(TokenKind::DotDotEq) || self.at(TokenKind::DotDot) {
            let (inclusive, operator_span) = if self.at(TokenKind::DotDotEq) {
                (true, to_ast_span(self.advance().span))
            } else {
                (false, to_ast_span(self.advance().span))
            };
            let end = self.parse_logical_or()?;
            let span = Span::merge(range.span, end.span);
            let start_cast_span = Span::new(
                range.span.line,
                range.span.col,
                range.span.start,
                operator_span.start + 1,
            );
            let end_cast_span = Span::new(
                end.span.line,
                end.span.col,
                operator_span.end - 1,
                end.span.end,
            );
            // Distinct spans prevent the synthetic `as i64` casts from
            // overwriting the inner bound annotations (`resolved_fn`, types).
            let cast = |expr: Expr, cast_span: Span| {
                let expr_span = expr.span;
                Spanned::new(
                    ExprKind::Cast {
                        expr: Box::new(expr),
                        ty: Spanned::new(TypeKind::Int64, expr_span),
                    },
                    cast_span,
                )
            };
            range = Spanned::new(
                ExprKind::StructInit {
                    name: "Range".to_string(),
                    fields: vec![
                        ("start".to_string(), cast(range, start_cast_span)),
                        ("end".to_string(), cast(end, end_cast_span)),
                        (
                            "inclusive".to_string(),
                            Spanned::new(
                                ExprKind::Literal(Literal::Bool(inclusive)),
                                operator_span,
                            ),
                        ),
                    ],
                },
                span,
            );
        }
        Ok(range)
    }

    fn parse_logical_or(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_logical_and()?;

        while self.match_or_or() {
            let right = self.parse_logical_and()?;
            let span = Span::merge(expr.span, right.span);
            self.fold_binary()?;
            expr = Spanned::new(
                ExprKind::Binary {
                    left: Box::new(expr),
                    op: BinOpKind::OrOr,
                    right: Box::new(right),
                },
                span,
            );
        }

        Ok(expr)
    }

    fn parse_logical_and(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_equality()?;

        while self.match_and_and() {
            let right = self.parse_equality()?;
            let span = Span::merge(expr.span, right.span);
            self.fold_binary()?;
            expr = Spanned::new(
                ExprKind::Binary {
                    left: Box::new(expr),
                    op: BinOpKind::AndAnd,
                    right: Box::new(right),
                },
                span,
            );
        }

        Ok(expr)
    }

    fn parse_equality(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_comparison()?;

        loop {
            let op = if self.at(TokenKind::EqEq) {
                self.advance();
                Some(BinOpKind::EqEq)
            } else if self.at(TokenKind::NotEq) {
                self.advance();
                Some(BinOpKind::NotEq)
            } else {
                None
            };

            let Some(op) = op else { break };

            let right = self.parse_comparison()?;
            let span = Span::merge(expr.span, right.span);
            self.fold_binary()?;
            expr = Spanned::new(
                ExprKind::Binary {
                    left: Box::new(expr),
                    op,
                    right: Box::new(right),
                },
                span,
            );
        }

        Ok(expr)
    }

    fn parse_comparison(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_bitwise_or()?;

        loop {
            let op = match self.peek_kind() {
                TokenKind::Lt => {
                    self.advance();
                    Some(BinOpKind::Lt)
                }
                TokenKind::LtEq => {
                    self.advance();
                    Some(BinOpKind::LtEq)
                }
                TokenKind::Gt => {
                    self.advance();
                    Some(BinOpKind::Gt)
                }
                TokenKind::GtEq => {
                    self.advance();
                    Some(BinOpKind::GtEq)
                }
                _ => None,
            };

            let Some(op) = op else { break };

            let right = self.parse_bitwise_or()?;
            let span = Span::merge(expr.span, right.span);
            self.fold_binary()?;
            expr = Spanned::new(
                ExprKind::Binary {
                    left: Box::new(expr),
                    op,
                    right: Box::new(right),
                },
                span,
            );
        }

        Ok(expr)
    }

    fn parse_bitwise_or(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_bitwise_xor()?;

        while self.at(TokenKind::Pipe) {
            let save = self.pos;
            self.advance();
            // `||` is handled at the logical-or level; backtrack if we see `||`.
            if self.at(TokenKind::Pipe) {
                self.pos = save;
                break;
            }
            let right = self.parse_bitwise_xor()?;
            let span = Span::merge(expr.span, right.span);
            self.fold_binary()?;
            expr = Spanned::new(
                ExprKind::Binary {
                    left: Box::new(expr),
                    op: BinOpKind::BitOr,
                    right: Box::new(right),
                },
                span,
            );
        }

        Ok(expr)
    }

    fn parse_bitwise_xor(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_bitwise_and()?;

        while self.at(TokenKind::Caret) {
            self.advance();
            let right = self.parse_bitwise_and()?;
            let span = Span::merge(expr.span, right.span);
            self.fold_binary()?;
            expr = Spanned::new(
                ExprKind::Binary {
                    left: Box::new(expr),
                    op: BinOpKind::BitXor,
                    right: Box::new(right),
                },
                span,
            );
        }

        Ok(expr)
    }

    fn parse_bitwise_and(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_shift()?;

        while self.at(TokenKind::Ampersand) {
            let save = self.pos;
            self.advance();
            // `&&` is handled at the logical-and level; backtrack if we see `&&`.
            if self.at(TokenKind::Ampersand) {
                self.pos = save;
                break;
            }
            let right = self.parse_shift()?;
            let span = Span::merge(expr.span, right.span);
            self.fold_binary()?;
            expr = Spanned::new(
                ExprKind::Binary {
                    left: Box::new(expr),
                    op: BinOpKind::BitAnd,
                    right: Box::new(right),
                },
                span,
            );
        }

        Ok(expr)
    }

    fn parse_term(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_factor()?;

        loop {
            let op = match self.peek_kind() {
                TokenKind::Plus => {
                    self.advance();
                    Some(BinOpKind::Add)
                }
                TokenKind::Minus => {
                    self.advance();
                    Some(BinOpKind::Sub)
                }
                _ => None,
            };

            let Some(op) = op else { break };

            let right = self.parse_factor()?;
            let span = Span::merge(expr.span, right.span);
            self.fold_binary()?;
            expr = Spanned::new(
                ExprKind::Binary {
                    left: Box::new(expr),
                    op,
                    right: Box::new(right),
                },
                span,
            );
        }

        Ok(expr)
    }

    fn parse_shift(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_term()?;

        loop {
            let op = match self.peek_kind() {
                TokenKind::Shl => {
                    self.advance();
                    Some(BinOpKind::Shl)
                }
                TokenKind::Shr => {
                    self.advance();
                    Some(BinOpKind::Shr)
                }
                _ => None,
            };

            let Some(op) = op else { break };

            let right = self.parse_term()?;
            let span = Span::merge(expr.span, right.span);
            self.fold_binary()?;
            expr = Spanned::new(
                ExprKind::Binary {
                    left: Box::new(expr),
                    op,
                    right: Box::new(right),
                },
                span,
            );
        }

        Ok(expr)
    }

    fn parse_factor(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_power()?;

        loop {
            let op = match self.peek_kind() {
                TokenKind::Star => {
                    self.advance();
                    Some(BinOpKind::Mul)
                }
                TokenKind::Slash => {
                    self.advance();
                    Some(BinOpKind::Div)
                }
                TokenKind::Percent => {
                    self.advance();
                    Some(BinOpKind::Mod)
                }
                _ => None,
            };

            let Some(op) = op else { break };

            let right = self.parse_power()?;
            let span = Span::merge(expr.span, right.span);
            self.fold_binary()?;
            expr = Spanned::new(
                ExprKind::Binary {
                    left: Box::new(expr),
                    op,
                    right: Box::new(right),
                },
                span,
            );
        }

        Ok(expr)
    }

    fn parse_power(&mut self) -> Result<Expr, String> {
        let base = self.parse_unary()?;
        if self.at(TokenKind::StarStar) {
            self.advance();
            // Right-associative: recurse into parse_power.
            let exp = self.parse_power()?;
            let span = Span::merge(base.span, exp.span);
            return Ok(Spanned::new(
                ExprKind::Binary {
                    left: Box::new(base),
                    op: BinOpKind::Pow,
                    right: Box::new(exp),
                },
                span,
            ));
        }
        Ok(base)
    }

    /// `qo f(args)` starts a qoroutine (D-019). Lowered here, like D-017 tail
    /// values, to `__qo_spawn(|| f(args))`; the prelude's generic
    /// `__qo_spawn[T](f: fn() T) Qoroutine[T]` infers `T` from the call.
    /// The synthetic nodes get distinct spans because analysis annotations
    /// are keyed by span: the callee is the `qo` keyword, the closure starts
    /// one byte later, and the whole call covers `qo` through the operand.
    /// `qo || body` (decision row 12) spawns the closure itself: it runs
    /// once, so it is a once-closure moving its owned captures.
    fn parse_qo(&mut self) -> Result<Expr, String> {
        let keyword = to_ast_span(self.advance().span);
        let operand = self.parse_unary()?;
        let end = operand.span;
        let mut hoisted: Vec<(String, Expr)> = Vec::new();
        let mut operand = operand;
        if let ExprKind::Call { args, named_args, .. } = &mut operand.node
            && args.iter().chain(named_args.iter().map(|(_, value)| value)).any(Self::qo_argument_is_computed)
        {
            // Once one argument is computed, every other one is bound too, so
            // they are all evaluated in order (`qo f(s, s.len())` moves `s`
            // first, as an ordinary call does).
            for arg in args.iter_mut().chain(named_args.iter_mut().map(|(_, value)| value)) {
                Self::hoist_qo_argument(arg, &mut hoisted);
            }
        }
        let closure = match operand.node {
            ExprKind::Call { .. } => {
                let closure_span = Span::new(keyword.line, keyword.col + 1, keyword.start + 1, end.end);
                Spanned::new(
                    ExprKind::Closure {
                        params: Vec::new(),
                        body: Box::new(operand),
                        once: true,
                    },
                    closure_span,
                )
            }
            ExprKind::Closure { params, body, .. } if params.is_empty() => {
                Spanned::new(ExprKind::Closure { params, body, once: true }, end)
            }
            ExprKind::Closure { .. } => {
                return Err(self.err_here_with_code(
                    "E01",
                    "a `qo` closure takes no parameters: `qo || work(n)`".to_string(),
                ));
            }
            _ => {
                return Err(self.err_here_with_code(
                    "E01",
                    "`qo` must be followed by a function call or a closure, e.g. `qo work(n)` or `qo || work(n)`".to_string(),
                ));
            }
        };
        let mut spawn = Spanned::new(
            ExprKind::Call {
                callee: Box::new(Spanned::new(
                    ExprKind::Ident("__qo_spawn".to_string()),
                    keyword,
                )),
                type_args: Vec::new(),
                args: vec![closure],
                named_args: Vec::new(),
            },
            Span::merge(keyword, end),
        );
        // D-019: the arguments are evaluated in the spawning context, left
        // to right: `qo f(j.s, j.id + 1)` is `match j.s { a0: match j.id + 1
        // { a1: qo f(a0, a1) } }`, so `j.s` is an ordinary field move (plan
        // C20h). Each `match` gets its own span below the `qo` call's.
        for (index, (name, value)) in hoisted.into_iter().enumerate().rev() {
            let span = Span::new(keyword.line, keyword.col, keyword.start, end.end.saturating_sub(1 + index));
            let pattern = Spanned::new(PatternKind::Bind(name), value.span);
            spawn = Spanned::new(
                ExprKind::Match {
                    scrutinee: Box::new(value),
                    arms: vec![MatchArm { pattern, guard: None, expr: spawn, span }],
                },
                span,
            );
        }
        Ok(spawn)
    }

    fn ungrouped(expr: &Expr) -> &ExprKind {
        let mut inner = &expr.node;
        while let ExprKind::Group(group) = inner {
            inner = &group.node;
        }
        inner
    }

    /// A `qo` call argument other than a variable, a closure literal (both
    /// are taken when the qoroutine is spawned, with no effects of their own
    /// to order), a constant or a forwarded variadic (`...values` stays a
    /// variadic call's tail).
    fn qo_argument_is_computed(arg: &Expr) -> bool {
        !Self::qo_argument_is_constant(arg) && !matches!(Self::ungrouped(arg), ExprKind::Ident(_) | ExprKind::Closure { .. })
    }

    /// A literal, a numeric literal expression (`3 + 4`, `-1`: it takes its
    /// parameter's type, like an ordinary call's argument, and has no
    /// effects to order) or a forwarded variadic: left in place.
    fn qo_argument_is_constant(arg: &Expr) -> bool {
        matches!(Self::ungrouped(arg), ExprKind::Literal(_) | ExprKind::Spread(_))
            || crate::evaluation::integer_literal_value(arg).is_some()
            || crate::evaluation::is_float_literal_expression(arg)
    }

    /// Replace a `qo` call argument with a hidden variable bound before the
    /// spawn (`parse_qo`); constants and forwarded variadics stay. The
    /// reference keeps a zero-width span at the argument's end, distinct
    /// from every source expression's; the type checker reports the
    /// argument's own errors on the bound expression (`check_qo_argument`).
    fn hoist_qo_argument(arg: &mut Expr, hoisted: &mut Vec<(String, Expr)>) {
        if Self::qo_argument_is_constant(arg) {
            return;
        }
        let name = format!("{}{}", crate::parser::ast::QO_ARGUMENT_PREFIX, hoisted.len());
        let at = arg.span;
        let reference = Spanned::new(ExprKind::Ident(name.clone()), Span::new(at.line, at.col, at.end, at.end));
        let value = std::mem::replace(arg, reference);
        hoisted.push((name, value));
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        if self.at(TokenKind::Qo) {
            return self.parse_qo();
        }

        if self.at(TokenKind::Bang) {
            let t = self.advance().span;
            let expr = self.parse_unary()?;
            let span = Span::merge(to_ast_span(t), expr.span);
            return Ok(Spanned::new(
                ExprKind::Unary {
                    op: UnaryOpKind::Not,
                    expr: Box::new(expr),
                },
                span,
            ));
        }

        if self.at(TokenKind::Minus) {
            let t = self.advance().span;
            let expr = self.parse_unary()?;
            let span = Span::merge(to_ast_span(t), expr.span);
            return Ok(Spanned::new(
                ExprKind::Unary {
                    op: UnaryOpKind::Neg,
                    expr: Box::new(expr),
                },
                span,
            ));
        }

        if self.at(TokenKind::PlusPlus) {
            let t = self.advance().span;
            let expr = self.parse_unary()?;
            let span = Span::merge(to_ast_span(t), expr.span);
            return Ok(Spanned::new(
                ExprKind::IncDec {
                    expr: Box::new(expr),
                    op: IncDecOp::Inc,
                    prefix: true,
                },
                span,
            ));
        }

        if self.at(TokenKind::MinusMinus) {
            let t = self.advance().span;
            let expr = self.parse_unary()?;
            let span = Span::merge(to_ast_span(t), expr.span);
            return Ok(Spanned::new(
                ExprKind::IncDec {
                    expr: Box::new(expr),
                    op: IncDecOp::Dec,
                    prefix: true,
                },
                span,
            ));
        }

        if self.at(TokenKind::Star) {
            let t = self.advance().span;
            let expr = self.parse_unary()?;
            let span = Span::merge(to_ast_span(t), expr.span);
            return Ok(Spanned::new(
                ExprKind::Unary {
                    op: UnaryOpKind::Deref,
                    expr: Box::new(expr),
                },
                span,
            ));
        }

        // In prefix position `**` is two dereferences (`**rr` of `&&T`);
        // the power operator is binary only.
        if self.at(TokenKind::StarStar) {
            let t = to_ast_span(self.advance().span);
            let expr = self.parse_unary()?;
            let inner_span = Span::merge(Span::new(t.line, t.col + 1, t.start + 1, t.end), expr.span);
            let inner = Spanned::new(
                ExprKind::Unary {
                    op: UnaryOpKind::Deref,
                    expr: Box::new(expr),
                },
                inner_span,
            );
            let span = Span::merge(t, inner.span);
            return Ok(Spanned::new(
                ExprKind::Unary {
                    op: UnaryOpKind::Deref,
                    expr: Box::new(inner),
                },
                span,
            ));
        }

        if self.at(TokenKind::Ampersand) {
            let t = self.advance().span;
            let expr = self.parse_unary()?;
            // `!` is not otherwise a postfix expression operator, so
            // `&value!` unambiguously denotes an exclusive borrow.
            let (op, end) = if self.at(TokenKind::Bang) {
                (UnaryOpKind::RefMut, to_ast_span(self.advance().span))
            } else {
                (UnaryOpKind::Ref, expr.span)
            };
            let span = Span::merge(to_ast_span(t), end);
            return Ok(Spanned::new(
                ExprKind::Unary {
                    op,
                    expr: Box::new(expr),
                },
                span,
            ));
        }

        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_primary()?;

        loop {
            let call_checkpoint = self.checkpoint();
            let type_args = self.try_parse_type_args_for_call();

            if self.at(TokenKind::LParen) {
                let (args, named_args) = self.parse_call_args()?;
                // A call without arguments ends at its `)`: sharing the
                // callee's span (`f()` and `f`) made their type annotations
                // collide (`make()()` read the callee as the result type).
                let end = named_args
                    .last()
                    .map(|(_, e)| e.span)
                    .or_else(|| args.last().map(|a| a.span))
                    .unwrap_or_else(|| {
                        self.tokens
                            .get(self.pos.wrapping_sub(1))
                            .map_or(expr.span, |close| crate::parser::common::to_ast_span(close.span))
                    });
                let span = Span::merge(expr.span, end);
                expr = Spanned::new(
                    ExprKind::Call {
                        callee: Box::new(expr),
                        type_args,
                        args,
                        named_args,
                    },
                    span,
                );
                continue;
            }

            if !type_args.is_empty() {
                self.restore(call_checkpoint);
            }

            // Subscript: expr[i], expr[i, j, ...], or Python-style
            // rune slicing: expr[start:end:step]. Missing slice bounds use a
            // private sentinel interpreted by the string implementation.
            if self.at(TokenKind::LBracket) {
                let lbracket = self.advance().span;
                let first = if self.at(TokenKind::Colon) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                if self.at(TokenKind::Colon) {
                    let first_colon = to_ast_span(self.advance().span);
                    let end = if self.at(TokenKind::Colon) || self.at(TokenKind::RBracket) {
                        None
                    } else {
                        Some(self.parse_expr()?)
                    };
                    let (second_colon, step) = if self.at(TokenKind::Colon) {
                        let colon = to_ast_span(self.advance().span);
                        let step = if self.at(TokenKind::RBracket) {
                            None
                        } else {
                            Some(self.parse_expr()?)
                        };
                        (Some(colon), step)
                    } else {
                        (None, None)
                    };
                    let rbracket = to_ast_span(self.expect(TokenKind::RBracket)?.span);
                    let arg_span = to_ast_span(lbracket);
                    let default_bound =
                        || Spanned::new(ExprKind::Literal(Literal::Int(0)), arg_span);
                    let default_step =
                        || Spanned::new(ExprKind::Literal(Literal::Int(1)), arg_span);
                    let start_omitted = first.is_none();
                    let end_omitted = end.is_none();
                    // Slice bounds may be any integer (`text[i:len]` with usize).
                    // Include the following `:` or `]` so the synthetic cast's
                    // `(start, end)` annotation key never collides with `bound`.
                    let as_isize = |bound: Expr, after: Span| {
                        let span = bound.span;
                        let cast_span = Span::new(span.line, span.col, span.start, after.end);
                        Spanned::new(
                            ExprKind::Cast {
                                expr: Box::new(bound),
                                ty: Spanned::new(TypeKind::Isize, span),
                            },
                            cast_span,
                        )
                    };
                    let after_end = second_colon.unwrap_or(rbracket);
                    let first = first.map(|bound| as_isize(bound, first_colon));
                    let end = end.map(|bound| as_isize(bound, after_end));
                    let step = step.map(|bound| as_isize(bound, rbracket));
                    let span = Span::merge(expr.span, rbracket);
                    // D-034: without a step the slice is a zero-copy `str`
                    // view of the same bytes; with one it builds a `String`.
                    if step.is_none() {
                        expr = Spanned::new(
                            ExprKind::MethodCall {
                                object: Box::new(accessed(expr)),
                                method: "__view".to_string(),
                                type_args: Vec::new(),
                                args: vec![
                                    first.unwrap_or_else(default_bound),
                                    end.unwrap_or_else(default_bound),
                                    Spanned::new(ExprKind::Literal(Literal::Bool(start_omitted)), arg_span),
                                    Spanned::new(ExprKind::Literal(Literal::Bool(end_omitted)), arg_span),
                                ],
                                named_args: Vec::new(),
                            },
                            span,
                        );
                        continue;
                    }
                    expr = Spanned::new(
                        ExprKind::MethodCall {
                            object: Box::new(accessed(expr)),
                            method: "__slice".to_string(),
                            type_args: Vec::new(),
                            args: vec![
                                first.unwrap_or_else(default_bound),
                                end.unwrap_or_else(default_bound),
                                step.unwrap_or_else(default_step),
                                Spanned::new(
                                    ExprKind::Literal(Literal::Bool(start_omitted)),
                                    arg_span,
                                ),
                                Spanned::new(
                                    ExprKind::Literal(Literal::Bool(end_omitted)),
                                    arg_span,
                                ),
                            ],
                            named_args: Vec::new(),
                        },
                        span,
                    );
                    continue;
                }

                let first = first.expect("non-slice subscript has a first index");
                let mut indices = vec![first];
                while self.at(TokenKind::Comma) {
                    self.advance();
                    indices.push(self.parse_expr()?);
                }
                let rbracket = self.expect(TokenKind::RBracket)?.span;
                let span = Span::merge(expr.span, to_ast_span(rbracket));
                expr = Spanned::new(
                    ExprKind::Index {
                        object: Box::new(accessed(expr)),
                        indices,
                    },
                    span,
                );
                continue;
            }

            if self.at(TokenKind::Dot) {
                self.advance();
                let name_tok = self.expect_ident_token()?;
                let name = match &name_tok.kind {
                    TokenKind::Ident(s) => s.clone(),
                    _ => unreachable!(),
                };

                let method_checkpoint = self.checkpoint();
                let method_type_args = self.try_parse_type_args_for_call();

                if self.at(TokenKind::LParen) {
                    let (args, named_args) = self.parse_call_args()?;
                    let end = named_args
                        .last()
                        .map(|(_, e)| e.span)
                        .or_else(|| args.last().map(|a| a.span))
                        .unwrap_or(to_ast_span(name_tok.span));
                    let span = Span::merge(expr.span, end);
                    expr = Spanned::new(
                        ExprKind::MethodCall {
                            object: Box::new(accessed(expr)),
                            method: name,
                            type_args: method_type_args,
                            args,
                            named_args,
                        },
                        span,
                    );
                } else {
                    if !method_type_args.is_empty() {
                        self.restore(method_checkpoint);
                    }

                    // `module.Type { field: value }`: a struct literal of a
                    // type reached through its module (plan item 53).
                    if let ExprKind::Ident(module) = &expr.node
                        && name.starts_with(|c: char| c.is_ascii_uppercase())
                        && self.at(TokenKind::LBrace)
                        && !self.in_scrutinee
                        && ((matches!(self.peek_n(1).kind, TokenKind::RBrace) && !self.in_condition)
                            || (matches!(self.peek_n(1).kind, TokenKind::Ident(_))
                                && matches!(self.peek_n(2).kind, TokenKind::Colon)))
                    {
                        let qualified = format!("{module}.{name}");
                        self.advance(); // consume {
                        let mut fields = Vec::new();
                        while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
                            let fname = self.parse_ident()?;
                            self.expect(TokenKind::Colon)?;
                            let val = self.parse_expr()?;
                            fields.push((fname, val));
                            if self.at(TokenKind::Comma) {
                                self.advance();
                            } else {
                                break;
                            }
                        }
                        let end = self.expect(TokenKind::RBrace)?.span;
                        let span = Span::merge(expr.span, to_ast_span(end));
                        expr = Spanned::new(ExprKind::StructInit { name: qualified, fields }, span);
                        continue;
                    }

                    let span = Span::merge(expr.span, to_ast_span(name_tok.span));
                    expr = Spanned::new(
                        ExprKind::Field {
                            object: Box::new(accessed(expr)),
                            name,
                        },
                        span,
                    );
                }

                continue;
            }

            if self.at(TokenKind::PlusPlus) {
                let t = self.advance().span;
                let span = Span::merge(expr.span, to_ast_span(t));
                expr = Spanned::new(
                    ExprKind::IncDec {
                        expr: Box::new(expr),
                        op: IncDecOp::Inc,
                        prefix: false,
                    },
                    span,
                );
                continue;
            }

            if self.at(TokenKind::MinusMinus) {
                let t = self.advance().span;
                let span = Span::merge(expr.span, to_ast_span(t));
                expr = Spanned::new(
                    ExprKind::IncDec {
                        expr: Box::new(expr),
                        op: IncDecOp::Dec,
                        prefix: false,
                    },
                    span,
                );
                continue;
            }

            if self.at(TokenKind::Question) {
                let t = self.advance().span;
                let span = Span::merge(expr.span, to_ast_span(t));
                expr = Spanned::new(
                    ExprKind::Try {
                        expr: Box::new(expr),
                    },
                    span,
                );
                continue;
            }

            if self.at(TokenKind::As) {
                self.advance();
                let ty = self.parse_type()?;
                let span = Span::merge(expr.span, ty.span);
                expr = Spanned::new(
                    ExprKind::Cast {
                        expr: Box::new(expr),
                        ty,
                    },
                    span,
                );
                continue;
            }

            break;
        }

        Ok(expr)
    }

    fn parse_call_args(&mut self) -> Result<(Vec<Expr>, Vec<(String, Expr)>), String> {
        let outer = std::mem::replace(&mut self.in_condition, false);
        let scrutinee = std::mem::replace(&mut self.in_scrutinee, false);
        let args = self.parse_call_args_inner();
        self.in_condition = outer;
        self.in_scrutinee = scrutinee;
        args
    }

    fn parse_call_args_inner(&mut self) -> Result<(Vec<Expr>, Vec<(String, Expr)>), String> {
        self.expect(TokenKind::LParen)?;
        let mut args = Vec::new();
        let mut named_args: Vec<(String, Expr)> = Vec::new();

        if !self.at(TokenKind::RParen) {
            loop {
                // Detect named arg: bare ident followed by `=` (not `==`)
                let is_named = matches!(self.peek_kind(), TokenKind::Ident(_))
                    && self.peek_n(1).kind == TokenKind::Eq;
                if is_named {
                    let name = self.parse_ident()?;
                    self.expect(TokenKind::Eq)?;
                    let val = self.parse_expr()?;
                    named_args.push((name, val));
                } else {
                    if !named_args.is_empty() {
                        return Err(
                            self.err_here("positional argument after named argument".to_string())
                        );
                    }
                    if self.at(TokenKind::DotDotDot) {
                        let start = to_ast_span(self.advance().span);
                        let forwarded = self.parse_expr()?;
                        let span = Span::merge(start, forwarded.span);
                        args.push(Spanned::new(ExprKind::Spread(Box::new(forwarded)), span));
                        if !self.at(TokenKind::RParen) {
                            return Err(self.err_here(
                                "a forwarded variadic `...values` must be the last argument".to_string(),
                            ));
                        }
                        break;
                    }
                    args.push(self.parse_expr()?);
                }

                if self.at(TokenKind::Comma) {
                    self.advance();
                    continue;
                }
                break;
            }
        }

        self.expect(TokenKind::RParen)?;
        Ok((args, named_args))
    }

    /// Parse a value-producing `if` (D-017) after its `if` keyword. It is the
    /// two-arm match `match cond { true => then, _ => else }`, so it keeps `if`
    /// truthiness and shares match typing, ownership and lowering.
    fn parse_if_expr(&mut self, if_span: crate::lexer::token::Span) -> Result<Expr, String> {
        let condition = self.parse_condition()?;
        let (then_expr, then_span) = self.parse_if_expr_branch()?;
        if !self.at(TokenKind::Else) {
            return Err(self.err_here_with_code(
                "E02",
                format!(
                    "an `if` expression requires an `else` branch, found {}",
                    self.peek_kind()
                ),
            ));
        }
        let else_token = self.advance().span;
        let else_expr = if self.at(TokenKind::If) {
            let nested = self.advance().span;
            self.parse_if_expr(nested)?
        } else {
            self.parse_if_expr_branch()?.0
        };
        let else_span = Span::merge(to_ast_span(else_token), else_expr.span);
        let span = Span::merge(to_ast_span(if_span), else_expr.span);
        let arms = vec![
            MatchArm {
                pattern: Spanned::new(PatternKind::Literal(LiteralValue::Bool(true)), then_span),
                guard: None,
                span: then_span,
                expr: then_expr,
            },
            MatchArm {
                pattern: Spanned::new(PatternKind::Wildcard, else_span),
                guard: None,
                span: else_span,
                expr: else_expr,
            },
        ];
        Ok(Spanned::new(
            ExprKind::Match {
                scrutinee: Box::new(condition),
                arms,
            },
            span,
        ))
    }

    /// `{ expr }`: an `if` expression branch holds exactly one expression.
    fn parse_if_expr_branch(&mut self) -> Result<(Expr, Span), String> {
        let lbrace = self.expect(TokenKind::LBrace)?.span;
        if matches!(
            self.peek_kind(),
            TokenKind::Var
                | TokenKind::Const
                | TokenKind::Return
                | TokenKind::For
                | TokenKind::Break
                | TokenKind::Continue
                | TokenKind::RBrace
        ) {
            return Err(self.err_here_with_code(
                "E02",
                format!(
                    "an `if` expression branch must contain exactly one expression, found {}; use an `if` statement or a helper function",
                    self.peek_kind()
                ),
            ));
        }
        let expr = self.parse_expr()?;
        if !self.at(TokenKind::RBrace) {
            return Err(self.err_here_with_code(
                "E02",
                format!(
                    "an `if` expression branch must contain exactly one expression without `;`, found {}",
                    self.peek_kind()
                ),
            ));
        }
        let rbrace = self.advance().span;
        Ok((expr, to_ast_span(merge_token_spans(lbrace, rbrace))))
    }

    fn parse_match_expr(&mut self, match_span: crate::lexer::token::Span) -> Result<Expr, String> {
        let outer = std::mem::replace(&mut self.in_scrutinee, true);
        let scrutinee = self.parse_condition();
        self.in_scrutinee = outer;
        let scrutinee = scrutinee?;
        self.expect(TokenKind::LBrace)?;

        let mut arms = Vec::new();

        while !self.at(TokenKind::RBrace) {
            if self.at(TokenKind::Eof) {
                return Err(self.err_here_with_code(
                    "E04",
                    "unexpected EOF while parsing match expression".to_string(),
                ));
            }

            let pattern = self.parse_pattern()?;
            // Optional guard clause: `pattern if guard_expr: expr`
            let guard = if self.at(TokenKind::If) {
                self.advance();
                Some(self.parse_expr()?)
            } else {
                None
            };
            self.expect(TokenKind::Colon)?;
            if self.at(TokenKind::LBrace) {
                return Err(self.err_here_with_code(
                    "E02",
                    "a match arm takes a single expression, not a `{ ... }` block; \
                     write `Pattern: expression,` (for several statements call a \
                     function or use `if`/`else`)"
                        .to_string(),
                ));
            }
            let arm_expr = self.parse_expr()?;

            // A guarded arm extends through its result expression, not merely
            // its guard. Semantic diagnostics use this span for the complete
            // `pattern [if guard]: expression` construct.
            let arm_span = Span::merge(pattern.span, arm_expr.span);
            arms.push(MatchArm {
                pattern,
                guard,
                expr: arm_expr,
                span: arm_span,
            });

            if self.at(TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }

        let rbrace = self.expect(TokenKind::RBrace)?.span;
        let span = Span::merge(to_ast_span(match_span), to_ast_span(rbrace));

        Ok(Spanned::new(
            ExprKind::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            span,
        ))
    }

    fn parse_pattern(&mut self) -> Result<Pattern, String> {
        let tok = self.peek().clone();
        let tok_span = tok.span;

        // Integer literal
        if let TokenKind::Int(n) = tok.kind {
            self.advance();
            return Ok(Spanned::new(
                PatternKind::Literal(LiteralValue::Int(n.into())),
                to_ast_span(tok_span),
            ));
        }

        // Float literal
        if let TokenKind::Float(f) = tok.kind {
            self.advance();
            return Ok(Spanned::new(
                PatternKind::Literal(LiteralValue::Float(f)),
                to_ast_span(tok_span),
            ));
        }

        // String literal
        if let TokenKind::StringLit(ref s) = tok.kind.clone() {
            self.advance();
            return Ok(Spanned::new(
                PatternKind::Literal(LiteralValue::Str(s.clone())),
                to_ast_span(tok_span),
            ));
        }

        // Boolean literals
        if matches!(tok.kind, TokenKind::True) {
            self.advance();
            return Ok(Spanned::new(
                PatternKind::Literal(LiteralValue::Bool(true)),
                to_ast_span(tok_span),
            ));
        }
        if matches!(tok.kind, TokenKind::False) {
            self.advance();
            return Ok(Spanned::new(
                PatternKind::Literal(LiteralValue::Bool(false)),
                to_ast_span(tok_span),
            ));
        }

        // Identifier-based patterns
        let first_tok = self.expect_ident_token()?;
        let first = match &first_tok.kind {
            TokenKind::Ident(s) => s.clone(),
            _ => unreachable!(),
        };

        // Wildcard
        if first == "_" {
            return Ok(Spanned::new(
                PatternKind::Wildcard,
                to_ast_span(first_tok.span),
            ));
        }

        // `ref name` (D-047): `ref` is a contextual word, a binding name
        // everywhere else.
        if first == "ref"
            && let TokenKind::Ident(name) = self.peek().kind.clone()
        {
            let name_tok = self.expect_ident_token()?;
            return Ok(Spanned::new(
                PatternKind::RefBind(name),
                to_ast_span(merge_token_spans(first_tok.span, name_tok.span)),
            ));
        }

        let mut enum_name = None;
        let mut variant = first.clone();
        let mut end = first_tok.span;

        // Qualified variant: Foo.Bar
        if self.at(TokenKind::Dot) {
            self.advance();
            let variant_tok = self.expect_ident_token()?;
            enum_name = Some(variant);
            variant = match &variant_tok.kind {
                TokenKind::Ident(s) => s.clone(),
                _ => unreachable!(),
            };
            end = variant_tok.span;
        }

        // Struct destructuring: Name { field, field: pattern, .. }
        if enum_name.is_none() && self.at(TokenKind::LBrace) {
            self.advance();
            let mut fields = Vec::new();
            let mut rest = false;
            while !self.at(TokenKind::RBrace) {
                if self.at(TokenKind::DotDot) {
                    self.advance();
                    rest = true;
                    break;
                }
                let (mut field, mut field_span) = self.parse_ident_with_span()?;
                // `P { ref a }`: the shorthand binds field `a` by reference.
                let by_reference = field == "ref" && matches!(self.peek().kind, TokenKind::Ident(_));
                if by_reference {
                    let (name, name_span) = self.parse_ident_with_span()?;
                    field = name;
                    field_span.end = name_span.end;
                }
                let pattern = if !by_reference && self.at(TokenKind::Colon) {
                    self.advance();
                    self.parse_pattern()?
                } else if by_reference {
                    Spanned::new(PatternKind::RefBind(field.clone()), field_span)
                } else {
                    Spanned::new(PatternKind::Bind(field.clone()), field_span)
                };
                fields.push((field, pattern));
                if self.at(TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            let close = self.expect(TokenKind::RBrace)?.span;
            return Ok(Spanned::new(
                PatternKind::Struct {
                    name: variant,
                    fields,
                    rest,
                },
                to_ast_span(merge_token_spans(first_tok.span, close)),
            ));
        }

        // Sub-patterns in parens: Variant(pat1, pat2, ...)
        if self.at(TokenKind::LParen) {
            self.advance();
            let mut sub_patterns = Vec::new();
            if !self.at(TokenKind::RParen) {
                loop {
                    sub_patterns.push(self.parse_pattern()?);
                    if self.at(TokenKind::Comma) {
                        self.advance();
                    } else {
                        break;
                    }
                }
            }
            end = self.expect(TokenKind::RParen)?.span;
            return Ok(Spanned::new(
                PatternKind::Variant {
                    enum_name,
                    variant,
                    sub_patterns,
                },
                to_ast_span(merge_token_spans(first_tok.span, end)),
            ));
        }

        // No parens: uppercase first char → zero-arg Variant; lowercase → Bind
        // Qualified names (enum_name set) are always Variant.
        if enum_name.is_some()
            || variant
                .chars()
                .next()
                .map(|c| c.is_uppercase())
                .unwrap_or(false)
        {
            Ok(Spanned::new(
                PatternKind::Variant {
                    enum_name,
                    variant,
                    sub_patterns: vec![],
                },
                to_ast_span(merge_token_spans(first_tok.span, end)),
            ))
        } else {
            Ok(Spanned::new(
                PatternKind::Bind(variant),
                to_ast_span(first_tok.span),
            ))
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        let tok = self.advance();

        match tok.kind {
            TokenKind::Int(n) => Ok(Spanned::new(
                ExprKind::Literal(Literal::Int(n)),
                to_ast_span(tok.span),
            )),
            TokenKind::Float(f) => Ok(Spanned::new(
                ExprKind::Literal(Literal::Float(f)),
                to_ast_span(tok.span),
            )),
            TokenKind::StringLit(s) => Ok(Spanned::new(
                ExprKind::Literal(Literal::String(s)),
                to_ast_span(tok.span),
            )),
            TokenKind::ByteStringLit(bytes) => Ok(Spanned::new(
                ExprKind::Literal(Literal::Bytes(bytes)),
                to_ast_span(tok.span),
            )),
            TokenKind::True => Ok(Spanned::new(
                ExprKind::Literal(Literal::Bool(true)),
                to_ast_span(tok.span),
            )),
            TokenKind::False => Ok(Spanned::new(
                ExprKind::Literal(Literal::Bool(false)),
                to_ast_span(tok.span),
            )),
            TokenKind::Ident(name) => {
                let ident_span = to_ast_span(tok.span);
                // Detect struct literal: Name { field: expr, ... }
                if self.at(TokenKind::LBrace) {
                    // Disambiguate: { } or { ident : ... } is a struct literal
                    let is_struct_init = {
                        let p0 = self.peek_n(1); // token after {
                        !self.in_scrutinee
                            && ((matches!(p0.kind, TokenKind::RBrace) && !self.in_condition)
                                || (matches!(p0.kind, TokenKind::Ident(_))
                                    && matches!(self.peek_n(2).kind, TokenKind::Colon)))
                    };
                    if is_struct_init {
                        self.advance(); // consume {
                        let mut fields = Vec::new();
                        while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
                            let fname = self.parse_ident()?;
                            self.expect(TokenKind::Colon)?;
                            let val = self.parse_expr()?;
                            fields.push((fname, val));
                            if self.at(TokenKind::Comma) {
                                self.advance();
                            } else {
                                break;
                            }
                        }
                        let end = self.expect(TokenKind::RBrace)?.span;
                        let span = Span::merge(ident_span, to_ast_span(end));
                        return Ok(Spanned::new(ExprKind::StructInit { name, fields }, span));
                    }
                }
                Ok(Spanned::new(ExprKind::Ident(name), ident_span))
            }
            TokenKind::LParen => {
                let outer = std::mem::replace(&mut self.in_condition, false);
                let scrutinee = std::mem::replace(&mut self.in_scrutinee, false);
                let expr = self.parse_expr();
                self.in_condition = outer;
                self.in_scrutinee = scrutinee;
                let expr = expr?;
                let r = self.expect(TokenKind::RParen)?.span;
                let span = Span::merge(to_ast_span(tok.span), to_ast_span(r));
                Ok(Spanned::new(ExprKind::Group(Box::new(expr)), span))
            }
            TokenKind::Match => self.parse_match_expr(tok.span),
            TokenKind::If => self.parse_if_expr(tok.span),
            TokenKind::LBracket => {
                let mut elems = Vec::new();
                if !self.at(TokenKind::RBracket) {
                    loop {
                        elems.push(self.parse_expr()?);
                        if self.at(TokenKind::Comma) {
                            self.advance();
                            if self.at(TokenKind::RBracket) {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
                let rbracket = self.expect(TokenKind::RBracket)?.span;
                let span = Span::merge(to_ast_span(tok.span), to_ast_span(rbracket));
                Ok(Spanned::new(ExprKind::ArrayLit(elems), span))
            }
            TokenKind::Pipe => {
                // Closure: |params| expr
                let start = tok.span;
                let mut params = Vec::new();
                while !self.at(TokenKind::Pipe) && !self.at(TokenKind::Eof) {
                    let name = self.parse_ident()?;
                    params.push(name);
                    if self.at(TokenKind::Comma) {
                        self.advance();
                        continue;
                    }
                    break;
                }
                let _pipe2 = self.expect(TokenKind::Pipe)?.span;
                let body = self.parse_expr()?;
                let span = Span::merge(to_ast_span(start), body.span);
                Ok(Spanned::new(
                    ExprKind::Closure {
                        params,
                        body: Box::new(body),
                        once: false,
                    },
                    span,
                ))
            }
            TokenKind::Error(msg) => {
                Err(self.err_tok_with_code(tok.span, "E00", format!("lexer error: {}", msg)))
            }
            other => Err(self.err_tok(
                tok.span,
                format!("unexpected token in expression: {}", other),
            )),
        }
    }

    // ===== types =====

    pub fn parse_type(&mut self) -> Result<Type, String> {
        let tok = self.advance();
        let start = tok.span;
        let kind = match tok.kind {
            TokenKind::Uint8 => TypeKind::Uint8,
            TokenKind::Uint16 => TypeKind::Uint16,
            TokenKind::Uint32 => TypeKind::Uint32,
            TokenKind::Uint64 => TypeKind::Uint64,
            TokenKind::Isize => TypeKind::Isize,
            TokenKind::Usize => TypeKind::Usize,
            TokenKind::Int8 => TypeKind::Int8,
            TokenKind::Int16 => TypeKind::Int16,
            TokenKind::Int32 => TypeKind::Int32,
            TokenKind::Int64 => TypeKind::Int64,
            TokenKind::Float16 => TypeKind::Float16,
            TokenKind::Float32 => TypeKind::Float32,
            TokenKind::Float64 => TypeKind::Float64,
            TokenKind::Bool => TypeKind::Bool,
            TokenKind::Str => TypeKind::Str,
            TokenKind::Bytes => TypeKind::Bytes,
            TokenKind::Void => TypeKind::Void,
            TokenKind::Ident(name) if name == "dyn" => {
                // `dyn TraitName` — fat pointer for dynamic dispatch.
                let trait_tok = self.advance();
                let trait_name = match trait_tok.kind {
                    TokenKind::Ident(n) => n,
                    other => {
                        return Err(self.err_tok_with_code(
                            trait_tok.span,
                            "E05",
                            format!("expected trait name after `dyn`, found {}", other),
                        ));
                    }
                };
                TypeKind::Dyn { trait_name }
            }
            TokenKind::Ident(mut name) => {
                while self.at(TokenKind::Dot) {
                    self.advance();
                    let next = self.parse_ident()?;
                    name = format!("{}.{}", name, next);
                }
                let type_args = self.parse_optional_type_args()?;
                TypeKind::Named { name, type_args }
            }
            TokenKind::LBracket => {
                let elem_ty = self.parse_type()?;
                if self.at(TokenKind::Semicolon) {
                    self.advance();
                    let len_tok = self.advance();
                    if matches!(len_tok.kind, TokenKind::DotDot) {
                        let end = self.expect(TokenKind::RBracket)?.span;
                        return Ok(Spanned::new(
                            TypeKind::FlexibleArray {
                                elem_ty: Box::new(elem_ty),
                            },
                            to_ast_span(merge_token_spans(start, end)),
                        ));
                    }
                    let literal = match len_tok.kind {
                        TokenKind::Int(n) if self.at(TokenKind::RBracket) => Some(n),
                        _ => None,
                    };
                    let len = match literal {
                        Some(n) => n,
                        None => {
                            // D-033: a constant expression. It becomes a hidden
                            // module constant, evaluated before declarations
                            // (`semantic::resolve_array_lengths`).
                            self.pos -= 1;
                            let value = self.parse_expr()?;
                            let usize_ty = Spanned::new(TypeKind::Usize, value.span);
                            let id = next_array_length_id();
                            self.array_length_items.push(Spanned::new(
                                ItemKind::Const {
                                    name: array_length_const_name(id),
                                    ty: usize_ty,
                                    value: value.clone(),
                                    attributes: Vec::new(),
                                    public: false,
                                },
                                value.span,
                            ));
                            u64::MAX - id
                        }
                    };
                    let end = self.expect(TokenKind::RBracket)?.span;
                    return Ok(Spanned::new(
                        TypeKind::Array {
                            elem_ty: Box::new(elem_ty),
                            len,
                        },
                        to_ast_span(merge_token_spans(start, end)),
                    ));
                } else {
                    let end = self.expect(TokenKind::RBracket)?.span;
                    return Ok(Spanned::new(
                        TypeKind::Slice {
                            elem_ty: Box::new(elem_ty),
                        },
                        to_ast_span(merge_token_spans(start, end)),
                    ));
                }
            }
            TokenKind::Bang => TypeKind::Never,
            TokenKind::Ampersand => {
                let inner = self.parse_type()?;
                let (exclusive, end) = if self.at(TokenKind::Bang) {
                    (true, to_ast_span(self.advance().span))
                } else {
                    (false, inner.span)
                };
                let span = Span::merge(to_ast_span(start), end);
                return Ok(Spanned::new(
                    if exclusive {
                        TypeKind::MutRef {
                            inner: Box::new(inner),
                        }
                    } else {
                        TypeKind::Ref {
                            inner: Box::new(inner),
                        }
                    },
                    span,
                ));
            }
            // `*T` reads, `*T!` reads and writes (like `&T` / `&T!`).
            TokenKind::Star => {
                let inner = self.parse_type()?;
                let (exclusive, end) = if self.at(TokenKind::Bang) {
                    (true, to_ast_span(self.advance().span))
                } else {
                    (false, inner.span)
                };
                let span = Span::merge(to_ast_span(start), end);
                return Ok(Spanned::new(
                    TypeKind::RawPtr {
                        inner: Box::new(inner),
                        exclusive,
                    },
                    span,
                ));
            }
            // `**T` is lexed as a single `StarStar` token. Treat it as `*(*T)`;
            // `**T!` makes the outer pointer writable (`*(*T)!`), so a pointer
            // can be stored through it.
            TokenKind::StarStar => {
                let inner = self.parse_type()?;
                let inner_span = inner.span;
                let (exclusive, end) = if self.at(TokenKind::Bang) {
                    (true, to_ast_span(self.advance().span))
                } else {
                    (false, inner_span)
                };
                let ptr_inner = Spanned::new(
                    TypeKind::RawPtr {
                        inner: Box::new(inner),
                        exclusive: false,
                    },
                    inner_span,
                );
                let span = Span::merge(to_ast_span(start), end);
                return Ok(Spanned::new(
                    TypeKind::RawPtr {
                        inner: Box::new(ptr_inner),
                        exclusive,
                    },
                    span,
                ));
            }
            TokenKind::Fn => {
                return self.parse_fn_type(start);
            }
            other => {
                return Err(self.err_tok_with_code(
                    tok.span,
                    "E05",
                    format!("expected type, found {}", other),
                ));
            }
        };

        Ok(Spanned::new(kind, to_ast_span(tok.span)))
    }

    fn peek_is_type_start(&mut self) -> bool {
        matches!(
            self.peek_kind(),
            TokenKind::Int8
                | TokenKind::Int16
                | TokenKind::Int32
                | TokenKind::Int64
                | TokenKind::Uint8
                | TokenKind::Uint16
                | TokenKind::Uint32
                | TokenKind::Uint64
                | TokenKind::Isize
                | TokenKind::Usize
                | TokenKind::Float16
                | TokenKind::Float32
                | TokenKind::Float64
                | TokenKind::Bool
                | TokenKind::Str
                | TokenKind::Bytes
                | TokenKind::Void
                | TokenKind::Ident(_)
                | TokenKind::LBracket
                | TokenKind::Ampersand
                | TokenKind::Star
                | TokenKind::StarStar
                | TokenKind::Bang
                | TokenKind::Fn
        )
    }

    fn parse_fn_type(&mut self, start: TokenSpan) -> Result<Type, String> {
        self.expect(TokenKind::LParen)?;
        let mut params = Vec::new();
        if !self.at(TokenKind::RParen) {
            loop {
                params.push(self.parse_type()?);
                if self.at(TokenKind::Comma) {
                    self.advance();
                    continue;
                }
                break;
            }
        }
        let rparen = self.expect(TokenKind::RParen)?.span;
        let return_ty = if self.peek_is_type_start() {
            self.parse_type()?
        } else {
            Spanned::new(TypeKind::Void, to_ast_span(rparen))
        };
        let span = ast::Span::merge(to_ast_span(start), return_ty.span);
        Ok(Spanned::new(
            TypeKind::Fn {
                params,
                return_ty: Box::new(return_ty),
            },
            span,
        ))
    }

    /// The bounds read since the last call, as `@bound(param, trait)`.
    pub(crate) fn take_bound_attributes(&mut self) -> Vec<Attribute> {
        std::mem::take(&mut self.pending_bounds)
            .into_iter()
            .map(|(param, bound, span)| Attribute {
                name: "bound".to_string(),
                args: vec![
                    AttrArg::Positional(AttrVal::Str(param)),
                    AttrArg::Positional(AttrVal::Str(bound)),
                ],
                span,
            })
            .collect()
    }

    /// Trait parameters, trait-method parameters and type aliases cannot
    /// carry bounds yet; reject them instead of ignoring them.
    pub(crate) fn reject_bounds(&mut self, owner: &str) -> Result<(), String> {
        match std::mem::take(&mut self.pending_bounds).into_iter().next() {
            Some((param, bound, span)) => Err(self.render_ast_diagnostic(
                "E02",
                format!(
                    "a {owner} cannot bound `{param}` by `{bound}` yet; bound the functions or types that use it"
                ),
                span,
            )),
            None => Ok(()),
        }
    }

    pub(crate) fn parse_optional_generic_params(&mut self) -> Result<Vec<String>, String> {
        if !self.at(TokenKind::LBracket) {
            return Ok(Vec::new());
        }

        self.expect(TokenKind::LBracket)?;
        let mut params = Vec::new();

        loop {
            let (param, _) = self.parse_ident_with_span()?;
            // `K: Hash + Eq` bounds the parameter by traits.
            if self.at(TokenKind::Colon) {
                self.advance();
                loop {
                    // A bound names a trait, possibly through its module
                    // (`codec.Serialize`).
                    let (mut bound, bound_span) = self.parse_ident_with_span()?;
                    while self.at(TokenKind::Dot) {
                        self.advance();
                        bound.push('.');
                        bound.push_str(&self.parse_ident()?);
                    }
                    // A generic trait bound: `S: AsRef[String]`.
                    if self.at(TokenKind::LBracket) {
                        let arguments = self.parse_type_args()?;
                        let rendered: Vec<String> =
                            arguments.iter().map(|argument| argument.node.to_string()).collect();
                        bound = format!("{bound}[{}]", rendered.join(", "));
                    }
                    self.pending_bounds.push((param.clone(), bound, bound_span));
                    if self.at(TokenKind::Plus) {
                        self.advance();
                        continue;
                    }
                    break;
                }
            }
            params.push(param);

            if self.at(TokenKind::Comma) {
                self.advance();
                continue;
            }
            break;
        }

        self.expect(TokenKind::RBracket)?;
        Ok(params)
    }

    /// One type parsed from standalone text (`AsRef[String]`), or None.
    pub(crate) fn parse_type_text(&mut self) -> Option<TypeKind> {
        self.parse_type().ok().map(|ty| ty.node)
    }

    fn parse_optional_type_args(&mut self) -> Result<Vec<Type>, String> {
        if !self.at(TokenKind::LBracket) {
            return Ok(Vec::new());
        }

        self.parse_type_args()
    }

    fn parse_type_args(&mut self) -> Result<Vec<Type>, String> {
        self.expect(TokenKind::LBracket)?;
        let mut args = Vec::new();

        loop {
            args.push(self.parse_type()?);

            if self.at(TokenKind::Comma) {
                self.advance();
                continue;
            }
            break;
        }

        self.expect(TokenKind::RBracket)?;
        Ok(args)
    }

    fn try_parse_type_args_for_call(&mut self) -> Vec<Type> {
        if !self.at(TokenKind::LBracket) {
            return Vec::new();
        }

        let checkpoint = self.checkpoint();
        match self.parse_type_args() {
            Ok(type_args) => type_args,
            Err(_) => {
                self.restore(checkpoint);
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::lexer::Lexer;

    use super::*;

    fn parse_program(src: &str) -> Program {
        let mut lexer = Lexer::new(src);
        let tokens = lexer.tokenize();
        let mut parser = Parser::new(tokens);
        parser.parse().expect("source should parse")
    }

    fn parse_program_err(src: &str) -> String {
        let mut lexer = Lexer::new(src);
        let tokens = lexer.tokenize();
        let mut parser = Parser::new_with_source(tokens, src);
        parser.parse().expect_err("source should fail to parse")
    }

    #[test]
    fn module_qualified_struct_literal() {
        // `geo.Point { x: 1, y: 2 }` (plan item 53); a lowercase field read
        // followed by a block (`if a == m.limit {`) stays a field.
        let program = parse_program("fn main() void { const p = geo.Point { x: 1, y: 2 }; if a == m.limit { } }");
        let StmtKind::Const { value, .. } = &body(&program, 0).stmts[0].node else {
            panic!("expected a const");
        };
        assert!(
            matches!(&value.node, ExprKind::StructInit { name, fields } if name == "geo.Point" && fields.len() == 2),
            "{value:?}"
        );
    }

    fn body(program: &Program, index: usize) -> &Block {
        match &program.items[index].node {
            ItemKind::Fn { body: Some(body), .. } => body,
            other => panic!("expected a function with a body, got {other:?}"),
        }
    }

    #[test]
    fn struct_patterns_parse_shorthand_nested_and_rest_fields() {
        let program = parse_program(
            "fn f(l: Line) i64 { match l { Line { from: Point { x, y: 0 }, tag, .. }: x, } }",
        );
        let StmtKind::Return(Some(value)) = &body(&program, 0).stmts[0].node else {
            panic!("expected the tail match as a return");
        };
        let ExprKind::Match { arms, .. } = &value.node else {
            panic!("expected match, got {:?}", value.node);
        };
        let PatternKind::Struct { name, fields, rest } = &arms[0].pattern.node else {
            panic!("expected struct pattern");
        };
        assert_eq!(name, "Line");
        assert!(*rest);
        assert_eq!(fields.len(), 2);
        assert!(matches!(&fields[1].1.node, PatternKind::Bind(tag) if tag == "tag"));
        let PatternKind::Struct { fields: inner, rest: false, .. } = &fields[0].1.node else {
            panic!("expected nested struct pattern");
        };
        assert!(matches!(&inner[1].1.node, PatternKind::Literal(LiteralValue::Int(0))));
    }

    #[test]
    fn qo_lowers_to_a_spawn_of_a_capture_closure_with_distinct_spans() {
        let program = parse_program("fn main() void { const h = qo work(n, 2); }");
        let StmtKind::Const { value, .. } = &body(&program, 0).stmts[0].node else {
            panic!("expected const");
        };
        let ExprKind::Call { callee, args, .. } = &value.node else {
            panic!("qo must lower to a call, got {:?}", value.node);
        };
        assert!(matches!(&callee.node, ExprKind::Ident(name) if name == "__qo_spawn"));
        let [closure] = args.as_slice() else {
            panic!("one closure argument expected");
        };
        let ExprKind::Closure {
            params,
            body: call,
            once: true,
        } = &closure.node
        else {
            panic!("expected closure, got {:?}", closure.node);
        };
        assert!(params.is_empty());
        assert!(matches!(&call.node, ExprKind::Call { callee, .. }
            if matches!(&callee.node, ExprKind::Ident(name) if name == "work")));
        let spans = [value.span, callee.span, closure.span, call.span];
        for (index, span) in spans.iter().enumerate() {
            for other in &spans[index + 1..] {
                assert!((span.start, span.end) != (other.start, other.end), "{spans:?}");
            }
        }
        assert!(parse_program_err("fn main() void { const h = qo 5; }")
            .contains("`qo` must be followed by a function call"));
        assert!(parse_program_err("fn main() void { const h = qo |x| work(x); }")
            .contains("a `qo` closure takes no parameters"));
        // Decision row 12: `qo || body` spawns that closure, run once.
        let program = parse_program("fn main() void { const h = qo || work(n); }");
        let StmtKind::Const { value, .. } = &body(&program, 0).stmts[0].node else {
            panic!("expected const");
        };
        let ExprKind::Call { callee, args, .. } = &value.node else {
            panic!("qo must lower to a call, got {:?}", value.node);
        };
        assert!(matches!(&callee.node, ExprKind::Ident(name) if name == "__qo_spawn"));
        assert!(matches!(args.as_slice(), [closure] if matches!(&closure.node,
            ExprKind::Closure { params, once: true, .. } if params.is_empty())
            && (closure.span.start, closure.span.end) != (value.span.start, value.span.end)));
    }

    #[test]
    fn function_tail_becomes_return_or_statement_by_return_type() {
        let program = parse_program(
            "fn add(a: i32, b: i32) i32 { a + b }\nfn act() void { add(1, 2) }\nfn stop() ! { act() }",
        );
        assert!(matches!(
            body(&program, 0).stmts.last().unwrap().node,
            StmtKind::Return(Some(_))
        ));
        for index in [1, 2] {
            assert!(matches!(
                body(&program, index).stmts.last().unwrap().node,
                StmtKind::ExprStmt(_)
            ));
        }
    }

    #[test]
    fn tail_if_and_unsafe_branches_return_their_values() {
        let program = parse_program(
            "fn pick(x: i32) i32 { if (x > 0) { x } else if (x < 0) { ret 0; } else { unsafe { 1 } } }",
        );
        let StmtKind::If {
            then_block,
            else_if,
            else_block: Some(else_block),
            ..
        } = &body(&program, 0).stmts[0].node
        else {
            panic!("expected a tail if statement");
        };
        assert!(matches!(then_block.stmts[0].node, StmtKind::Return(Some(_))));
        assert!(matches!(else_if[0].1.stmts[0].node, StmtKind::Return(Some(_))));
        let StmtKind::UnsafeBlock { body } = &else_block.stmts[0].node else {
            panic!("expected an unsafe tail");
        };
        assert!(matches!(body.stmts[0].node, StmtKind::Return(Some(_))));
    }

    #[test]
    fn if_expression_is_a_two_arm_boolean_match() {
        let program =
            parse_program("fn sign(x: i32) i32 { ret if (x < 0) { -1 } else if (x == 0) { 0 } else { 1 }; }");
        let StmtKind::Return(Some(expr)) = &body(&program, 0).stmts[0].node else {
            panic!("expected a return");
        };
        let ExprKind::Match { arms, .. } = &expr.node else {
            panic!("an if expression lowers to match");
        };
        assert!(matches!(
            arms[0].pattern.node,
            PatternKind::Literal(LiteralValue::Bool(true))
        ));
        assert!(matches!(arms[1].pattern.node, PatternKind::Wildcard));
        assert!(matches!(arms[1].expr.node, ExprKind::Match { .. }), "else if nests");
    }

    #[test]
    fn misplaced_tails_and_incomplete_if_expressions_are_rejected() {
        for (source, message) in [
            ("fn f() i32 { for (true) { 1 } ret 0; }", "only the final expression"),
            ("fn f(x: i32) i32 { if (x > 0) { 1 } else { 2 } ret 3; }", "only the final expression"),
            ("fn f(x: i32) i32 { if (x > 0) { 1 } }", "cannot produce the function's value"),
            ("fn f(x: i32) i32 { ret if (x > 0) { 1 }; }", "requires an `else` branch"),
            ("fn f(x: i32) i32 { ret if (x > 0) { var y = 1; y } else { 0 }; }", "exactly one expression"),
            ("fn f(x: i32) i32 { ret if (x > 0) { 1; } else { 0 }; }", "exactly one expression"),
            ("fn f(x: i32) i32 { ret match x { 1: { 2 }, _: 3 }; }", "not a `{ ... }` block"),
        ] {
            let error = parse_program_err(source);
            assert!(error.contains(message), "{source}: {error}");
        }
    }

    #[test]
    fn if_conditions_need_no_parentheses_and_may_start_with_a_group() {
        for source in [
            "fn f(a: bool, b: bool) void { if a && b { } }",
            "fn f(a: bool, b: bool) void { if (a) || b { } else if (a) { } else { } }",
            "fn f(x: i32) i32 { ret if (x - 1) * 2 == 4 { 1 } else { 0 }; }",
            "fn f(x: i32) i32 { if x > 0 { ret 1; } else if (x) < -1 { ret 2; } ret 0; }",
        ] {
            let tokens = Lexer::new(source).tokenize();
            assert!(Parser::new(tokens).parse().is_ok(), "{source}");
        }
    }

    #[test]
    fn checkpoint_can_interrupt_between_top_level_items() {
        let source = "fn first() void {} fn second() void {}";
        let mut lexer = Lexer::new(source);
        let tokens = lexer.tokenize();
        let mut parser = Parser::new(tokens);
        let mut polls = 0;

        let result = parser.parse_with_checkpoint(|| {
            polls += 1;
            if polls == 2 { Err(()) } else { Ok(()) }
        });

        assert!(matches!(result, Err(())));
        assert_eq!(polls, 2);
    }

    #[test]
    fn lowers_range_expressions_to_prelude_range_values() {
        let program = parse_program("fn main() void { const die = 1..=6..8; }");
        let ItemKind::Fn { body, .. } = &program.items[0].node else {
            panic!("expected function item");
        };
        let StmtKind::Const { value, .. } = &body.as_ref().unwrap().stmts[0].node else {
            panic!("expected range initializer");
        };
        let ExprKind::StructInit { name, fields } = &value.node else {
            panic!("expected Range struct initializer");
        };
        assert_eq!(name, "Range");
        assert_eq!(fields.len(), 3);
        let ExprKind::Cast { expr, .. } = &fields[0].1.node else {
            panic!("expected the chained range start to be cast");
        };
        let ExprKind::StructInit {
            fields: inner_fields,
            ..
        } = &expr.node
        else {
            panic!("expected the chained range start");
        };
        assert!(matches!(
            inner_fields[2].1.node,
            ExprKind::Literal(Literal::Bool(true))
        ));
        assert!(matches!(fields[1].1.node, ExprKind::Cast { .. }));
        assert!(matches!(
            fields[2].1.node,
            ExprKind::Literal(Literal::Bool(false))
        ));
    }

    #[test]
    fn parses_modulo_as_factor_operator() {
        let program = parse_program(
            r#"
fn main() void {
    var x: i32 = 10 % 3 * 2;
}
"#,
        );

        let ItemKind::Fn { body, .. } = &program.items[0].node else {
            panic!("expected function item");
        };

        let StmtKind::Var {
            value: Some(expr), ..
        } = &body.as_ref().unwrap().stmts[0].node
        else {
            panic!("expected var statement with initializer");
        };

        let ExprKind::Binary {
            left,
            op: top_op,
            right: _,
        } = &expr.node
        else {
            panic!("expected binary expression");
        };
        assert!(matches!(top_op, BinOpKind::Mul));

        let ExprKind::Binary { op: left_op, .. } = &left.node else {
            panic!("expected left side to be binary");
        };
        assert!(matches!(left_op, BinOpKind::Mod));
    }

    #[test]
    fn parses_bitwise_operators() {
        let program = parse_program(
            r#"
fn main() void {
    var a: i32 = 1 & 2 | 3 ^ 4;
    var b: i32 = 5 << 1 >> 2;
    var c: bool = true & false | true;
}
"#,
        );
        let ItemKind::Fn { body, .. } = &program.items[0].node else {
            panic!("expected function item");
        };
        let stmts = &body.as_ref().unwrap().stmts;
        assert_eq!(stmts.len(), 3);
    }

    #[test]
    fn parses_bitwise_precedence() {
        let program = parse_program(
            r#"
fn main() void {
    var x: i32 = 1 + 2 << 3;
    var y: i32 = 1 & 2 == 0;
}
"#,
        );
        let ItemKind::Fn { body, .. } = &program.items[0].node else {
            panic!("expected function item");
        };
        let stmts = &body.as_ref().unwrap().stmts;

        // x = (1 + 2) << 3  → + binds tighter than <<
        let StmtKind::Var {
            value: Some(x_expr),
            ..
        } = &stmts[0].node
        else {
            panic!("expected var");
        };
        let ExprKind::Binary {
            op: x_op,
            left: x_left,
            ..
        } = &x_expr.node
        else {
            panic!("expected binary");
        };
        assert!(matches!(x_op, BinOpKind::Shl));
        let ExprKind::Binary { op: add_op, .. } = &x_left.node else {
            panic!("expected left binary");
        };
        assert!(matches!(add_op, BinOpKind::Add));

        // y = (1 & 2) == 0  → bitwise binds tighter than equality
        let StmtKind::Var {
            value: Some(y_expr),
            ..
        } = &stmts[1].node
        else {
            panic!("expected var");
        };
        let ExprKind::Binary {
            op: y_op,
            left: y_left,
            ..
        } = &y_expr.node
        else {
            panic!("expected binary");
        };
        assert!(matches!(y_op, BinOpKind::EqEq));
        let ExprKind::Binary { op: and_op, .. } = &y_left.node else {
            panic!("expected left binary");
        };
        assert!(matches!(and_op, BinOpKind::BitAnd));
    }

    #[test]
    fn parses_else_if_chain() {
        let program = parse_program(
            r#"
fn main() void {
    if (x) {
        a;
    } else if (y) {
        b;
    } else if (z) {
        c;
    } else {
        d;
    }
}
"#,
        );
        let ItemKind::Fn { body, .. } = &program.items[0].node else {
            panic!("expected function item");
        };
        let stmts = &body.as_ref().unwrap().stmts;
        assert_eq!(stmts.len(), 1);
        let StmtKind::If {
            else_if,
            else_block,
            ..
        } = &stmts[0].node
        else {
            panic!("expected if statement");
        };
        assert_eq!(else_if.len(), 2);
        assert!(else_block.is_some());
    }

    #[test]
    fn parses_else_if_without_else() {
        let program = parse_program(
            r#"
fn main() void {
    if (x) {
        a;
    } else if (y) {
        b;
    }
}
"#,
        );
        let ItemKind::Fn { body, .. } = &program.items[0].node else {
            panic!("expected function item");
        };
        let stmts = &body.as_ref().unwrap().stmts;
        let StmtKind::If {
            else_if,
            else_block,
            ..
        } = &stmts[0].node
        else {
            panic!("expected if statement");
        };
        assert_eq!(else_if.len(), 1);
        assert!(else_block.is_none());
    }

    #[test]
    fn parses_isize_usize_type_annotations() {
        let program = parse_program("fn f(a: isize, b: usize) isize { ret a; }");
        let ItemKind::Fn {
            params, return_ty, ..
        } = &program.items[0].node
        else {
            panic!("expected fn");
        };
        assert!(matches!(params[0].ty.node, TypeKind::Isize));
        assert!(matches!(params[1].ty.node, TypeKind::Usize));
        assert!(matches!(return_ty.node, TypeKind::Isize));
    }

    #[test]
    fn parses_double_pointer_function_return_type() {
        let program = parse_program("fn pointer() **u8;");
        let ItemKind::Fn { return_ty, .. } = &program.items[0].node else {
            panic!("expected function declaration");
        };
        let TypeKind::RawPtr { inner, .. } = &return_ty.node else {
            panic!("expected outer raw pointer, got {return_ty:?}");
        };
        assert!(matches!(inner.node, TypeKind::RawPtr { .. }));
    }

    #[test]
    fn accepts_reordered_function_visibility_and_safety_modifiers() {
        let program = parse_program("unsafe pub fn exported() void {}");
        let ItemKind::Fn {
            pub_fn, unsafe_fn, ..
        } = &program.items[0].node
        else {
            panic!("expected function declaration");
        };
        assert!(*pub_fn);
        assert!(*unsafe_fn);
    }

    #[test]
    fn rejects_duplicate_function_declaration_modifiers() {
        for source in [
            "pub pub fn duplicate() void {}",
            "unsafe unsafe fn duplicate() void {}",
            "impl S { pub pub fn duplicate() void {} }",
            "impl S { unsafe unsafe fn duplicate() void {} }",
        ] {
            assert!(parse_program_err(source).contains("duplicate"));
        }
    }

    #[test]
    fn parses_cfg_block_stmt() {
        let program =
            parse_program(r#"fn main() void { @cfg(target_os = "linux") { var x: i32 = 1; } }"#);
        let ItemKind::Fn { body, .. } = &program.items[0].node else {
            panic!()
        };
        assert!(matches!(
            body.as_ref().unwrap().stmts[0].node,
            StmtKind::CfgBlock { .. }
        ));
    }

    #[test]
    fn parses_syscall_attribute_on_fn() {
        let program = parse_program(r#"@syscall("write") fn write(fd: i32) isize { }"#);
        let ItemKind::Fn { attributes, .. } = &program.items[0].node else {
            panic!()
        };
        assert_eq!(attributes[0].name, "syscall");
    }

    #[test]
    fn retains_function_and_import_identifier_spans() {
        let source = concat!(
            "fn sample() void {}\n",
            "import toolkit.math.{add, sub};\n",
            "import toolkit.value as local;\n",
            "import direct;\n",
            "import ./relative.value as local_relative;\n",
            "import toolkit.*;\n",
        );
        let program = parse_program(source);

        let ItemKind::Fn { name, name_span, .. } = &program.items[0].node else {
            panic!("expected function");
        };
        assert_eq!(name, "sample");
        assert_eq!(
            name_span.map(|span| span.start),
            Some(
                source
                    .find("sample")
                    .map(|byte| source[..byte].chars().count())
                    .expect("function name")
            )
        );
        assert_eq!(
            name_span.map(|span| span.end - span.start),
            Some("sample".chars().count())
        );

        let ItemKind::Import(grouped) = &program.items[1].node else {
            panic!("expected grouped import");
        };
        assert_eq!(grouped.path, ["toolkit", "math"]);
        assert_eq!(grouped.path_spans.len(), 2);
        assert_eq!(grouped.selector_spans.len(), 2);
        assert!(grouped.alias_span.is_none());
        assert_eq!(
            grouped.selector_spans[0].start,
            source
                .find("add")
                .map(|byte| source[..byte].chars().count())
                .expect("selector")
        );

        let ItemKind::Import(aliased) = &program.items[2].node else {
            panic!("expected aliased import");
        };
        assert_eq!(aliased.path, ["toolkit"]);
        assert_eq!(aliased.selector_spans.len(), 1);
        assert_eq!(
            aliased.alias_span.map(|span| span.start),
            source.find("local").map(|byte| source[..byte].chars().count())
        );

        let ItemKind::Import(bare) = &program.items[3].node else {
            panic!("expected bare import");
        };
        assert!(bare.path.is_empty());
        assert_eq!(bare.selector_spans.len(), 1);
        assert_eq!(
            bare.selector_spans[0].start,
            source
                .find("direct")
                .map(|byte| source[..byte].chars().count())
                .expect("bare selector")
        );

        let ItemKind::Import(relative) = &program.items[4].node else {
            panic!("expected relative import");
        };
        assert!(relative.relative);
        assert_eq!(relative.path, ["relative"]);
        assert_eq!(relative.selector_spans.len(), 1);
        assert_eq!(
            relative.alias_span.map(|span| span.start),
            source
                .find("local_relative")
                .map(|byte| source[..byte].chars().count())
        );

        let ItemKind::Import(wildcard) = &program.items[5].node else {
            panic!("expected wildcard import");
        };
        assert!(matches!(wildcard.items, ImportItems::All));
        assert!(wildcard.selector_spans.is_empty());
        assert!(wildcard.alias_span.is_none());
    }

    #[test]
    fn parses_opaque_postfix_attributes_on_aggregate_fields() {
        let program = parse_program(
            r#"struct User {
    name: String @ini("username") @json(name="user_name"),
    flags: u32 @bits(legacy, width=3):3 @wire("v1"),
}"#,
        );
        let ItemKind::Struct { fields, .. } = &program.items[0].node else {
            panic!("expected struct item");
        };
        assert_eq!(fields[0].name, "name");
        assert_eq!(fields[0].attributes.len(), 2);
        assert_eq!(fields[0].attributes[0].name, "ini");
        assert_eq!(fields[0].attributes[1].name, "json");
        assert_eq!(fields[1].bit_width, Some(3));
        assert_eq!(fields[1].attributes[0].name, "bits");
        assert_eq!(fields[1].attributes[1].name, "wire");
    }

    #[test]
    fn parses_generic_fn_struct_trait_and_impl_headers() {
        let program = parse_program(
            r#"
struct Box[T] {
    value: T,
}

trait Iterable[T] {
    fn map[U](item: T) U;
}

impl Iterable[i32] for Box[i32] {
    fn map[U](item: i32) U {
        ret item;
    }
}

fn id[T](x: T) T {
    ret x;
}
"#,
        );

        let ItemKind::Struct {
            generic_params,
            fields,
            ..
        } = &program.items[0].node
        else {
            panic!("expected struct item");
        };
        assert_eq!(generic_params, &vec!["T".to_string()]);
        assert_eq!(fields.len(), 1);

        let ItemKind::Trait {
            generic_params,
            methods,
            ..
        } = &program.items[1].node
        else {
            panic!("expected trait item");
        };
        assert_eq!(generic_params, &vec!["T".to_string()]);
        assert_eq!(methods[0].generic_params, vec!["U".to_string()]);

        let ItemKind::Impl {
            trait_ty, for_ty, ..
        } = &program.items[2].node
        else {
            panic!("expected impl item");
        };

        let trait_ty = trait_ty
            .as_ref()
            .expect("expected trait impl (impl Trait for Type)");
        match &trait_ty.node {
            TypeKind::Named { name, type_args } => {
                assert_eq!(name, "Iterable");
                assert_eq!(type_args.len(), 1);
            }
            other => panic!("expected named trait type, got {other:?}"),
        }

        match &for_ty.node {
            TypeKind::Named { name, type_args } => {
                assert_eq!(name, "Box");
                assert_eq!(type_args.len(), 1);
            }
            other => panic!("expected named for type, got {other:?}"),
        }

        let ItemKind::Fn { generic_params, .. } = &program.items[3].node else {
            panic!("expected fn item");
        };
        assert_eq!(generic_params, &vec!["T".to_string()]);
    }

    #[test]
    fn parses_generic_call_and_nested_type_args() {
        let program = parse_program(
            r#"
fn main() void {
    alloc[Vec[i32]]();
}
"#,
        );

        let ItemKind::Fn { body, .. } = &program.items[0].node else {
            panic!("expected function item");
        };

        let StmtKind::ExprStmt(expr) = &body.as_ref().unwrap().stmts[0].node else {
            panic!("expected expression statement");
        };

        let ExprKind::Call {
            callee,
            type_args,
            args,
            ..
        } = &expr.node
        else {
            panic!("expected call expression");
        };

        assert!(args.is_empty());
        assert_eq!(type_args.len(), 1);

        let ExprKind::Ident(name) = &callee.node else {
            panic!("expected identifier callee");
        };
        assert_eq!(name, "alloc");

        match &type_args[0].node {
            TypeKind::Named { name, type_args } => {
                assert_eq!(name, "Vec");
                assert_eq!(type_args.len(), 1);
                assert!(matches!(type_args[0].node, TypeKind::Int32));
            }
            other => panic!("expected nested named type arg, got {other:?}"),
        }
    }

    #[test]
    fn keeps_less_than_as_comparison_when_not_call_syntax() {
        let program = parse_program(
            r#"
fn main() void {
    a < b;
}
"#,
        );

        let ItemKind::Fn { body, .. } = &program.items[0].node else {
            panic!("expected function item");
        };

        let StmtKind::ExprStmt(expr) = &body.as_ref().unwrap().stmts[0].node else {
            panic!("expected expression statement");
        };

        let ExprKind::Binary { op, .. } = &expr.node else {
            panic!("expected binary expression");
        };
        assert!(matches!(op, BinOpKind::Lt));
    }

    #[test]
    fn parses_method_call_with_type_args() {
        let program = parse_program(
            r#"
fn main() void {
    value.transform[Vec[i32]]();
}
"#,
        );

        let ItemKind::Fn { body, .. } = &program.items[0].node else {
            panic!("expected function item");
        };

        let StmtKind::ExprStmt(expr) = &body.as_ref().unwrap().stmts[0].node else {
            panic!("expected expression statement");
        };

        let ExprKind::MethodCall {
            method,
            type_args,
            args,
            ..
        } = &expr.node
        else {
            panic!("expected method call expression");
        };

        assert_eq!(method, "transform");
        assert!(args.is_empty());
        assert_eq!(type_args.len(), 1);
    }

    #[test]
    fn lowers_python_style_string_slice_to_hidden_method() {
        let program = parse_program("fn main() void { text[::-1]; }");
        let ItemKind::Fn { body, .. } = &program.items[0].node else {
            panic!("expected function item");
        };
        let StmtKind::ExprStmt(expr) = &body.as_ref().unwrap().stmts[0].node else {
            panic!("expected expression statement");
        };
        let ExprKind::MethodCall { method, args, .. } = &expr.node else {
            panic!("expected lowered slice method");
        };
        assert_eq!(method, "__slice");
        assert_eq!(args.len(), 5);
        assert!(matches!(
            args[3].node,
            ExprKind::Literal(Literal::Bool(true))
        ));
        assert!(matches!(
            args[4].node,
            ExprKind::Literal(Literal::Bool(true))
        ));
    }

    #[test]
    fn parses_nested_generic_type_annotation() {
        let program = parse_program(
            r#"
fn main() void {
    var x: Vec[Map[str, i32]];
}
"#,
        );

        let ItemKind::Fn { body, .. } = &program.items[0].node else {
            panic!("expected function item");
        };

        let StmtKind::Var { ty: Some(ty), .. } = &body.as_ref().unwrap().stmts[0].node else {
            panic!("expected var statement with type annotation");
        };

        let TypeKind::Named {
            name,
            type_args: outer_args,
        } = &ty.node
        else {
            panic!("expected outer named type");
        };

        assert_eq!(name, "Vec");
        assert_eq!(outer_args.len(), 1);

        let TypeKind::Named {
            name,
            type_args: inner_args,
        } = &outer_args[0].node
        else {
            panic!("expected inner named type");
        };

        assert_eq!(name, "Map");
        assert_eq!(inner_args.len(), 2);
        assert!(matches!(inner_args[0].node, TypeKind::Str));
        assert!(matches!(inner_args[1].node, TypeKind::Int32));
    }

    #[test]
    fn parses_attributes_on_enum_variants() {
        let program = parse_program(r#"enum Value { @tag("empty") Empty, Item(i32) @tag("item"), }"#);
        let ItemKind::Enum { variants, .. } = &program.items[0].node else {
            panic!("expected enum item");
        };
        for (variant, expected) in variants.iter().zip(["empty", "item"]) {
            assert_eq!(variant.attributes.len(), 1);
            let tag = &variant.attributes[0];
            assert_eq!(tag.name, "tag");
            assert!(matches!(&tag.args[..], [AttrArg::Positional(AttrVal::Str(name))] if name == expected));
        }
    }

    #[test]
    fn parses_ref_bindings_and_keeps_ref_an_identifier() {
        let program = parse_program(
            r#"
fn f(o: &Option[P]) i32 {
    const ref = 1;
    ret match o {
        Some(ref v): ref,
        Some(P { ref a, b: ref c, ref: d }): d,
        None: 0,
    };
}
"#,
        );
        let ItemKind::Fn { body, .. } = &program.items[0].node else {
            panic!("expected function item");
        };
        let StmtKind::Return(Some(expr)) = &body.as_ref().unwrap().stmts[1].node else {
            panic!("expected return with expression");
        };
        let ExprKind::Match { arms, .. } = &expr.node else {
            panic!("expected match expression");
        };
        let PatternKind::Variant { sub_patterns, .. } = &arms[0].pattern.node else {
            panic!("expected variant pattern");
        };
        assert!(matches!(&sub_patterns[0].node, PatternKind::RefBind(n) if n == "v"));
        assert!(matches!(&arms[0].expr.node, ExprKind::Ident(n) if n == "ref"));
        let PatternKind::Variant { sub_patterns, .. } = &arms[1].pattern.node else {
            panic!("expected variant pattern");
        };
        let PatternKind::Struct { fields, .. } = &sub_patterns[0].node else {
            panic!("expected struct pattern");
        };
        assert!(matches!(&fields[0], (field, pattern) if field == "a" && matches!(&pattern.node, PatternKind::RefBind(n) if n == "a")));
        assert!(matches!(&fields[1], (field, pattern) if field == "b" && matches!(&pattern.node, PatternKind::RefBind(n) if n == "c")));
        assert!(matches!(&fields[2], (field, pattern) if field == "ref" && matches!(&pattern.node, PatternKind::Bind(n) if n == "d")));
    }

    #[test]
    fn parses_enum_and_match_expression() {
        let program = parse_program(
            r#"
enum Option[T] {
    Some(T),
    None,
}

fn unwrap_or_zero(x: Option[i32]) i32 {
    ret match x {
        Some(v): v,
        Option.None: 0,
    };
}
"#,
        );

        let ItemKind::Enum {
            name,
            generic_params,
            variants,
            ..
        } = &program.items[0].node
        else {
            panic!("expected enum item");
        };

        assert_eq!(name, "Option");
        assert_eq!(generic_params, &vec!["T".to_string()]);
        assert_eq!(variants.len(), 2);
        assert_eq!(variants[0].name, "Some");
        assert_eq!(variants[0].payload_types.len(), 1);
        assert_eq!(variants[1].name, "None");
        assert!(variants[1].payload_types.is_empty());

        let ItemKind::Fn { body, .. } = &program.items[1].node else {
            panic!("expected function item");
        };

        let StmtKind::Return(Some(expr)) = &body.as_ref().unwrap().stmts[0].node else {
            panic!("expected return with expression");
        };

        let ExprKind::Match { arms, .. } = &expr.node else {
            panic!("expected match expression");
        };

        assert_eq!(arms.len(), 2);

        let PatternKind::Variant {
            enum_name,
            variant,
            sub_patterns,
        } = &arms[0].pattern.node
        else {
            panic!("expected first arm variant pattern");
        };
        assert!(enum_name.is_none());
        assert_eq!(variant, "Some");
        assert_eq!(sub_patterns.len(), 1);
        assert!(matches!(&sub_patterns[0].node, PatternKind::Bind(n) if n == "v"));

        let PatternKind::Variant {
            enum_name,
            variant,
            sub_patterns,
        } = &arms[1].pattern.node
        else {
            panic!("expected second arm variant pattern");
        };
        assert_eq!(enum_name.as_deref(), Some("Option"));
        assert_eq!(variant, "None");
        assert!(sub_patterns.is_empty());
    }

    /// D-039: match arms are `pattern: expression`; `=>` is not Quazi
    /// syntax, and `while` is an ordinary identifier.
    #[test]
    fn match_arms_use_a_colon_and_arrows_are_gone() {
        let program = parse_program(
            "enum C { Red, Blue }\nstruct P { x: i32 }\n\
             fn f(c: C, o: Option[i32]) i32 { const while = 1; ret match c { Red: while, _: match o { Some(v) if v > 0: v, _: 0 } }; }\n\
             fn g() i32 { ret match (P { x: 2 }) { P { x }: x }; }\n",
        );
        assert_eq!(program.items.len(), 4);
        let error = parse_program_err("fn f(c: i32) i32 { ret match c { 1 => 2, _ => 3 }; }");
        assert!(error.contains("expected :"), "{error}");
    }

    #[test]
    fn parses_match_with_wildcard_pattern() {
        let program = parse_program(
            r#"
enum Color {
    Red,
    Blue,
}

fn value(c: Color) i32 {
    ret match c {
        Red: 1,
        _: 0,
    };
}
"#,
        );

        let ItemKind::Fn { body, .. } = &program.items[1].node else {
            panic!("expected function item");
        };

        let StmtKind::Return(Some(expr)) = &body.as_ref().unwrap().stmts[0].node else {
            panic!("expected return with expression");
        };

        let ExprKind::Match { arms, .. } = &expr.node else {
            panic!("expected match expression");
        };

        assert!(matches!(arms[1].pattern.node, PatternKind::Wildcard));
    }

    #[test]
    fn guarded_match_arm_span_includes_its_result_expression() {
        let program = parse_program(
            r#"
enum Choice { First, Second, }
fn value(choice: Choice) i32 {
    ret match choice {
        First: 1,
        Second if true: 2,
    };
}
"#,
        );

        let ItemKind::Fn { body, .. } = &program.items[1].node else {
            panic!("expected function item");
        };
        let StmtKind::Return(Some(expr)) = &body.as_ref().unwrap().stmts[0].node else {
            panic!("expected return with expression");
        };
        let ExprKind::Match { arms, .. } = &expr.node else {
            panic!("expected match expression");
        };

        let guarded = &arms[1];
        assert!(guarded.guard.is_some());
        assert_eq!(guarded.span.end, guarded.expr.span.end);
        assert!(guarded.span.end > guarded.guard.as_ref().unwrap().span.end);
    }

    #[test]
    fn reports_readable_expected_token_in_parser_error() {
        let err = parse_program_err(
            r#"
fn main() void {
    const x i32;
}
"#,
        );

        assert!(err.contains("expected ="));
        assert!(err.contains("found i32"));
        assert!(!err.contains("Eq"));
        assert!(!err.contains("Int32"));
    }

    #[test]
    fn preserves_full_u64_fixed_array_lengths() {
        let program = parse_program("type Huge = [u8; 18446744073709551615];");
        let ItemKind::TypeAlias { aliased_type, .. } = &program.items[0].node else {
            panic!("expected type alias");
        };
        let TypeKind::Array { len, .. } = aliased_type.node else {
            panic!("expected fixed array type");
        };
        assert_eq!(len, u64::MAX);
    }

    #[test]
    fn preserves_full_u64_attribute_values() {
        let program = parse_program("@tag(18446744073709551615) fn main() void {}");
        let ItemKind::Fn { attributes, .. } = &program.items[0].node else {
            panic!("expected function item");
        };
        assert!(matches!(
            attributes[0].args.as_slice(),
            [AttrArg::Positional(AttrVal::Int(value))] if *value == u64::MAX
        ));
    }

    #[test]
    fn reports_e01_identifier_error_with_snippet_and_underline() {
        let err = parse_program_err(
            r#"
fn main() void {
    var ;
}
"#,
        );

        assert!(err.contains("E01"));
        assert!(err.contains("expected identifier, found ';'"));
        assert!(err.contains("var ;"));
        assert!(err.contains("^"));
    }

    #[test]
    fn synthetic_slice_and_range_casts_have_distinct_spans_from_inner_exprs() {
        let program =
            parse_program("fn main() void { text[f(a):g(b):h(c)]; const r = f(a)..g(b); }");
        let ItemKind::Fn { body, .. } = &program.items[0].node else {
            panic!("expected function item");
        };
        let stmts = &body.as_ref().unwrap().stmts;

        let StmtKind::ExprStmt(slice_expr) = &stmts[0].node else {
            panic!("expected slice statement");
        };
        let ExprKind::MethodCall { method, args, .. } = &slice_expr.node else {
            panic!("expected lowered slice method call");
        };
        assert_eq!(method, "__slice");
        let slice_key = (slice_expr.span.start, slice_expr.span.end);
        let mut slice_cast_keys = Vec::new();
        for arg in &args[..3] {
            let ExprKind::Cast { expr: inner, .. } = &arg.node else {
                panic!("expected synthetic cast around slice bound");
            };
            let cast_key = (arg.span.start, arg.span.end);
            let inner_key = (inner.span.start, inner.span.end);
            assert_ne!(cast_key, inner_key, "slice cast span must not collide with bound");
            assert_ne!(cast_key, slice_key, "slice cast span must not collide with slice call");
            slice_cast_keys.push(cast_key);
        }
        assert_ne!(slice_cast_keys[0], slice_cast_keys[1]);
        assert_ne!(slice_cast_keys[1], slice_cast_keys[2]);
        assert_ne!(slice_cast_keys[0], slice_cast_keys[2]);

        let StmtKind::Const { value: range_expr, .. } = &stmts[1].node else {
            panic!("expected range const statement");
        };
        let ExprKind::StructInit { name, fields } = &range_expr.node else {
            panic!("expected lowered Range struct init");
        };
        assert_eq!(name, "Range");
        let range_key = (range_expr.span.start, range_expr.span.end);
        let mut range_cast_keys = Vec::new();
        for (_, field_expr) in &fields[..2] {
            let ExprKind::Cast { expr: inner, .. } = &field_expr.node else {
                panic!("expected synthetic cast around range bound");
            };
            let cast_key = (field_expr.span.start, field_expr.span.end);
            let inner_key = (inner.span.start, inner.span.end);
            assert_ne!(cast_key, inner_key, "range cast span must not collide with bound");
            assert_ne!(cast_key, range_key, "range cast span must not collide with Range init");
            range_cast_keys.push(cast_key);
        }
        assert_ne!(range_cast_keys[0], range_cast_keys[1]);
    }

    #[test]
    fn namespaced_calls_inside_slice_and_range_bounds_resolve_in_codegen() {
        let module_src = r#"
struct Range { start: i64, end: i64, inclusive: bool }
struct Text { data: str }
impl Text {
    fn __view(self: &Text, start: isize, end: isize, so: bool, eo: bool) isize {
        ret start + end;
    }
    fn __slice(self: &Text, start: isize, end: isize, step: isize, so: bool, eo: bool) isize {
        ret start + end + step;
    }
}
fn rune_offset(n: usize) isize { ret n as isize; }
fn id[T](x: T) T { ret x; }
pub fn byte_slice(data: str, from: usize, until: usize) isize {
    const t = Text { data: data };
    const a: isize = t[rune_offset(from):rune_offset(until)];
    const b: isize = t[id(rune_offset(from)):id(rune_offset(until)):id(1 as isize)];
    const r: Range = rune_offset(from)..rune_offset(until);
    ret a + b + (r.start as isize) + (r.end as isize);
}
"#;
        let main_src = r#"
import text;
fn main() i32 {
    ret text.byte_slice("hello", 1, 4) as i32;
}
"#;
        let merged = format!("{module_src}\n{main_src}");
        let module_len = module_src.chars().count();
        let source_files = vec![
            crate::semantic::SourceFile {
                path: "text.qz".to_string(),
                module_name: Some("text".to_string()),
                implicit_prelude: false,
                runtime_string: None,
                runtime_panic: None,
                type_imports: Vec::new(),
                start: 0,
                end: module_len,
                line_start: 1,
            },
            crate::semantic::SourceFile {
                path: "main.qz".to_string(),
                module_name: None,
                implicit_prelude: false,
                runtime_string: None,
                runtime_panic: None,
                type_imports: Vec::new(),
                start: module_len + 1,
                end: merged.chars().count(),
                line_start: module_src.lines().count() + 1,
            },
        ];
        let tokens = Lexer::new(&merged).tokenize();
        let program = Parser::new_with_source_files(tokens, &merged, source_files.clone())
            .parse()
            .expect("parse failed");
        let mut analyzer = crate::semantic::Analyzer::new();
        analyzer.set_source_files(source_files.clone());
        analyzer.set_namespaced_paths(std::collections::HashSet::from(["text.qz".to_string()]));
        let report = analyzer.analyze_program(&program);
        assert!(report.errors.is_empty(), "semantic errors: {:?}", report.errors);

        let mut codegen = crate::bytecode::Codegen::new(&report);
        let chunks = codegen
            .compile_program(&program, &source_files)
            .expect("codegen should resolve namespaced calls inside slice and range bounds");
        let names: Vec<&str> = chunks.iter().map(|chunk| chunk.name.as_str()).collect();
        assert!(names.contains(&"text.rune_offset"), "chunks: {names:?}");
        assert!(names.contains(&"text.id<isize>"), "chunks: {names:?}");
    }
}
