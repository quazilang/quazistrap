// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

//! `qz fmt`: canonical layout of Quazi source.
//!
//! The formatter works on the lexer's tokens (their exact source text) and
//! the `//` comments between them, so it never changes what a program means:
//! after formatting, the token sequence and every comment are compared with
//! the input and a difference is an internal error, not a rewrite.
//!
//! Rules: four-space indentation per open `{` and per bracket group left open
//! at the end of a line; one more level for a line that continues an
//! expression; at most one blank line, none after `{` or before `}`; single
//! spaces around binary operators, after `,` `;` `:` and keywords, inside
//! one-line `{ ... }`; none inside `()`/`[]`, before `,` `;` `)` `]` `.` `?`,
//! after prefix operators and `@`; trailing whitespace removed and one final
//! newline. Block bodies, struct members and match arms go on their own
//! lines and top-level items are separated by a blank line; other line
//! breaks the author wrote are kept (except blank-line limits), and lines
//! are never joined. `FormatOptions` (`[fmt]`, `qz fmt` flags) turns these
//! rules off or changes the indentation unit.

use crate::lexer::Lexer;
use crate::lexer::token::{Token, TokenKind};

/// What `qz fmt` changes (`[fmt]` in quazi.toml, `qz fmt` flags). The
/// defaults are the canonical layout; every switch only leaves more of the
/// author's layout in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatOptions {
    /// One indentation level: spaces (`indent_width`) or a tab.
    pub indent_width: usize,
    pub use_tabs: bool,
    /// Normalize spaces between tokens; `false` keeps one space wherever
    /// the author had whitespace and none where tokens touched.
    pub spacing: bool,
    /// Blank lines kept in a row (the author's; never more than this).
    pub max_blank_lines: usize,
    /// Put block bodies, members and match arms on their own lines.
    pub break_blocks: bool,
    /// A blank line between top-level items and after the imports.
    pub separate_items: bool,
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            indent_width: 4,
            use_tabs: false,
            spacing: true,
            max_blank_lines: 1,
            break_blocks: true,
            separate_items: true,
        }
    }
}

impl FormatOptions {
    fn indent_unit(&self) -> String {
        if self.use_tabs { "\t".to_string() } else { " ".repeat(self.indent_width) }
    }
}

/// Why a source could not be formatted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl std::fmt::Display for FormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.message)
    }
}

#[derive(Debug, Clone)]
enum Piece {
    Token { kind: TokenKind, text: String },
    Comment(String),
}

#[derive(Debug, Clone)]
struct Element {
    piece: Piece,
    /// Line breaks between the previous element and this one.
    newlines: usize,
    /// The previous element ended exactly where this one starts.
    adjacent: bool,
}

/// Comments and line breaks in the text between two tokens.
fn gap_elements(gap: &str, out: &mut Vec<Element>, mut adjacent: bool) -> (usize, bool) {
    let mut newlines = 0usize;
    let mut rest = gap;
    while !rest.is_empty() {
        if let Some(stripped) = rest.strip_prefix("//") {
            let end = stripped.find('\n').unwrap_or(stripped.len());
            out.push(Element {
                piece: Piece::Comment(format!("//{}", stripped[..end].trim_end())),
                newlines,
                adjacent,
            });
            newlines = 0;
            adjacent = false;
            rest = &stripped[end..];
            continue;
        }
        let character = rest.chars().next().expect("non-empty gap");
        if character == '\n' {
            newlines += 1;
        }
        adjacent = false;
        rest = &rest[character.len_utf8()..];
    }
    (newlines, adjacent)
}

fn elements(source: &str, tokens: &[Token]) -> Vec<Element> {
    // Token spans count characters; slicing needs byte offsets.
    let mut byte_of: Vec<usize> = source.char_indices().map(|(byte, _)| byte).collect();
    byte_of.push(source.len());
    let byte = |index: usize| byte_of[index.min(byte_of.len() - 1)];
    let mut out = Vec::new();
    let mut cursor = 0usize;
    for token in tokens {
        if matches!(token.kind, TokenKind::Eof) {
            break;
        }
        let (start, end) = (byte(token.span.start), byte(token.span.end));
        let gap = &source[cursor..start];
        let (newlines, adjacent) = gap_elements(gap, &mut out, cursor > 0 && gap.is_empty());
        out.push(Element {
            piece: Piece::Token {
                kind: token.kind.clone(),
                text: source[start..end].to_string(),
            },
            newlines,
            adjacent,
        });
        cursor = end;
    }
    gap_elements(&source[cursor..], &mut out, false);
    out
}

fn tokens_of(source: &str) -> Result<Vec<Token>, FormatError> {
    let tokens = Lexer::new(source).tokenize();
    for token in &tokens {
        if let TokenKind::Error(message) = &token.kind {
            return Err(FormatError {
                line: token.span.line,
                column: token.span.col,
                message: message.clone(),
            });
        }
    }
    Ok(tokens)
}

/// Words: identifiers, keywords, literals.
fn is_word(kind: &TokenKind) -> bool {
    use TokenKind::*;
    !matches!(
        kind,
        LParen
            | RParen
            | LBracket
            | RBracket
            | LBrace
            | RBrace
            | Semicolon
            | Colon
            | Dot
            | Comma
            | Ampersand
            | Pipe
            | Caret
            | Hash
            | At
            | DotDot
            | DotDotEq
            | DotDotDot
            | Percent
            | Eq
            | Plus
            | Minus
            | Star
            | StarStar
            | Slash
            | Lt
            | Gt
            | Shl
            | Shr
            | LtEq
            | GtEq
            | EqEq
            | NotEq
            | Bang
            | PlusEq
            | MinusEq
            | StarEq
            | SlashEq
            | PercentEq
            | PlusPlus
            | MinusMinus
            | Question
            | Eof
            | Error(_)
    )
}

/// A token after which an operator is a prefix (unary) operator.
fn starts_operand(previous: Option<&TokenKind>) -> bool {
    use TokenKind::*;
    match previous {
        None => true,
        Some(kind) => matches!(
            kind,
            LParen
                | LBracket
                | LBrace
                | Semicolon
                | Colon
                | Comma
                | Ampersand
                | Pipe
                | Caret
                | Percent
                | Eq
                    | Plus
                | Minus
                | Star
                | StarStar
                | Slash
                | Lt
                | Gt
                | Shl
                | Shr
                | LtEq
                | GtEq
                | EqEq
                | NotEq
                | Bang
                | PlusEq
                | MinusEq
                | StarEq
                | SlashEq
                | PercentEq
                | At
                | Return
                | If
                | Else
                | Match
                | For
                | As
                | Qo
                | DotDot
                | DotDotEq
                | DotDotDot
        ),
    }
}

/// A token that can end an operand (so an operator after it is binary).
fn ends_operand(kind: &TokenKind) -> bool {
    is_word(kind) || matches!(kind, TokenKind::RParen | TokenKind::RBracket | TokenKind::Question)
}

/// Keywords written with a space before a following `(` or `[`.
fn is_keyword_before_group(kind: &TokenKind) -> bool {
    use TokenKind::*;
    matches!(kind, If | For | Match | Return | Else | Qo | As | Pub | Unsafe)
}

fn is_binary_operator(kind: &TokenKind) -> bool {
    use TokenKind::*;
    matches!(
        kind,
        Eq
            | Plus
            | Minus
            | Star
            | StarStar
            | Slash
            | Percent
            | Lt
            | Gt
            | Shl
            | Shr
            | LtEq
            | GtEq
            | EqEq
            | NotEq
            | PlusEq
            | MinusEq
            | StarEq
            | SlashEq
            | PercentEq
            | Ampersand
            | Pipe
            | Caret
    )
}

/// How each token was classified while printing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    Plain,
    /// A prefix operator: no space after it.
    Prefix,
    /// The first `|` of a closure's parameter list.
    ClosureOpen,
    /// The `|` closing a closure's parameter list.
    ClosureClose,
}

/// An open delimiter and the indentation of the line it was opened on.
#[derive(Clone, Debug)]
struct Open {
    kind: TokenKind,
    indent: usize,
    /// An import list (`std.ffi.{a, b}`): no spaces inside the braces.
    tight: bool,
    /// Attribute arguments (`@attr(key=value)`): spacing kept as written.
    verbatim: bool,
    /// Generic parameters (`fn f[T: Bound]`): `:` is a bound, not a slice.
    generics: bool,
    /// A function's parameter list: a result type follows its `)`.
    params: bool,
}

struct Printer {
    out: String,
    /// One indentation level.
    indent_unit: String,
    /// `FormatOptions::spacing`.
    spacing: bool,
    /// Open delimiters: `{`, `(`, `[`, and `|` of closure parameters.
    stack: Vec<Open>,
    /// Indentation level of the current line.
    line_indent: usize,
    /// Indentation for delimiters opened next on this line: the line's own,
    /// or that of an earlier line whose group this line closed
    /// (`fn f(a,\n    b) T {` opens its body at the `fn` line's level).
    line_base: usize,
    at_line_start: bool,
    previous: Option<TokenKind>,
    /// The token before `previous`.
    previous2: Option<TokenKind>,
    previous_role: Role,
    /// Inside a `for` header (between `for` and its `{`): `:` is spaced.
    for_header: Option<usize>,
    /// The last token printed on the previous line.
    last_of_line: Option<TokenKind>,
    /// Inside an `import` item: spacing kept as written (`./path`).
    in_import: bool,
    /// The previous token is an attribute name (after `@`).
    attribute_name: bool,
    /// The previous token closed a function's parameter list.
    after_params: bool,
    /// The previous token closed a function's generic parameter list.
    after_fn_generics: bool,
    /// Indentation of the earliest line whose group this line closed.
    closed_base: Option<usize>,
}

impl Printer {
    /// The innermost open `{`, `(` or `[` (closure bars stay on one line).
    fn innermost(&self) -> Option<&Open> {
        self.stack.iter().rev().find(|open| !matches!(open.kind, TokenKind::Pipe))
    }

    fn newline(&mut self, count: usize) {
        while self.out.ends_with(' ') {
            self.out.pop();
        }
        for _ in 0..count {
            self.out.push('\n');
        }
        self.at_line_start = true;
        self.last_of_line = self.previous.clone();
    }

    /// Indentation of a line starting with `first` (`None`: a comment). A
    /// line is indented one level more than the line that opened the
    /// innermost open delimiter; a closing delimiter goes back to that line.
    fn indent_for(&self, first: Option<&TokenKind>) -> usize {
        self.indent_and_base(first).0
    }

    /// The line's indentation and the base for delimiters it opens: a
    /// continuation line opens blocks at its statement's level
    /// (`if a\n    || b {` keeps the body one level in from `if`).
    fn indent_and_base(&self, first: Option<&TokenKind>) -> (usize, usize) {
        let innermost = self.innermost();
        if let Some(kind) = first
            && matches!(kind, TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket)
        {
            let indent = innermost.map_or(0, |open| open.indent);
            return (indent, indent);
        }
        let indent = innermost.map_or(0, |open| open.indent + 1);
        // A statement continued on the next line (inside a block, not in a
        // bracket group): it starts with an operator, `.` or `?`, or the
        // previous line ended with a binary operator.
        let in_block = innermost.is_none_or(|open| matches!(open.kind, TokenKind::LBrace));
        if let Some(kind) = first
            && in_block
        {
            let after_operand = self.last_of_line.as_ref().is_some_and(ends_operand);
            let starts_continuation =
                matches!(kind, TokenKind::Dot | TokenKind::Question) || (is_binary_operator(kind) && after_operand);
            let previous_continues = self.last_of_line.as_ref().is_some_and(|kind| {
                (is_binary_operator(kind) && !matches!(kind, TokenKind::Pipe)) || matches!(kind, TokenKind::Return)
            });
            if starts_continuation || previous_continues {
                return (indent + 1, indent);
            }
        }
        (indent, indent)
    }

    /// Inside `[...]` that is an index or slice (not generic parameters).
    fn in_brackets(&self) -> bool {
        self.innermost()
            .is_some_and(|open| matches!(open.kind, TokenKind::LBracket) && !open.generics)
    }

    fn tight_braces(&self) -> bool {
        self.innermost().is_some_and(|open| open.tight)
    }

    fn space_before(&self, kind: &TokenKind, role: Role, adjacent: bool) -> bool {
        use TokenKind::*;
        let Some(previous) = &self.previous else { return false };
        if self.previous_role == Role::Prefix {
            // `- -x`, `* *p`: glued, the two would lex as another token.
            return matches!(previous, Minus | Star | StarStar) && matches!(kind, Minus | MinusMinus | Star | StarStar);
        }
        if self.previous_role == Role::ClosureOpen {
            return false;
        }
        // A result type after the parameter list: `) *u8`, `) [u8; 4]`, `) !`.
        if self.after_params && matches!(kind, LBracket | Bang | Star | StarStar | Ampersand) {
            return true;
        }
        if role == Role::ClosureClose {
            return false;
        }
        if self.in_import || self.innermost().is_some_and(|open| open.verbatim) {
            // Lists stay normalized; other spacing is kept as written.
            if matches!(previous, LParen | LBracket | LBrace) || matches!(kind, RParen | RBracket | RBrace | Comma | Semicolon) {
                return false;
            }
            return matches!(previous, Comma) || !adjacent;
        }
        if matches!(previous, LParen | LBracket | Dot | At | Hash | DotDot | DotDotEq | DotDotDot) {
            return false;
        }
        // A slice `v[a:b]`: no spaces around its colons.
        if matches!(previous, Colon) && self.in_brackets() {
            return false;
        }
        if matches!(previous, LBrace) && self.tight_braces() {
            return false;
        }
        match kind {
            Comma | Semicolon | RParen | RBracket | Dot | Question => return false,
            PlusPlus | MinusMinus if role != Role::Prefix => return false,
            DotDot | DotDotEq => return false,
            // In a `for` header, `for e : items` (spaced) binds the loop
            // variable; `for var i: i32 = 0;` annotates a type.
            Colon => return self.for_header == Some(self.stack.len()) && !adjacent,
            RBrace => return !matches!(previous, LBrace) && !self.tight_braces(),
            LParen => {
                return is_keyword_before_group(previous)
                    || !(is_word(previous) || matches!(previous, RParen | RBracket | Question | Bang));
            }
            LBracket => {
                return is_keyword_before_group(previous)
                    || !(is_word(previous) || matches!(previous, RParen | RBracket));
            }
            // `!` right after a name is the exclusive marker (`&x!`, `*T!`).
            Bang if adjacent && (is_word(previous) || matches!(previous, RParen | RBracket)) => {
                return false;
            }
            _ => {}
        }
        match previous {
            // `&&` and `||` are two lexer tokens written together.
            Ampersand if matches!(kind, Ampersand) && adjacent && role == Role::Plain => false,
            Pipe if matches!(kind, Pipe) && adjacent => false,
            _ => true,
        }
    }

    fn classify(&self, kind: &TokenKind, adjacent: bool) -> Role {
        use TokenKind::*;
        // A line after a block's `}` starts a statement.
        let operand_position = starts_operand(self.previous.as_ref())
            || (self.at_line_start && matches!(self.previous, Some(RBrace)));
        match kind {
            Pipe if self.stack.last().is_some_and(|open| open.kind == Pipe) => Role::ClosureClose,
            Pipe if operand_position && !(self.previous == Some(Pipe) && adjacent) => Role::ClosureOpen,
            // The second token of a binary `&&`.
            Ampersand
                if adjacent
                    && self.previous == Some(Ampersand)
                    && self.previous_role == Role::Plain
                    && self.previous2 != Some(Ampersand) =>
            {
                Role::Plain
            }
            Minus | Bang | Star | StarStar | Ampersand | PlusPlus | MinusMinus if operand_position => Role::Prefix,
            // The second `&` of `&&x` (a reference to a reference).
            Ampersand if self.previous_role == Role::Prefix && self.previous == Some(Ampersand) => Role::Prefix,
            // A result type after the parameter list: `) *u8`, `) &T`.
            Star | StarStar | Ampersand if self.after_params => Role::Prefix,
            _ => Role::Plain,
        }
    }

    fn token(&mut self, kind: TokenKind, text: &str, adjacent: bool) {
        use TokenKind::*;
        let role = self.classify(&kind, adjacent);
        if self.at_line_start {
            (self.line_indent, self.line_base) = self.indent_and_base(Some(&kind));
            self.closed_base = None;
            for _ in 0..self.line_indent {
                self.out.push_str(&self.indent_unit);
            }
            self.at_line_start = false;
        } else if if self.spacing { self.space_before(&kind, role, adjacent) } else { !adjacent } {
            self.out.push(' ');
        }
        self.out.push_str(text);
        let attribute_arguments = self.attribute_name;
        // A delimiter opened after this line closed an earlier line's group
        // belongs to that line; a block opened at statement level on a
        // continuation line belongs to the statement; anything else to
        // this line.
        let statement_level = self.innermost().is_none_or(|open| matches!(open.kind, LBrace));
        let brace_indent = self
            .closed_base
            .unwrap_or(if statement_level { self.line_base } else { self.line_indent });
        let group_indent = self.closed_base.unwrap_or(self.line_indent);
        let parameter_list = (self.previous.as_ref().is_some_and(is_word) && self.previous2 == Some(Fn))
            || self.previous == Some(Fn)
            || (self.previous == Some(RBracket) && self.after_fn_generics);
        let opens = |kind: TokenKind, tight: bool, indent: usize| Open {
            kind,
            indent,
            tight,
            verbatim: false,
            generics: false,
            params: false,
        };
        let mut closed_params = false;
        let mut closed_fn_generics = false;
        let declares_generics = matches!(self.previous, Some(Impl))
            || (self.previous.as_ref().is_some_and(is_word)
                && matches!(self.previous2, Some(Fn | Struct | Enum | Trait | Union | Type)));
        match kind {
            LBrace => {
                if self.for_header == Some(self.stack.len()) {
                    self.for_header = None;
                }
                let tight = matches!(self.previous, Some(Dot));
                self.stack.push(opens(LBrace, tight, brace_indent));
            }
            LParen if attribute_arguments => self.stack.push(Open {
                verbatim: true,
                ..opens(LParen, false, group_indent)
            }),
            LParen if parameter_list => self.stack.push(Open {
                params: true,
                ..opens(LParen, false, group_indent)
            }),
            LBracket if declares_generics => self.stack.push(Open {
                generics: true,
                ..opens(LBracket, false, group_indent)
            }),
            LParen | LBracket => self.stack.push(opens(kind.clone(), false, group_indent)),
            RBrace | RParen | RBracket => {
                let opener = match kind {
                    RBrace => LBrace,
                    RParen => LParen,
                    _ => LBracket,
                };
                while let Some(top) = self.stack.pop() {
                    if top.kind == opener {
                        if top.indent < self.line_indent {
                            self.closed_base = Some(self.closed_base.map_or(top.indent, |base| base.min(top.indent)));
                        }
                        closed_params = top.params;
                        closed_fn_generics = top.generics;
                        break;
                    }
                }
            }
            For => self.for_header = Some(self.stack.len()),
            Import => self.in_import = true,
            Semicolon => self.in_import = false,
            _ => {}
        }
        self.attribute_name = self.previous == Some(At) && is_word(&kind);
        self.after_params = closed_params;
        self.after_fn_generics = closed_fn_generics;
        match role {
            Role::ClosureOpen => self.stack.push(opens(Pipe, false, group_indent)),
            Role::ClosureClose => {
                self.stack.pop();
            }
            _ => {}
        }
        self.previous2 = self.previous.take();
        self.previous = Some(kind);
        self.previous_role = role;
    }

    /// A comment on its own line is indented like the token after it.
    fn comment(&mut self, text: &str, next: Option<&TokenKind>) {
        if self.at_line_start {
            let indent = match next {
                // A comment before `}` belongs to the block's body.
                Some(kind) if matches!(kind, TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket) => {
                    self.indent_for(None)
                }
                next => self.indent_for(next),
            };
            for _ in 0..indent {
                self.out.push_str(&self.indent_unit);
            }
            self.at_line_start = false;
        } else {
            self.out.push(' ');
        }
        self.out.push_str(text);
    }
}

/// A `required_breaks` entry that joins an element to the previous line.
const JOIN: usize = usize::MAX;

/// What a `{ ... }` encloses, which decides its line breaks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BraceKind {
    /// Statements (function, `if`, loop, `unsafe`, `@cfg`, closure and
    /// match-arm bodies): one statement per line.
    Block,
    /// `match` arms: one arm per line.
    Arms,
    /// Declaration members (`struct`/`enum`/`union` fields, `trait`/`impl`
    /// items): one member per line.
    Members,
    /// Struct literals, import lists and other braces: laid out as written.
    Inline,
}

/// Line breaks the layout requires regardless of the source: `breaks[i]`
/// is the number of line breaks element `i` must follow (1: a new line, 2:
/// after a blank line, [`JOIN`]: on the previous line). Statements, match
/// arms and declaration members each get their own line, block bodies are
/// indented between `{` and `}` lines, top-level items and the import block
/// are separated by blank lines, and `} else` stays together.
fn required_breaks(elements: &[Element]) -> Vec<usize> {
    use TokenKind::*;
    let tokens: Vec<(usize, &TokenKind)> = elements
        .iter()
        .enumerate()
        .filter_map(|(index, element)| match &element.piece {
            Piece::Token { kind, .. } => Some((index, kind)),
            Piece::Comment(_) => None,
        })
        .collect();
    let kind_at = |position: usize| tokens.get(position).map(|(_, kind)| *kind);
    // Matching partners (token positions) of every bracket.
    let mut partner = vec![usize::MAX; tokens.len()];
    let mut open: Vec<usize> = Vec::new();
    for (position, (_, kind)) in tokens.iter().enumerate() {
        match kind {
            LBrace | LParen | LBracket => open.push(position),
            RBrace | RParen | RBracket => {
                if let Some(opener) = open.pop() {
                    partner[opener] = position;
                    partner[position] = opener;
                }
            }
            _ => {}
        }
    }
    // The keyword that introduces a `{` at the same nesting level, searching
    // back to the start of its statement.
    let header = |position: usize| -> Option<&TokenKind> {
        let mut cursor = position;
        // A C-style `for` header has `;` between `for` and its `{`.
        let mut crossed_semicolon = false;
        while cursor > 0 {
            cursor -= 1;
            let kind = kind_at(cursor)?;
            match kind {
                RParen | RBracket if partner[cursor] != usize::MAX => cursor = partner[cursor],
                Semicolon => crossed_semicolon = true,
                LBrace | RBrace | LParen | LBracket | Comma => return None,
                For => return Some(kind),
                Fn | If | Else | Match | Impl | Struct | Enum | Union | Trait | Unsafe => {
                    return (!crossed_semicolon).then_some(kind);
                }
                _ => {}
            }
        }
        None
    };
    let mut brace_kind = vec![BraceKind::Inline; tokens.len()];
    // Positions inside a `for` header (`for var i = 0; i < n; i++ {`):
    // its `;` do not end statements.
    let mut in_for_header = vec![false; tokens.len()];
    for position in 0..tokens.len() {
        if !matches!(kind_at(position), Some(LBrace)) {
            continue;
        }
        let previous = position.checked_sub(1).and_then(kind_at);
        let kind = if matches!(previous, Some(Dot)) {
            BraceKind::Inline
        } else if matches!(previous, Some(Pipe)) {
            // A closure body.
            BraceKind::Block
        } else if matches!(previous, Some(RParen))
            && partner[position - 1] != usize::MAX
            && partner[position - 1] >= 2
            && matches!(kind_at(partner[position - 1] - 1), Some(Ident(name)) if name == "cfg")
            && matches!(kind_at(partner[position - 1] - 2), Some(At))
        {
            BraceKind::Block
        } else {
            match header(position) {
                Some(Match) => BraceKind::Arms,
                Some(Struct | Enum | Union | Trait | Impl) => BraceKind::Members,
                Some(For) => {
                    let mut cursor = position;
                    while cursor > 0 && !matches!(kind_at(cursor), Some(For)) {
                        in_for_header[cursor] = true;
                        cursor -= 1;
                    }
                    BraceKind::Block
                }
                Some(_) => BraceKind::Block,
                None => BraceKind::Inline,
            }
        };
        brace_kind[position] = kind;
    }
    let mut breaks = vec![0usize; elements.len()];
    let break_before = |position: usize, breaks: &mut Vec<usize>| {
        if let Some((index, _)) = tokens.get(position) {
            breaks[*index] = breaks[*index].max(1);
        }
    };
    let blank_before = |position: usize, breaks: &mut Vec<usize>| {
        if let Some((index, _)) = tokens.get(position) {
            breaks[*index] = 2;
        }
    };
    // The statement starting at `position` is an import (`import`,
    // `pub import`, after attributes such as `@cfg(...)`).
    let is_import = |mut position: usize| {
        while matches!(kind_at(position), Some(At)) {
            position += 2;
            if matches!(kind_at(position), Some(LParen)) && partner[position] != usize::MAX {
                position = partner[position] + 1;
            }
        }
        matches!(kind_at(position), Some(Import))
            || (matches!(kind_at(position), Some(Pub)) && matches!(kind_at(position + 1), Some(Import)))
    };
    let mut statement_start = 0usize;
    // Innermost enclosing bracket of every token.
    let mut enclosing: Vec<usize> = Vec::new();
    for position in 0..tokens.len() {
        let kind = kind_at(position).expect("token");
        let context = enclosing.last().map(|&opener| brace_kind[opener]);
        let in_braces = enclosing.last().is_some_and(|&opener| matches!(kind_at(opener), Some(LBrace)));
        let top_level = enclosing.is_empty();
        match kind {
            LBrace => {
                let empty = partner[position] == position + 1;
                if brace_kind[position] != BraceKind::Inline && !empty {
                    break_before(position + 1, &mut breaks);
                    break_before(partner[position], &mut breaks);
                }
                enclosing.push(position);
            }
            LParen | LBracket => enclosing.push(position),
            RParen | RBracket => {
                enclosing.pop();
            }
            RBrace => {
                enclosing.pop();
                let opener = partner[position];
                let closes_block = opener != usize::MAX && brace_kind[opener] != BraceKind::Inline;
                let parent = enclosing.last().map(|&opener| brace_kind[opener]);
                let statement_level = enclosing.is_empty()
                    || matches!(parent, Some(BraceKind::Block | BraceKind::Members | BraceKind::Arms));
                let next = kind_at(position + 1);
                // `} else` stays on one line (unless a comment is between).
                if closes_block
                    && matches!(next, Some(Else))
                    && let Some((index, _)) = tokens.get(position + 1)
                    && *index == tokens[position].0 + 1
                {
                    breaks[*index] = JOIN;
                }
                // `});`, `},` and `}.method()` continue the line.
                if closes_block
                    && statement_level
                    && !matches!(next, None | Some(Else | Semicolon | Comma | RParen | RBracket | Dot | Question | RBrace))
                {
                    if enclosing.is_empty() {
                        blank_before(position + 1, &mut breaks);
                    } else {
                        break_before(position + 1, &mut breaks);
                    }
                }
                if enclosing.is_empty() && closes_block {
                    statement_start = position + 1;
                }
            }
            Semicolon if !in_for_header[position] => {
                let statement =
                    top_level || (matches!(context, Some(BraceKind::Block | BraceKind::Members)) && in_braces);
                if statement && !matches!(kind_at(position + 1), None | Some(RBrace)) {
                    // The import block ends with a blank line.
                    if top_level && is_import(statement_start) && !is_import(position + 1) {
                        blank_before(position + 1, &mut breaks);
                    } else {
                        break_before(position + 1, &mut breaks);
                    }
                }
                if top_level {
                    statement_start = position + 1;
                }
            }
            Comma => {
                let member = matches!(context, Some(BraceKind::Arms | BraceKind::Members)) && in_braces;
                if member && !matches!(kind_at(position + 1), None | Some(RBrace)) {
                    break_before(position + 1, &mut breaks);
                }
            }
            _ => {}
        }
    }
    // A blank line before an item goes above the comments on their own
    // lines that introduce it.
    for index in 0..elements.len() {
        if breaks[index] != 2 {
            continue;
        }
        let mut first = index;
        while first > 0
            && matches!(elements[first - 1].piece, Piece::Comment(_))
            && elements[first - 1].newlines > 0
        {
            first -= 1;
        }
        if first != index {
            breaks[index] = 1;
            breaks[first] = 2;
        }
    }
    breaks
}

fn layout(elements: &[Element], options: &FormatOptions) -> String {
    let required: Vec<usize> = required_breaks(elements)
        .into_iter()
        .map(|required| match required {
            JOIN if !options.break_blocks => 0,
            2 if !options.separate_items => usize::from(options.break_blocks),
            1 if !options.break_blocks => 0,
            other => other,
        })
        .collect();
    let mut printer = Printer {
        out: String::new(),
        indent_unit: options.indent_unit(),
        spacing: options.spacing,
        stack: Vec::new(),
        line_indent: 0,
        line_base: 0,
        at_line_start: true,
        previous: None,
        previous2: None,
        previous_role: Role::Plain,
        for_header: None,
        last_of_line: None,
        in_import: false,
        attribute_name: false,
        after_params: false,
        after_fn_generics: false,
        closed_base: None,
    };
    let mut first = true;
    let mut after_comment_line = false;
    for (index, element) in elements.iter().enumerate() {
        let mut breaks = element.newlines;
        if required[index] == JOIN {
            breaks = 0;
        } else {
            breaks = breaks.max(required[index]);
        }
        if after_comment_line {
            // A `//` comment ends its line.
            breaks = breaks.max(1);
        }
        if first {
            breaks = 0;
        } else if breaks > 0 {
            // At most `max_blank_lines` blank lines, none after `{` or
            // before `}`.
            breaks = breaks.min(options.max_blank_lines + 1);
            let after_open = matches!(printer.previous, Some(TokenKind::LBrace)) && !after_comment_line;
            let before_close = matches!(element.piece, Piece::Token { kind: TokenKind::RBrace, .. });
            if after_open || before_close {
                breaks = 1;
            }
        }
        if breaks > 0 {
            printer.newline(breaks);
        }
        match &element.piece {
            Piece::Token { kind, text } => {
                printer.token(kind.clone(), text, element.adjacent);
                after_comment_line = false;
            }
            Piece::Comment(text) => {
                let next = elements[index + 1..].iter().find_map(|next| match &next.piece {
                    Piece::Token { kind, .. } => Some(kind),
                    Piece::Comment(_) => None,
                });
                printer.comment(text, next);
                after_comment_line = true;
            }
        }
        first = false;
    }
    while printer.out.ends_with(' ') || printer.out.ends_with('\n') {
        printer.out.pop();
    }
    if !printer.out.is_empty() {
        printer.out.push('\n');
    }
    printer.out
}

/// The canonical layout of `source`, or why it cannot be formatted (a
/// lexical error). Formatting never changes tokens or comments.
#[cfg(test)]
pub fn format_source(source: &str) -> Result<String, FormatError> {
    format_source_with(source, &FormatOptions::default())
}

/// `format_source` with the switches of `options`.
pub fn format_source_with(source: &str, options: &FormatOptions) -> Result<String, FormatError> {
    let tokens = tokens_of(source)?;
    let input = elements(source, &tokens);
    let formatted = layout(&input, options);
    // Safety net: the same tokens and comments, in the same order.
    let output = elements(&formatted, &tokens_of(&formatted)?);
    let same = input.len() == output.len()
        && input.iter().zip(&output).all(|(before, after)| match (&before.piece, &after.piece) {
            (Piece::Token { text: a, .. }, Piece::Token { text: b, .. }) => a == b,
            (Piece::Comment(a), Piece::Comment(b)) => a == b,
            _ => false,
        });
    if !same {
        return Err(FormatError {
            line: 1,
            column: 1,
            message: "internal formatter error: the layout would change the program; please report it".to_string(),
        });
    }
    Ok(formatted)
}

#[cfg(test)]
mod tests {
    use super::format_source;

    fn format(source: &str) -> String {
        let formatted = format_source(source).expect("formats");
        assert_eq!(format_source(&formatted).expect("formats again"), formatted, "idempotent");
        formatted
    }

    #[test]
    fn options_select_what_is_formatted() {
        use super::{FormatOptions, format_source_with};
        let source = "import std.io;\nstruct P{x:i32}\nfn f(a:i32)i32{ret a+1;}\n\n\n\nfn g() void {\n    h();\n}\n";
        let with = |options: FormatOptions| {
            let formatted = format_source_with(source, &options).expect("formats");
            assert_eq!(format_source_with(&formatted, &options).expect("again"), formatted, "idempotent");
            formatted
        };
        assert_eq!(
            with(FormatOptions { indent_width: 2, ..Default::default() }),
            "import std.io;\n\nstruct P {\n  x: i32\n}\n\nfn f(a: i32) i32 {\n  ret a + 1;\n}\n\nfn g() void {\n  h();\n}\n"
        );
        assert!(with(FormatOptions { use_tabs: true, ..Default::default() }).contains("\n\tret a + 1;\n"));
        assert!(with(FormatOptions { spacing: false, ..Default::default() }).contains("fn f(a:i32)i32{\n    ret a+1;\n}"));
        assert_eq!(
            with(FormatOptions { break_blocks: false, separate_items: false, ..Default::default() }),
            "import std.io;\nstruct P { x: i32 }\nfn f(a: i32) i32 { ret a + 1; }\n\nfn g() void {\n    h();\n}\n"
        );
        assert!(with(FormatOptions { max_blank_lines: 3, separate_items: false, ..Default::default() })
            .contains("}\n\n\n\nfn g()"));
        assert_eq!(with(FormatOptions::default()), super::format_source(source).unwrap());
    }

    #[test]
    fn indents_blocks_and_spaces_operators() {
        assert_eq!(
            format("fn main()i32{\nvar x:i32=1+2*3;\nif x>3{x+=1;}\n   ret x;\n}"),
            "fn main() i32 {\n    var x: i32 = 1 + 2 * 3;\n    if x > 3 {\n        x += 1;\n    }\n    ret x;\n}\n"
        );
    }

    #[test]
    fn keeps_comments_and_limits_blank_lines() {
        assert_eq!(
            format("// header\n\n\n\nfn f() void {\n\n    // inside\n    g(); // trailing\n\n}\n\n\n"),
            "// header\n\nfn f() void {\n    // inside\n    g(); // trailing\n}\n"
        );
    }

    #[test]
    fn prefix_operators_references_and_ranges() {
        assert_eq!(
            format("fn f(a:&str!,p:*u8)void{var y=-a;var r=&x!;for i : 0..n{z=!b&&c||d;}ret *p;}"),
            "fn f(a: &str!, p: *u8) void {\n    var y = -a;\n    var r = &x!;\n    for i : 0..n {\n        z = !b && c || d;\n    }\n    ret *p;\n}\n"
        );
    }

    #[test]
    fn calls_generics_indexing_closures_and_attributes() {
        assert_eq!(
            format("@derive( Copy )\nstruct P{x:i32,}\nfn id[T](x:T)T{ret x;}\nfn main()void{var a=id[i32](v[0]);var c=|x|x+1;var d=|| 2;f( a , b );}"),
            "@derive(Copy)\nstruct P {\n    x: i32,\n}\n\nfn id[T](x: T) T {\n    ret x;\n}\n\nfn main() void {\n    var a = id[i32](v[0]);\n    var c = |x| x + 1;\n    var d = || 2;\n    f(a, b);\n}\n"
        );
    }

    #[test]
    fn continuation_lines_and_groups() {
        assert_eq!(
            format("fn f() i32 {\nret call(a,\nb) +\nother;\n}\n"),
            "fn f() i32 {\n    ret call(a,\n        b) +\n        other;\n}\n"
        );
    }

    #[test]
    fn match_arms_and_strings_are_kept() {
        assert_eq!(
            format("fn f(x:i32)str{ret match x{0:\"a  b\",_:`raw\n  text`,};}"),
            "fn f(x: i32) str {\n    ret match x {\n        0: \"a  b\",\n        _: `raw\n  text`,\n    };\n}\n"
        );
    }

    #[test]
    fn imports_slices_result_types_and_nested_blocks() {
        assert_eq!(
            format("import std.ffi.{ CString, c_int };\nfn f(v:&T) &K {\nret g(match x {\n0: v[a:b],\n_: v[::-1],\n});\n}\nfn p() *u8 { ret 0; }"),
            "import std.ffi.{CString, c_int};\n\nfn f(v: &T) &K {\n    ret g(match x {\n        0: v[a:b],\n        _: v[::-1],\n    });\n}\n\nfn p() *u8 {\n    ret 0;\n}\n"
        );
        assert_eq!(
            format("fn f() bool {\nif (a &&\nb) { ret x[(1 + 2) as isize:n]; }\nret c\n|| d;\n}"),
            "fn f() bool {\n    if (a &&\n        b) {\n        ret x[(1 + 2) as isize:n];\n    }\n    ret c\n        || d;\n}\n"
        );
        assert_eq!(
            format("pub import ./array.Array;\n@attr(key=T, b = 2)\nfn f() void {\nif (x) &&y { g(); }\nif c { }\n*((p + 1) as **u8!) = 0;\n}"),
            "pub import ./array.Array;\n\n@attr(key=T, b = 2)\nfn f() void {\n    if (x) && y {\n        g();\n    }\n    if c {}\n    *((p + 1) as **u8!) = 0;\n}\n"
        );
        assert_eq!(
            format("fn long(a: i32,\nb: i32) i32 {\nret a;\n}"),
            "fn long(a: i32,\n    b: i32) i32 {\n    ret a;\n}\n"
        );
        assert_eq!(
            format("struct M[K:Hash+Eq,V]{k:K,}\nimpl[T:Show] Show for B[T]{}\nfn f[T:Bound](x:T)T{ret x[1:2];}"),
            "struct M[K: Hash + Eq, V] {\n    k: K,\n}\n\nimpl[T: Show] Show for B[T] {}\n\nfn f[T: Bound](x: T) T {\n    ret x[1:2];\n}\n"
        );
        assert_eq!(
            format("fn f() void {\nif a\n|| b {\ng();\n}\n}"),
            "fn f() void {\n    if a\n        || b {\n        g();\n    }\n}\n"
        );
    }

    #[test]
    fn review_cases() {
        assert_eq!(
            format("fn f() void { var a = - -1; var j = * *p; var k = * **p; var m = a - - -b; var c = a&&&b; }"),
            "fn f() void {\n    var a = - -1;\n    var j = * *p;\n    var k = * **p;\n    var m = a - - -b;\n    var c = a && &b;\n}\n"
        );
        assert_eq!(
            format("fn f()*u8{ret p;}\nfn g()&T{ret t;}\nfn h() [u8; 4] { ret a; }\nfn n()!{}\nfn m[T](x:T)**u8{ret (a) * b;}"),
            "fn f() *u8 {\n    ret p;\n}\n\nfn g() &T {\n    ret t;\n}\n\nfn h() [u8; 4] {\n    ret a;\n}\n\nfn n() ! {}\n\nfn m[T](x: T) **u8 {\n    ret (a) * b;\n}\n"
        );
        assert_eq!(
            format("fn f() void { for var i: i32 = 0; i < n; i++ {} for x : xs.map(|p: P| p.x) {} for y : [P { x: 1 }] {} }"),
            "fn f() void {\n    for var i: i32 = 0; i < n; i++ {}\n    for x : xs.map(|p: P| p.x) {}\n    for y : [P { x: 1 }] {}\n}\n"
        );
        assert_eq!(
            format("fn f() i32 {\nvar v = items\n.map(|x| {\nret x;\n})\n.sum();\nret a +\n// why\nb;\n}"),
            "fn f() i32 {\n    var v = items\n        .map(|x| {\n            ret x;\n        })\n        .sum();\n    ret a +\n        // why\n        b;\n}\n"
        );
    }

    #[test]
    fn lexical_errors_are_reported() {
        assert!(format_source("fn f() { \"unterminated }").is_err());
    }
}
