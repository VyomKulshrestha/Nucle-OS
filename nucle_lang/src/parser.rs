//! Recursive-descent parser for NucleScript.

use crate::ast::*;
use crate::lexer::{Token, TokenKind};
use std::fmt;

/// How deep expressions, blocks and types may be nested in one another.
///
/// Every pass over a program calls itself once or more for each level, so
/// without a limit a deep enough program overflows the stack, which ends the
/// process: the compiler's, or a language server's. The limit leaves each of
/// them room in the smallest stack they get, 1 MB in a browser. The functions
/// here that are marked `#[inline(never)]` are kept apart for the same reason:
/// inlined, each would add its variables to every level.
///
/// A build without optimisations keeps every value a function ever handles on
/// the stack for as long as the function runs, and an expression is some 300
/// bytes. So those on the way from one level to the next give back boxes, and
/// leave it to others to make an expression or a declaration, `expr_of` and the
/// like, which have returned before it goes any deeper. `tests/nesting.rs`
/// holds such a build to the 1 MB as well.
pub const MAX_NESTING: usize = 128;

/// The same with operators that pile up on one expression counted too, as in
/// `!!a` or `x??`. The terms of `a && b && c` are a list and count for nothing.
pub const MAX_HEIGHT: usize = 256;

/// The most errors [`Parser::parse_or_errors`] gives back.
pub const MAX_ERRORS: usize = 20;

/// The words a declaration or a statement can start with.
const STARTS: [&str; 17] = [
    "import", "pool", "strand", "seq", "let", "fn", "enum", "store", "retrieve", "delete", "assert", "decode", "simulate", "pipeline", "if", "for", "test",
];

/// What a function of the parser gives back. The error is in a box, since a
/// function has room on the stack for the result of every call in it.
type Parsed<T> = Result<T, Box<ParseError>>;

pub struct Parser {
    tokens: Vec<Token>,
    index: usize,
    /// The errors so far, for a parser that goes on after one.
    found: Option<Vec<ParseError>>,
    /// Set while the parser backs out of every block it is in, to go on at a
    /// declaration that belongs to none of them, or to stop.
    leaving: bool,
    /// How many expressions, blocks' declarations and types the parser is
    /// inside of.
    depth: usize,
    /// The height of the tallest one finished in the innermost of them, for
    /// [`MAX_HEIGHT`].
    tallest: usize,
    /// The enclosing function's type parameter names, active only while
    /// parsing that one function's params/return type/body (set in
    /// `parse_function_decl` right after `<...>`, cleared when it
    /// returns). Consulted by `parse_type_expr`'s `Pool<...>` branch to
    /// tell a type parameter (`Pool<T>`) apart from a concrete profile
    /// name (`Pool<Illumina>`). Functions can't nest in this grammar, so
    /// a single field is enough -- no save/restore stack needed.
    type_params_in_scope: Vec<String>,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, index: 0, found: None, leaving: false, depth: 0, tallest: 0, type_params_in_scope: Vec::new() }
    }

    pub fn parse_program(&mut self) -> Result<Program, ParseError> {
        self.program().map_err(|error| *error)
    }

    fn program(&mut self) -> Parsed<Program> {
        let mut declarations = Vec::new();
        while !self.is_eof() {
            if self.consume_comma() {
                continue;
            }
            self.declaration_into(&mut declarations, false)?;
        }
        Ok(Program { declarations })
    }

    /// The program, or everything in it that does not parse, up to
    /// [`MAX_ERRORS`]: after an error the parser goes on at what looks like the
    /// next declaration. The first error is the one `parse_program` gives.
    pub fn parse_or_errors(mut self) -> Result<Program, Vec<ParseError>> {
        self.found = Some(Vec::new());
        let program = self.parse_program();
        let found = self.found.take().unwrap_or_default();
        match program {
            Ok(program) if found.is_empty() => Ok(program),
            Err(error) if found.is_empty() => Err(vec![error]),
            _ => Err(found),
        }
    }

    /// Parses one more declaration of the program or, `in_block`, of a block.
    fn declaration_into(&mut self, block: &mut Vec<Declaration>, in_block: bool) -> Parsed<()> {
        let start = self.index;
        let nesting = (self.depth, self.tallest);
        match self.parse_declaration() {
            Ok(declaration) => {
                add(block, declaration);
                Ok(())
            }
            Err(error) => self.go_on(error, start, nesting, in_block),
        }
    }

    /// Keeps `error`, which the declaration at `start` has, and moves on to the
    /// next one: a line that starts no further to the right, with every brace
    /// opened since closed again. A block ends at its `}`, and also where a
    /// line at the very left starts a declaration though the block's own are
    /// indented: its `}` is missing.
    #[cold]
    #[inline(never)]
    fn go_on(&mut self, error: Box<ParseError>, start: usize, nesting: (usize, usize), in_block: bool) -> Parsed<()> {
        let Some(found) = &mut self.found else { return Err(error) };
        (self.depth, self.tallest) = nesting;
        if self.leaving {
            self.leaving = in_block;
            return if in_block { Err(error) } else { Ok(()) };
        }
        found.push((*error).clone());
        let full = found.len() == MAX_ERRORS;
        let end = self.tokens.len() - 1;
        let first_on_line = |at: usize| at == 0 || self.tokens[at - 1].line < self.tokens[at].line;
        let first = (0..=start).rev().find(|&at| first_on_line(at)).unwrap_or(start);
        let left = self.tokens[first].column;
        let mut open = 0usize;
        let mut at = start;
        while at < end && !full {
            let token = &self.tokens[at];
            if at > start && token.line >= error.line && first_on_line(at) {
                let starts = match &token.kind {
                    TokenKind::DocComment(_) => true,
                    TokenKind::Ident(word) => STARTS.contains(&word.as_str()),
                    _ => false,
                };
                if token.column == 1 && starts && (!in_block || left > 1) {
                    self.leaving = in_block;
                    break;
                }
                if open == 0 && token.column <= left && token.kind != TokenKind::RBrace {
                    break;
                }
            }
            match token.kind {
                TokenKind::LBrace => open += 1,
                TokenKind::RBrace if open > 0 => open -= 1,
                TokenKind::RBrace if in_block => break,
                _ => {}
            }
            at += 1;
        }
        self.index = if full { end } else { at };
        if self.index == end {
            self.leaving = in_block;
        }
        if self.leaving { Err(error) } else { Ok(()) }
    }

    /// Steps into an expression, a declaration or a type. What it gives back
    /// is for [`Parser::leave`].
    fn enter(&mut self) -> Parsed<usize> {
        if self.depth >= MAX_NESTING {
            return Err(self.too_deep());
        }
        self.depth += 1;
        Ok(std::mem::take(&mut self.tallest))
    }

    fn leave(&mut self, tallest_before: usize) {
        self.depth -= 1;
        self.tallest = tallest_before.max(self.tallest + 1);
    }

    /// Puts one more operator around what has just been parsed.
    fn link(&mut self) -> Parsed<()> {
        self.tallest += 1;
        if self.depth + self.tallest > MAX_HEIGHT {
            return Err(self.error_here(format!("there are more than {MAX_HEIGHT} operators and levels of nesting on top of one expression here; split this up")));
        }
        Ok(())
    }

    #[cold]
    fn too_deep(&self) -> Box<ParseError> {
        self.error_here(format!(
            "this is nested more than {MAX_NESTING} deep, where a closure counts twice, for itself and for the statement in it; give a part of it a name with `let`, or put it in a function"
        ))
    }

    fn parse_declaration(&mut self) -> Parsed<Box<Declaration>> {
        let around = self.enter()?;
        let declaration = self.parse_declaration_here();
        self.leave(around);
        declaration
    }

    #[inline(never)]
    fn parse_declaration_here(&mut self) -> Parsed<Box<Declaration>> {
        // `///` doc comments immediately preceding a declaration attach to
        // it (see `ast::PoolDecl::doc`'s doc comment) -- only `pool`/
        // `strand`/`seq`/`fn`/`pipeline` have somewhere to put one. Every
        // other declaration kind rejects a leading doc comment outright
        // (`reject_doc_comment` below) rather than silently discarding
        // it, so a `///` in the wrong place is a clear mistake to fix,
        // not documentation that quietly went nowhere.
        let doc = self.consume_doc_comment();
        if self.check_ident("import") {
            self.reject_doc_comment(&doc, "import")?;
            self.declared(Self::parse_import, Declaration::Import)
        } else if self.check_ident("pool") {
            self.declared(|parser| parser.parse_pool(doc), Declaration::Pool)
        } else if self.check_ident("strand") {
            self.declared(|parser| parser.parse_strand(doc), Declaration::Strand)
        } else if self.check_ident("seq") {
            self.declared(|parser| parser.parse_sequence_decl(doc), Declaration::Sequence)
        } else if self.check_ident("let") {
            self.parse_let_decl(doc)
        } else if self.check_ident("fn") {
            self.parse_function_decl(doc).map(|func| declaration_of(|| Declaration::Function(*func)))
        } else if self.check_ident("enum") {
            self.declared(|parser| parser.parse_enum_decl(doc), Declaration::Enum)
        } else if self.check_ident("store") || self.check_ident("simulate") {
            self.reject_doc_comment(&doc, "store")?;
            self.declared(Self::parse_store, |op| Declaration::Operation(Operation::Store(op)))
        } else if self.check_ident("retrieve") {
            self.reject_doc_comment(&doc, "retrieve")?;
            self.declared(Self::parse_retrieve, |op| Declaration::Operation(Operation::Retrieve(op)))
        } else if self.check_ident("delete") {
            self.reject_doc_comment(&doc, "delete")?;
            self.declared(Self::parse_delete, |op| Declaration::Operation(Operation::Delete(op)))
        } else if self.check_ident("assert") {
            self.reject_doc_comment(&doc, "assert")?;
            self.parse_assert()
        } else if self.check_ident("decode") {
            self.reject_doc_comment(&doc, "decode")?;
            self.declared(Self::parse_decode, |op| Declaration::Operation(Operation::Decode(op)))
        } else if self.check_ident("pipeline") {
            self.declared(|parser| parser.parse_pipeline(doc), Declaration::Pipeline)
        } else if self.check_ident("if") {
            self.reject_doc_comment(&doc, "if")?;
            self.parse_if()
        } else if self.check_ident("for") {
            self.reject_doc_comment(&doc, "for")?;
            self.parse_for()
        } else if self.check_ident("test") {
            self.reject_doc_comment(&doc, "test")?;
            self.parse_test()
        } else if doc.is_some() {
            Err(self.error_here("expected a documentable declaration (pool, strand, seq, fn, enum, or pipeline) after a doc comment"))
        } else {
            Err(self.error_here("expected declaration: import, pool, strand, seq, let, fn, enum, store, retrieve, delete, assert, decode, simulate, pipeline, if, for, or test"))
        }
    }

    /// A declaration that has no others in it, nor an expression.
    #[inline(never)]
    fn declared<T>(&mut self, parse: impl FnOnce(&mut Self) -> Parsed<T>, make: impl FnOnce(T) -> Declaration) -> Parsed<Box<Declaration>> {
        parse(self).map(|declared| Box::new(make(declared)))
    }

    /// Doc comments only attach to `pool`/`strand`/`seq`/`fn`/`enum`/
    /// `pipeline` (see `ast::PoolDecl::doc`) -- a `///` immediately before
    /// anything else is rejected here rather than silently dropped, so it
    /// reads as a mistake to fix, not documentation that quietly went
    /// nowhere. `let` is handled separately (see `parse_let_decl`) since
    /// it can desugar to a documentable `SequenceDecl` depending on which
    /// form is written.
    fn reject_doc_comment(&self, doc: &Option<String>, keyword: &str) -> Parsed<()> {
        if doc.is_some() {
            Err(self.error_here(format!(
                "doc comments can only precede pool/strand/seq/fn/enum/pipeline declarations, not '{}'",
                keyword
            )))
        } else {
            Ok(())
        }
    }

    /// Accumulates every consecutive `///` line into one `\n`-joined doc
    /// string, or `None` if the next token isn't a doc comment at all.
    fn consume_doc_comment(&mut self) -> Option<String> {
        let mut lines = Vec::new();
        while let TokenKind::DocComment(text) = &self.peek().kind {
            lines.push(text.clone());
            self.advance();
        }
        if lines.is_empty() {
            None
        } else {
            Some(lines.join("\n"))
        }
    }

    /// `assert` Expr (`,` StringLiteral)?
    #[inline(never)]
    fn parse_assert(&mut self) -> Parsed<Box<Declaration>> {
        let start = self.start_span();
        self.expect_ident_text("assert")?;
        let condition = self.parse_expr()?;
        let message = if self.consume_comma() { Some(self.expect_string("assertion message")?) } else { None };
        Ok(assert_of(condition, message, self.span_since(start)))
    }

    /// `test` StringLiteral `{` <declaration>* `}`
    #[inline(never)]
    fn parse_test(&mut self) -> Parsed<Box<Declaration>> {
        let start = self.start_span();
        self.expect_ident_text("test")?;
        let name = self.expect_string("test description")?;
        self.expect(TokenKind::LBrace, "'{' to start test body")?;
        let body = self.parse_declaration_block()?;
        self.expect(TokenKind::RBrace, "'}' to end test body")?;
        let span = self.span_since(start);
        Ok(declaration_of(|| Declaration::Test(TestDecl { name, body, span })))
    }

    /// `if` <expr> `{` <declaration>* `}` (`else` `{` <declaration>* `}`)?
    #[inline(never)]
    fn parse_if(&mut self) -> Parsed<Box<Declaration>> {
        let start = self.start_span();
        self.expect_ident_text("if")?;
        let condition = self.parse_expr()?;
        self.expect(TokenKind::LBrace, "'{' to start if body")?;
        let then_branch = self.parse_declaration_block()?;
        self.expect(TokenKind::RBrace, "'}' to end if body")?;

        let else_branch = if self.check_ident("else") {
            self.advance();
            self.expect(TokenKind::LBrace, "'{' to start else body")?;
            let declarations = self.parse_declaration_block()?;
            self.expect(TokenKind::RBrace, "'}' to end else body")?;
            Some(declarations)
        } else {
            None
        };

        Ok(if_of(condition, then_branch, else_branch, self.span_since(start)))
    }

    /// `for` Identifier `in` `[` (Identifier | StringLiteral) (',' ...)* `]` `{` <declaration>* `}`
    #[inline(never)]
    fn parse_for(&mut self) -> Parsed<Box<Declaration>> {
        let start = self.start_span();
        self.expect_ident_text("for")?;
        let binding = self.expect_ident_any("loop binding name")?;
        self.expect_ident_text("in")?;
        // `files of <pool>`: the files a pool holds when the loop runs.
        // A pool that happens to be called `files` still unrolls, since
        // only `files of` starts the run-time form.
        let files_of = if self.check_ident("files") && self.check_ident_ahead(1, "of") {
            self.advance();
            self.advance();
            Some(self.expect_ident_any("pool name after 'files of'")?)
        } else {
            None
        };
        let (items, literal_items) = if files_of.is_some() {
            (Vec::new(), Vec::new())
        } else {
            self.parse_ident_or_string_list()?.into_iter().unzip()
        };
        self.expect(TokenKind::LBrace, "'{' to start for body")?;
        let body = self.parse_declaration_block()?;
        self.expect(TokenKind::RBrace, "'}' to end for body")?;
        let span = self.span_since(start);
        Ok(declaration_of(|| Declaration::For(ForDecl { binding, items, literal_items, body, files_of, span })))
    }

    /// Shared by `if`/`for`/function bodies: zero or more declarations up
    /// to (but not consuming) the closing `}`, skipping stray commas the
    /// same way `parse_program`/`parse_function_decl` already do.
    fn parse_declaration_block(&mut self) -> Parsed<Vec<Declaration>> {
        let mut declarations = Vec::new();
        while !self.closes() {
            if self.consume_comma() {
                continue;
            }
            self.declaration_into(&mut declarations, true)?;
        }
        Ok(declarations)
    }

    /// `[` (Identifier | StringLiteral) (',' ...)* `]` or a single bare
    /// item -- mirrors `parse_string_list`'s "bracketed list or singleton"
    /// shape but also accepts identifiers (e.g. pool names), collapsing
    /// both into `String` per `ForDecl::items`.
    fn parse_ident_or_string_list(&mut self) -> Parsed<Vec<(String, bool)>> {
        let parse_item = |p: &mut Self| -> Parsed<(String, bool)> {
            if p.check(TokenKind::String(String::new())) {
                Ok((p.expect_string("for-loop item")?, true))
            } else {
                Ok((p.expect_ident_any("for-loop item")?, false))
            }
        };
        if !self.check(TokenKind::LBracket) {
            return Ok(vec![parse_item(self)?]);
        }
        self.expect(TokenKind::LBracket, "'[' to start item list")?;
        let mut values = Vec::new();
        while !self.check(TokenKind::RBracket) {
            values.push(parse_item(self)?);
            if !self.consume_comma() && !self.check(TokenKind::RBracket) {
                return Err(self.missing_at(self.index, "expected ',' or ']' in item list"));
            }
        }
        self.expect(TokenKind::RBracket, "']' after item list")?;
        Ok(values)
    }

    #[inline(never)]
    fn parse_function_decl(&mut self, doc: Option<String>) -> Parsed<Box<FunctionDecl>> {
        let start = self.start_span();
        self.expect_ident_text("fn")?;
        let name = self.expect_ident_any("function name")?;

        // `fn name<T, U>(...)` -- optional type-parameter list, usable
        // only as `Pool<T>`'s state slot (see `PoolState::Var`). Scoped
        // for the rest of this function's params/return type/body;
        // cleared unconditionally before returning below, including on
        // every early-return error path, since a stale scope would leak
        // into whatever's parsed next.
        let type_params = if self.check(TokenKind::Lt) {
            self.advance();
            let mut names = Vec::new();
            while !self.check(TokenKind::Gt) {
                names.push(self.expect_ident_any("type parameter name")?);
                if !self.consume_comma() && !self.check(TokenKind::Gt) {
                    return Err(self.missing_at(self.index, "expected ',' or '>' in type parameter list"));
                }
            }
            self.expect(TokenKind::Gt, "'>' after type parameter list")?;
            names
        } else {
            Vec::new()
        };
        // A named `fn` can itself be declared nested inside another
        // function's (or a closure's) body -- merge with whatever the
        // outer scope already had rather than clobbering it, the same
        // fix `parse_closure_expr` needs for the identical reason.
        let outer_type_params = self.type_params_in_scope.clone();
        let mut merged_type_params = outer_type_params.clone();
        merged_type_params.extend(type_params.iter().cloned());
        self.type_params_in_scope = merged_type_params;

        let result = self.parse_function_decl_rest(start, name, type_params, doc);
        self.type_params_in_scope = outer_type_params;
        result
    }

    #[inline(never)]
    fn parse_function_decl_rest(
        &mut self,
        start: (usize, usize),
        name: String,
        type_params: Vec<String>,
        doc: Option<String>,
    ) -> Parsed<Box<FunctionDecl>> {
        self.expect(TokenKind::LParen, "'(' after function name")?;
        let mut params = Vec::new();
        while !self.check(TokenKind::RParen) {
            let param_name = self.expect_ident_any("parameter name")?;
            self.expect(TokenKind::Colon, "':' after parameter name")?;
            let ty = self.parse_type_expr()?;
            params.push(FnParam { name: param_name, ty });
            if !self.consume_comma() && !self.check(TokenKind::RParen) {
                return Err(self.missing_at(self.index, "expected ',' or ')' in parameter list"));
            }
        }
        self.expect(TokenKind::RParen, "')' after parameter list")?;

        // Return type must be given explicitly with `->` or `returns` —
        // a function that truly has no return value still writes
        // `returns Void` (see docs/examples/failures/), rather than
        // silently defaulting, so a return-type typo can't compile.
        let return_type = if self.check(TokenKind::Arrow) || self.check_ident("returns") {
            self.advance();
            self.parse_type_expr()?
        } else {
            return Err(self.error_here(format!(
                "expected '->' or 'returns' followed by a return type after parameters of function '{}'",
                name
            )));
        };

        self.expect(TokenKind::LBrace, "'{' to start function body")?;
        let mut body = Vec::new();
        while !self.closes() {
            if self.consume_comma() {
                continue;
            }
            self.declaration_into(&mut body, true)?;
        }
        self.expect(TokenKind::RBrace, "'}' to end function body")?;

        Ok(Box::new(FunctionDecl {
            name,
            type_params,
            params,
            return_type,
            body,
            span: self.span_since(start),
            doc,
        }))
    }

    #[inline(never)]
    fn parse_import(&mut self) -> Parsed<ImportDecl> {
        let start = self.start_span();
        self.expect_ident_text("import")?;
        self.expect(TokenKind::LBrace, "'{' after import")?;
        let mut items = Vec::new();
        while !self.closes() {
            let name = self.expect_ident_any("import item")?;
            let alias = if self.check_ident("as") {
                self.advance();
                Some(self.expect_ident_any("import alias")?)
            } else {
                None
            };
            items.push(ImportItem { name, alias });
            if !self.consume_comma() && !self.closes() {
                return Err(self.missing_at(self.index, "expected ',' or '}' in import list"));
            }
        }
        self.expect(TokenKind::RBrace, "'}' after import list")?;
        self.expect_ident_text("from")?;
        let source = self.expect_string("import source")?;
        Ok(ImportDecl { source, items, span: self.span_since(start) })
    }

    #[inline(never)]
    fn parse_pool(&mut self, doc: Option<String>) -> Parsed<PoolDecl> {
        let start = self.start_span();
        self.expect_ident_text("pool")?;
        let name = self.expect_ident_any("pool name")?;
        self.expect(TokenKind::Colon, "':' after pool name")?;
        self.expect_ident_text("DnaPool")?;
        self.expect(TokenKind::LBrace, "'{' to start pool schema")?;

        let mut codec = None;
        let mut redundancy = None;
        let mut profile = None;
        let mut storage = None;
        let mut given = Given::default();

        while !self.closes() {
            let at = self.index;
            let key = self.expect_ident_any("pool property")?;
            self.expect(TokenKind::Colon, "':' after pool property")?;
            match key.to_ascii_lowercase().as_str() {
                "codec" => {
                    let ident = self.expect_ident_any("codec")?;
                    codec = Some(Codec::parse(&ident).ok_or_else(|| self.error_previous(format!("unknown codec '{}'", ident)))?);
                }
                "redundancy" => redundancy = Some(self.expect_multiplier("redundancy multiplier")?),
                "profile" => {
                    let ident = self.expect_ident_any("profile")?;
                    profile = Some(Profile::parse(&ident).ok_or_else(|| self.error_previous(format!("unknown profile '{}'", ident)))?);
                }
                "storage" => {
                    let ident = self.expect_ident_any("storage medium")?;
                    let medium = StorageMediumKind::parse(&ident).ok_or_else(|| {
                        self.error_previous(format!("unknown storage medium '{}' (expected encapsulated, bone or silica)", ident))
                    })?;
                    self.expect_ident_text("at")?;
                    let celsius = self.expect_suffixed_number("storage temperature, e.g. 4C", &['C', 'c'])?;
                    storage = Some(StorageSpec { medium, celsius });
                }
                other => return Err(self.error_previous(format!("unknown pool property '{}'", other))),
            }
            self.note(&mut given, at, 2);
            self.consume_comma();
        }
        self.expect(TokenKind::RBrace, "'}' after pool schema")?;
        let missing = |what: &str| Box::new(ParseError { line: start.0, column: start.1, message: format!("pool missing {what}") });

        Ok(PoolDecl {
            name,
            codec: codec.ok_or_else(|| missing("codec"))?,
            redundancy: redundancy.unwrap_or(1),
            profile: profile.ok_or_else(|| missing("profile"))?,
            storage,
            given_twice: given.twice(),
            span: self.span_since(start),
            doc,
        })
    }

    #[inline(never)]
    fn parse_strand(&mut self, doc: Option<String>) -> Parsed<StrandDecl> {
        let start = self.start_span();
        self.expect_ident_text("strand")?;
        let name = self.expect_ident_any("strand name")?;
        self.expect(TokenKind::Colon, "':' after strand name")?;
        self.expect_ident_text("Strand")?;
        self.expect(TokenKind::Eq, "'=' before strand literal")?;
        let sequence = self.expect_string("strand sequence")?;
        Ok(StrandDecl { name, sequence, span: self.span_since(start), doc })
    }

    /// `enum Name { Variant1, Variant2(PayloadType), ... }`.
    /// Each variant is a bare name (unit) or a name followed by exactly
    /// one parenthesized payload type -- see `ast::EnumVariant`'s own doc
    /// comment for why never more than one.
    #[inline(never)]
    fn parse_enum_decl(&mut self, doc: Option<String>) -> Parsed<EnumDecl> {
        let start = self.start_span();
        self.expect_ident_text("enum")?;
        let name = self.expect_ident_any("enum name")?;
        self.expect(TokenKind::LBrace, "'{' after enum name")?;
        let mut variants = Vec::new();
        while !self.closes() {
            let variant_start = self.start_span();
            let variant_name = self.expect_ident_any("variant name")?;
            let payload = if self.check(TokenKind::LParen) {
                self.advance();
                let ty = self.parse_type_expr()?;
                self.expect(TokenKind::RParen, "')' after variant payload type")?;
                Some(ty)
            } else {
                None
            };
            variants.push(EnumVariant { name: variant_name, payload, span: self.span_since(variant_start) });
            if !self.consume_comma() && !self.closes() {
                return Err(self.missing_at(self.index, "expected ',' or '}' in enum variant list"));
            }
        }
        self.expect(TokenKind::RBrace, "'}' to close enum body")?;
        Ok(EnumDecl { name, variants, span: self.span_since(start), doc })
    }

    #[inline(never)]
    fn parse_sequence_decl(&mut self, doc: Option<String>) -> Parsed<SequenceDecl> {
        let start = self.start_span();
        self.expect_ident_text("seq")?;
        let name = self.expect_ident_any("sequence name")?;
        self.expect(TokenKind::Colon, "':' after sequence name")?;
        self.expect_ident_text("Sequence")?;
        self.expect(TokenKind::Eq, "'=' before sequence literal")?;
        let sequence = self.expect_string("sequence literal")?;
        Ok(SequenceDecl { name, sequence, span: self.span_since(start), doc })
    }

    #[inline(never)]
    fn parse_let_decl(&mut self, doc: Option<String>) -> Parsed<Box<Declaration>> {
        let start = self.start_span();
        self.expect_ident_text("let")?;
        let name = self.expect_ident_any("binding name")?;
        if !self.check(TokenKind::Colon) {
            return self.parse_let_without_type(start, name, doc);
        }
        self.advance();
        if self.check_ident("Sequence") {
            return self.parse_let_sequence(start, name, doc);
        }
        if doc.is_some() {
            return Err(self.error_here("doc comments can only precede pool/strand/seq/fn/enum/pipeline declarations, not 'let'"));
        }
        let annotation = self.parse_type_expr()?;
        self.expect(TokenKind::Eq, "'=' before binding expression")?;
        let expr = self.parse_expr()?;
        Ok(let_of(name, annotation, expr, self.span_since(start)))
    }

    /// `let name: Sequence = seq "..."`, from the type on.
    #[inline(never)]
    fn parse_let_sequence(&mut self, start: (usize, usize), name: String, doc: Option<String>) -> Parsed<Box<Declaration>> {
        self.advance();
        self.expect(TokenKind::Eq, "'=' before binding expression")?;
        if !self.check_ident("seq") {
            return Err(self.missing_at(self.index, "a `let` of type Sequence takes only a literal, `seq \"ACGT...\"`; pass any other sequence to a function"));
        }
        self.advance();
        let sequence = self.expect_string("sequence literal")?;
        Ok(Box::new(Declaration::Sequence(SequenceDecl { name, sequence, span: self.span_since(start), doc })))
    }

    /// `let name = seq "..."`, from the `=` on. Any other value needs a type.
    #[inline(never)]
    fn parse_let_without_type(&mut self, start: (usize, usize), name: String, doc: Option<String>) -> Parsed<Box<Declaration>> {
        let mut missing = self.error_previous("");
        self.expect(TokenKind::Eq, "'=' before binding expression")?;
        if !self.check_ident("seq") {
            // What is wrong in the value comes first.
            let value = self.parse_expr()?;
            missing.message = self.needs_a_type(&name, &value);
            return Err(missing);
        }
        self.advance();
        let sequence = self.expect_string("sequence literal")?;
        Ok(Box::new(Declaration::Sequence(SequenceDecl { name, sequence, span: self.span_since(start), doc })))
    }

    #[cold]
    #[inline(never)]
    fn needs_a_type(&self, name: &str, value: &Expr) -> String {
        match (value, self.type_of(value)) {
            (Expr::StringLiteral(_), _) => format!("'{name}' needs a type: write `let {name}: Str = ...`, or `let {name}: File = ...` for a path"),
            (_, Some(ty)) => format!("'{name}' needs a type: write `let {name}: {} = ...`", crate::docgen::render_type(&ty)),
            (_, None) => format!("'{name}' needs a type: write `let {name}: T = ...`, where T is the type of its value"),
        }
    }

    /// The type of `value`, for the message to a `let` without one, as far as
    /// the program says it: by the kind of value, or by the last declaration of
    /// a name or a function before here or, for a function, after.
    fn type_of(&self, value: &Expr) -> Option<TypeExpr> {
        let pool = |profile: Profile| TypeExpr::Pool(PoolType { state: PoolState::Profile(profile), error_rate_percent: None });
        let result = |ok: TypeExpr| TypeExpr::Result(Box::new(ok), Box::new(TypeExpr::Str));
        // Reads on from the token after `at`, whatever comes of it, and no
        // deeper than this parser can still go.
        let from = |at: usize| Parser { depth: self.depth, ..Parser::new(self.tokens[at..].to_vec()) };
        let named = |i: usize, name: &str| matches!(&self.tokens[i].kind, TokenKind::Ident(word) if word == name);
        match value {
            Expr::StoreExpr(_) => Some(result(TypeExpr::DnaFile)),
            Expr::DeleteExpr(_) => Some(result(TypeExpr::Void)),
            Expr::RetrieveExpr(_) => Some(TypeExpr::Void),
            Expr::StringLiteral(_) => Some(TypeExpr::Str),
            Expr::SimulatePool { profile, .. } | Expr::SynthesizePool { profile, .. } | Expr::SequencePool { profile, .. } => Some(pool(*profile)),
            Expr::FunctionCall { name, .. } if name == "consensus_vote" => Some(TypeExpr::Pool(PoolType { state: PoolState::Recovered, error_rate_percent: None })),
            Expr::FunctionCall { name, .. } if name == "protect" => Some(TypeExpr::DnaFile),
            Expr::FunctionCall { name, .. } => {
                let of_closure = match self.type_of(&Expr::Variable(name.clone())) {
                    Some(TypeExpr::Fn(_, returns, _)) => Some(*returns),
                    _ => None,
                };
                of_closure.or_else(|| {
                    let at = (1..self.tokens.len()).find(|&i| named(i, name) && named(i - 1, "fn"))?;
                    let func = from(at - 1).parse_function_decl(None).ok()?;
                    Some(func.return_type).filter(|_| func.type_params.is_empty())
                })
            }
            Expr::Variable(name) => {
                let at = (0..self.index.saturating_sub(1)).rev().find(|&i| named(i, name) && self.tokens[i + 1].kind == TokenKind::Colon)?;
                from(at + 2).parse_type_expr().ok()
            }
            Expr::Closure { params, return_type, .. } => Some(crate::effects::closure_type(params, return_type)),
            Expr::EnumConstruct { enum_name, .. } => Some(TypeExpr::Enum(enum_name.clone())),
            Expr::Ok(inner) => self.type_of(inner).map(result),
            Expr::Try(inner) => match self.type_of(inner)? {
                TypeExpr::Result(ok, _) => Some(*ok),
                _ => None,
            },
            Expr::Match { arms, .. } => arms.iter().filter(|arm| !matches!(*arm.body, Expr::Variable(_))).find_map(|arm| self.type_of(&arm.body)),
            Expr::Err(_) | Expr::Number(_) | Expr::BinaryOp { .. } | Expr::Chain { .. } | Expr::Not(_) => None,
        }
    }

    fn parse_type_expr(&mut self) -> Parsed<TypeExpr> {
        let around = self.enter()?;
        let ty = self.parse_type_here();
        self.leave(around);
        ty
    }

    #[inline(never)]
    fn parse_type_here(&mut self) -> Parsed<TypeExpr> {
        if self.check_ident("Pool") {
            self.advance();
            self.expect(TokenKind::Lt, "'<' after Pool")?;
            let state_name = self.expect_ident_any("pool profile or state")?;
            // A name matching the enclosing function's own `<T, U>` list
            // is a type parameter, not a concrete profile -- checked
            // before `PoolState::parse` so `Pool<T>` doesn't fall
            // through to "unknown pool profile or state 'T'". A typo'd
            // name that's neither a declared type parameter nor a real
            // profile still hits that exact existing error unchanged.
            let state = if self.type_params_in_scope.contains(&state_name) {
                PoolState::Var(state_name)
            } else {
                PoolState::parse(&state_name)
                    .ok_or_else(|| self.error_previous(format!("unknown pool profile or state '{}'", state_name)))?
            };
            let error_rate_percent = if self.consume_comma() {
                Some(self.expect_percent("pool error rate")?)
            } else {
                None
            };
            self.expect(TokenKind::Gt, "'>' after Pool type")?;
            Ok(TypeExpr::Pool(PoolType { state, error_rate_percent }))
        } else if self.check_ident("Strand") {
            self.advance();
            Ok(TypeExpr::Strand)
        } else if self.check_ident("Sequence") {
            self.advance();
            Ok(TypeExpr::Sequence)
        } else if self.check_ident("File") {
            self.advance();
            Ok(TypeExpr::File)
        } else if self.check_ident("DnaFile") {
            self.advance();
            Ok(TypeExpr::DnaFile)
        } else if self.check_ident("Recovery") {
            self.advance();
            Ok(TypeExpr::Recovery)
        } else if self.check_ident("Void") {
            self.advance();
            Ok(TypeExpr::Void)
        } else if self.check_ident("Result") {
            self.advance();
            self.expect(TokenKind::Lt, "'<' after Result")?;
            let ok_ty = self.parse_type_expr()?;
            self.expect(TokenKind::Comma, "',' between Result's Ok and Err types")?;
            let err_ty = self.parse_type_expr()?;
            self.expect(TokenKind::Gt, "'>' after Result type")?;
            Ok(TypeExpr::Result(Box::new(ok_ty), Box::new(err_ty)))
        } else if self.check_ident("Str") {
            self.advance();
            Ok(TypeExpr::Str)
        } else if self.check_ident("Fn") {
            self.advance();
            self.expect(TokenKind::LParen, "'(' after Fn")?;
            let mut params = Vec::new();
            while !self.check(TokenKind::RParen) {
                params.push(self.parse_type_expr()?);
                if !self.consume_comma() && !self.check(TokenKind::RParen) {
                    return Err(self.missing_at(self.index, "expected ',' or ')' in Fn's parameter type list"));
                }
            }
            self.expect(TokenKind::RParen, "')' after Fn's parameter type list")?;
            if !self.check(TokenKind::Arrow) && !self.check_ident("returns") {
                return Err(self.missing_at(self.index, "expected '->' or 'returns' after Fn's parameter type list"));
            }
            self.advance();
            let return_type = self.parse_type_expr()?;
            let effect = if self.check_ident("confirm") {
                self.advance();
                let named = [FnEffectAnnotation::Hardware, FnEffectAnnotation::Synthesis, FnEffectAnnotation::Sequencing, FnEffectAnnotation::PhysicalKey]
                    .into_iter()
                    .find(|ceiling| self.check_ident(ceiling.keyword()));
                match named {
                    Some(ceiling) => {
                        self.advance();
                        Some(ceiling)
                    }
                    None => return Err(self.missing_at(self.index, "expected 'hardware', 'synthesis', 'sequencing' or 'physical_key' after 'confirm' in Fn's effect annotation")),
                }
            } else {
                None
            };
            Ok(TypeExpr::Fn(params, Box::new(return_type), effect))
        } else if let TokenKind::Ident(name) = &self.peek().kind {
            // Any identifier not matching one of the built-in type
            // keywords above is presumed to name a user-declared `enum`
            // -- the parser has no `self.enums` table to check
            // against (declarations aren't resolved until typeck), so a
            // genuinely undeclared/misspelled name here is deferred to
            // `E-ENUM-UNKNOWN` at type-check time rather than a parse
            // error, the same "accept optimistically, validate later"
            // precedent `PoolState::Var` already set for `Pool<T>`.
            let name = name.clone();
            self.advance();
            Ok(TypeExpr::Enum(name))
        } else {
            Err(self.missing_at(self.index, "expected type annotation: Pool<...>, Strand, Sequence, File, DnaFile, Recovery, Result<...>, Str, Fn(...), Void, or a declared enum name"))
        }
    }

    /// Top-level expression entry point: precedence-climbing over the new
    /// boolean/comparison operators, bottoming out at `parse_primary_expr`
    /// (the pre-existing keyword-dispatch logic, unchanged) for anything
    /// that isn't one of them. Every existing call site keeps calling
    /// `parse_expr()`, so a program using none of the new operators parses
    /// identically to before -- this is purely additive.
    ///
    /// Precedence, loosest to tightest: `||`, `&&`, unary `!`, then a
    /// single (non-chaining) comparison, then a primary expression. There
    /// is no arithmetic (`+`/`-`/`*`/`/`) -- NucleScript's only numeric
    /// operands today are literal numbers and a probabilistic pool
    /// binding's inferred error rate (see `typeck::resolve_numeric`), and
    /// nothing yet needs to combine those beyond comparing them.
    fn parse_expr(&mut self) -> Parsed<Box<Expr>> {
        let around = self.enter()?;
        let expr = self.parse_or_expr();
        self.leave(around);
        expr
    }

    /// `||` over `&&`, in one function: a level of nesting costs the stack a
    /// frame for each function on the way to the next. The terms of a chain
    /// are a list, however many there are.
    #[inline(never)]
    fn parse_or_expr(&mut self) -> Parsed<Box<Expr>> {
        let mut any = Vec::new();
        loop {
            // What is piled up on one term is not on the next.
            let tallest_before = std::mem::take(&mut self.tallest);
            let mut all = self.parse_not_expr()?;
            if self.check(TokenKind::AndAnd) {
                let mut terms = Vec::new();
                add(&mut terms, all);
                while self.check(TokenKind::AndAnd) {
                    self.advance();
                    add(&mut terms, self.parse_not_expr()?);
                }
                all = self.chain(ChainOp::And, terms)?;
            }
            self.tallest = self.tallest.max(tallest_before);
            if !self.check(TokenKind::OrOr) {
                if any.is_empty() {
                    return Ok(all);
                }
                add(&mut any, all);
                return self.chain(ChainOp::Or, any);
            }
            self.advance();
            add(&mut any, all);
        }
    }

    /// `(a && b) && c` is the chain of three it is without the parentheses.
    #[inline(never)]
    fn chain(&mut self, op: ChainOp, mut terms: Vec<Expr>) -> Parsed<Box<Expr>> {
        if matches!(&terms[0], Expr::Chain { op: inner, .. } if *inner == op) {
            let Expr::Chain { terms: mut first, .. } = terms.remove(0) else { unreachable!("just looked at") };
            first.append(&mut terms);
            terms = first;
        } else {
            self.link()?;
        }
        Ok(Box::new(Expr::Chain { op, terms }))
    }

    /// Any number of `!`s, and what they stand before: a comparison, or an
    /// expression that is none.
    #[inline(never)]
    fn parse_not_expr(&mut self) -> Parsed<Box<Expr>> {
        let tallest_before = std::mem::take(&mut self.tallest);
        let mut nots = 0;
        while self.check(TokenKind::Bang) {
            self.advance();
            nots += 1;
        }
        let mut expr = self.parse_postfix_expr()?;
        if let Some(op) = self.comparison() {
            self.advance();
            let right = self.parse_postfix_expr()?;
            expr = expr_of(|| Expr::BinaryOp { op, left: expr, right });
        }
        for _ in 0..nots {
            self.link()?;
            expr = expr_of(|| Expr::Not(expr));
        }
        self.tallest = self.tallest.max(tallest_before);
        Ok(expr)
    }

    /// The comparison operator that comes next, if one does.
    fn comparison(&self) -> Option<BinOp> {
        match self.peek().kind {
            TokenKind::EqEq => Some(BinOp::Eq),
            TokenKind::NotEq => Some(BinOp::Ne),
            TokenKind::Le => Some(BinOp::Le),
            TokenKind::Ge => Some(BinOp::Ge),
            TokenKind::Lt => Some(BinOp::Lt),
            TokenKind::Gt => Some(BinOp::Gt),
            _ => None,
        }
    }

    /// A primary expression followed by zero or more postfix `?`
    /// operators (`x?`, `x??` -- the latter isn't meaningful today since
    /// nothing produces a nested `Result`, but the loop costs nothing and
    /// avoids special-casing "exactly one `?`"). `?` binds tighter than
    /// comparison, like Rust (`x? == y` means `(x?) == y`), so this sits
    /// directly around `parse_primary_expr`'s result rather than as its
    /// own precedence layer above comparison -- it's the only postfix
    /// operator in the grammar, which doesn't justify a layer of its own.
    fn parse_postfix_expr(&mut self) -> Parsed<Box<Expr>> {
        let mut expr = self.parse_primary_expr()?;
        while self.check(TokenKind::Question) {
            self.advance();
            self.link()?;
            expr = expr_of(|| Expr::Try(expr));
        }
        Ok(expr)
    }

    /// Picks the form by what comes next. Each has a function of its own, to
    /// keep this one's frame small: it is on the stack once per level.
    #[inline(never)]
    fn parse_primary_expr(&mut self) -> Parsed<Box<Expr>> {
        let next = |offset: usize| self.tokens.get(self.index + offset).map(|t| &t.kind);
        if self.check(TokenKind::LParen) {
            self.advance();
            return self.parse_expr_then_close("')' to close parenthesized expression");
        }
        // `store`/`simulate store ... into ...`/`retrieve from ...`/
        // `delete ... from ...` in *expression* position (e.g. the
        // right-hand side of a `let`) -- reuses the exact same
        // `parse_store`/`parse_retrieve`/`parse_delete` the *statement*
        // form (`parse_declaration`) already calls, so there's exactly
        // one grammar for each, not two. Checked before the bare
        // `simulate <pool> under <profile>` (`Expr::SimulatePool`) branch
        // below, with a one-token lookahead, since both start with the
        // same `simulate` keyword: `simulate store` is unambiguously a
        // store, `simulate <anything-else>` is unambiguously SimulatePool.
        if self.check_ident("store") || (self.check_ident("simulate") && self.check_ident_ahead(1, "store")) {
            self.operation(Self::parse_store, Expr::StoreExpr)
        } else if self.check_ident("retrieve") {
            self.operation(Self::parse_retrieve, Expr::RetrieveExpr)
        } else if self.check_ident("delete") {
            self.operation(Self::parse_delete, Expr::DeleteExpr)
        } else if ["simulate", "synthesise", "synthesize", "sequence", "consensus_vote", "protect"].iter().any(|word| self.check_ident(word)) {
            self.operation(Self::parse_pool_expr, |pool| pool)
        } else if self.check_ident("match") {
            self.parse_match_expr()
        } else if self.check_ident("fn") {
            self.parse_closure_expr()
        } else if self.check_ident("Ok") && next(1) == Some(&TokenKind::LParen) {
            self.advance(); // `Ok`
            self.advance(); // `(`
            self.parse_expr_then_close("')' after Ok(...)").map(|inner| expr_of(|| Expr::Ok(inner)))
        } else if self.check_ident("Err") && next(1) == Some(&TokenKind::LParen) {
            self.advance(); // `Err`
            self.advance(); // `(`
            self.parse_expr_then_close("')' after Err(...)").map(|inner| expr_of(|| Expr::Err(inner)))
        } else if matches!((next(0), next(1), next(2)), (Some(TokenKind::Ident(_)), Some(TokenKind::ColonColon), Some(TokenKind::Ident(_)))) {
            self.parse_enum_construct()
        } else if matches!((next(0), next(1)), (Some(TokenKind::Ident(_)), Some(TokenKind::LParen | TokenKind::ColonColon))) {
            self.parse_call()
        } else {
            self.parse_name_or_literal()
        }
    }

    /// An expression that has no others in it.
    #[inline(never)]
    fn operation<T>(&mut self, parse: impl FnOnce(&mut Self) -> Parsed<T>, make: impl FnOnce(T) -> Expr) -> Parsed<Box<Expr>> {
        parse(self).map(|operation| Box::new(make(operation)))
    }

    #[inline(never)]
    fn parse_expr_then_close(&mut self, what: &str) -> Parsed<Box<Expr>> {
        let inner = self.parse_expr()?;
        self.expect(TokenKind::RParen, what)?;
        Ok(inner)
    }

    /// What `simulate`, `synthesise`, `sequence`, `consensus_vote` and
    /// `protect` start.
    #[inline(never)]
    fn parse_pool_expr(&mut self) -> Parsed<Expr> {
        if self.check_ident("simulate") {
            self.advance();
            let pool = self.expect_pool_name()?;
            self.expect_ident_text("under")?;
            let profile_name = self.expect_ident_any("profile")?;
            let profile = Profile::parse(&profile_name)
                .ok_or_else(|| self.error_previous(format!("unknown profile '{}'", profile_name)))?;
            Ok(Expr::SimulatePool { pool, profile })
        } else if self.check_ident("synthesise") || self.check_ident("synthesize") {
            self.advance();
            let source = self.expect_ident_any("source pool binding")?;
            self.expect_ident_text("via")?;
            let profile_name = self.expect_ident_any("profile")?;
            let profile = Profile::parse(&profile_name)
                .ok_or_else(|| self.error_previous(format!("unknown profile '{}'", profile_name)))?;
            let confirmed = self.consume_confirmation_any(&["hardware", "synthesis"])?;
            Ok(Expr::SynthesizePool { source, profile, confirmed })
        } else if self.check_ident("sequence") {
            self.advance();
            let source = self.expect_ident_any("source pool binding")?;
            self.expect_ident_text("via")?;
            let profile_name = self.expect_ident_any("profile")?;
            let profile = Profile::parse(&profile_name)
                .ok_or_else(|| self.error_previous(format!("unknown profile '{}'", profile_name)))?;
            let confirmed = self.consume_confirmation_any(&["hardware", "sequencing"])?;
            Ok(Expr::SequencePool { source, profile, confirmed })
        } else if self.check_ident("consensus_vote") {
            // Sugar over a call to the `consensus_vote` stdlib function
            // (`stdlib::builtin_functions`) -- desugars straight to
            // `Expr::FunctionCall` so every consumer downstream (typeck,
            // effects, middle) resolves it exactly like a call to any
            // user-defined function, with no separate AST node to keep in
            // sync. `coverage: 10x`'s multiplier suffix is stripped here;
            // only the numeric value survives past this point.
            self.advance();
            self.expect(TokenKind::LParen, "'(' after consensus_vote")?;
            let source = self.expect_ident_any("source pool binding")?;
            self.expect(TokenKind::Comma, "',' after source pool binding")?;
            self.expect_ident_text("coverage")?;
            self.expect(TokenKind::Colon, "':' after coverage")?;
            let coverage = self.expect_multiplier("coverage multiplier")?;
            self.expect(TokenKind::RParen, "')' after consensus_vote")?;
            Ok(Expr::FunctionCall {
                name: "consensus_vote".to_string(),
                args: vec![Expr::Variable(source), Expr::Number(coverage as f64)],
                explicit_type_args: Vec::new(),
            })
        } else {
            // Sugar over a call to the `protect` stdlib function -- see
            // the `consensus_vote` case above for why this desugars to
            // `Expr::FunctionCall` rather than its own AST node.
            self.advance();
            let data = self.expect_ident_any("data name")?;
            self.expect_ident_text("for")?;
            let guarantee = self.expect_ident_any("guarantee name")?;
            Ok(Expr::FunctionCall {
                name: "protect".to_string(),
                args: vec![Expr::Variable(data), Expr::Variable(guarantee)],
                explicit_type_args: Vec::new(),
            })
        }
    }

    /// `EnumName::Variant(payload)` / `EnumName::Variant` -- reuses the `::`
    /// token added for turbofish. Unambiguous by one token of lookahead:
    /// turbofish is always `::` followed by `<`, a variant reference is
    /// always `::` followed by an identifier (see `Expr::EnumConstruct`'s
    /// doc comment).
    #[inline(never)]
    fn parse_enum_construct(&mut self) -> Parsed<Box<Expr>> {
        let enum_name = self.expect_ident_any("enum name")?;
        self.expect(TokenKind::ColonColon, "'::' after enum name")?;
        let variant = self.expect_ident_any("variant name")?;
        let payload = if self.check(TokenKind::LParen) {
            self.advance();
            Some(self.parse_expr_then_close("')' after enum variant payload")?)
        } else {
            None
        };
        Ok(expr_of(|| Expr::EnumConstruct { enum_name, variant, payload }))
    }

    #[inline(never)]
    fn parse_call(&mut self) -> Parsed<Box<Expr>> {
        let name = self.expect_ident_any("function name")?;
        let explicit_type_args = if self.check(TokenKind::ColonColon) { self.parse_explicit_type_args()? } else { Vec::new() };
        self.expect(TokenKind::LParen, "'(' after function name")?;
        let mut args = Vec::new();
        while !self.check(TokenKind::RParen) {
            add(&mut args, self.parse_expr()?);
            if !self.consume_comma() && !self.check(TokenKind::RParen) {
                return Err(self.missing_at(self.index, "expected ',' or ')' in argument list"));
            }
        }
        self.expect(TokenKind::RParen, "')' after function arguments")?;
        Ok(expr_of(|| Expr::FunctionCall { name, args, explicit_type_args }))
    }

    /// `name::<Illumina, Nanopore>(...)` -- explicit type arguments, only
    /// needed when a generic function's type parameter can't be inferred
    /// from any argument. Reuses `Profile::parse` directly (a type argument
    /// is always a concrete profile -- the only thing a `PoolState::Var` can
    /// ever be unified against).
    #[inline(never)]
    fn parse_explicit_type_args(&mut self) -> Parsed<Vec<Profile>> {
        self.advance();
        self.expect(TokenKind::Lt, "'<' after '::'")?;
        let mut explicit_type_args = Vec::new();
        loop {
            let profile_name = self.expect_ident_any("explicit type argument")?;
            let profile =
                Profile::parse(&profile_name).ok_or_else(|| self.error_previous(format!("unknown profile '{}'", profile_name)))?;
            explicit_type_args.push(profile);
            if !self.consume_comma() {
                break;
            }
        }
        self.expect(TokenKind::Gt, "'>' after explicit type arguments")?;
        Ok(explicit_type_args)
    }

    #[inline(never)]
    fn parse_name_or_literal(&mut self) -> Parsed<Box<Expr>> {
        if let TokenKind::Ident(name) = &self.peek().kind {
            let name = name.clone();
            self.advance();
            Ok(Box::new(Expr::Variable(name)))
        } else if self.check(TokenKind::String(String::new())) {
            self.expect_string("string literal").map(|text| Box::new(Expr::StringLiteral(text)))
        } else if self.check(TokenKind::Number(String::new())) {
            let raw = self.expect_number("number literal")?;
            let value = raw.parse::<f64>().map_err(|_| self.error_previous(format!("invalid number literal '{}'", raw)))?;
            Ok(Box::new(Expr::Number(value)))
        } else {
            Err(self.missing_at(self.index, "expected expression"))
        }
    }

    /// `match <scrutinee> { <arm>, ... }` -- the general pattern-matching
    /// engine. Any number of arms, any order (no longer fixed
    /// `Ok` then `Err`) -- `typeck::TypeChecker::check_match` validates
    /// exhaustiveness/duplicate-variant/wildcard-position against the
    /// scrutinee's own declared variant list (built-in Result, or a user
    /// `enum`). See `Expr::Match`'s doc comment in ast.rs.
    #[inline(never)]
    fn parse_match_expr(&mut self) -> Parsed<Box<Expr>> {
        self.advance(); // `match`
        let scrutinee = self.parse_expr()?;
        self.expect(TokenKind::LBrace, "'{' to open match arms")?;
        let mut arms = Vec::new();
        while !self.closes() {
            arms.push(self.parse_match_arm()?);
            if !self.consume_comma() && !self.closes() {
                return Err(self.missing_at(self.index, "expected ',' or '}' between match arms"));
            }
        }
        self.expect(TokenKind::RBrace, "'}' to close match arms")?;
        Ok(expr_of(|| Expr::Match { scrutinee, arms }))
    }

    /// One `match` arm: `_ => <expr>` (wildcard, no capture), `Variant =>
    /// <expr>` (unit variant, nothing to bind), or `Variant(<binding>) =>
    /// <expr>` (payload variant). `_` is an ordinary identifier at the
    /// lexer level (`is_ident_start` accepts `_`), so it's recognized here
    /// by value rather than needing its own token kind.
    #[inline(never)]
    fn parse_match_arm(&mut self) -> Parsed<MatchArm> {
        let start = self.start_span();
        let name = self.expect_ident_any("match arm variant name or '_'")?;
        let (variant, binding) = if name == "_" {
            (None, None)
        } else if self.check(TokenKind::LParen) {
            self.advance();
            let binding = self.expect_ident_any("pattern binding name")?;
            self.expect(TokenKind::RParen, "')' to close pattern")?;
            (Some(name), Some(binding))
        } else {
            (Some(name), None)
        };
        self.expect(TokenKind::FatArrow, "'=>'")?;
        let body = self.parse_expr()?;
        Ok(MatchArm { variant, binding, body, span: self.span_since(start) })
    }

    /// `fn(params) -> ReturnType { body }` in *expression* position -- an
    /// anonymous closure literal, never a name. Deliberately not sharing
    /// `parse_function_decl_rest`'s param-list/return-type/body-parsing
    /// with a refactor: that function is tightly coupled to building a
    /// named `FunctionDecl` (with `type_params`/`doc` fields a closure
    /// doesn't have), so a small amount of duplication here is the
    /// additive-over-invasive-refactor tradeoff this project already
    /// prefers elsewhere.
    #[inline(never)]
    fn parse_closure_expr(&mut self) -> Parsed<Box<Expr>> {
        let start = self.start_span();
        self.advance(); // `fn`

        // `fn<T, U>(...)` -- optional type-parameter list, same grammar
        // `parse_function_decl` already has. Closures can nest inside a
        // generic function's (or another generic closure's) own body, so
        // unlike `parse_function_decl` (safe only because a top-level
        // `fn` never nests), this must *merge* with the outer scope
        // rather than clobber it: a non-generic closure nested inside a
        // generic function still needs to recognize that function's own
        // `Pool<T>` if it references it, and the outer scope must come
        // back exactly as it was once this closure's own signature/body
        // is done parsing.
        let type_params = if self.check(TokenKind::Lt) {
            self.advance();
            let mut names = Vec::new();
            while !self.check(TokenKind::Gt) {
                names.push(self.expect_ident_any("type parameter name")?);
                if !self.consume_comma() && !self.check(TokenKind::Gt) {
                    return Err(self.missing_at(self.index, "expected ',' or '>' in type parameter list"));
                }
            }
            self.expect(TokenKind::Gt, "'>' after type parameter list")?;
            names
        } else {
            Vec::new()
        };
        let outer_type_params = self.type_params_in_scope.clone();
        let mut merged_type_params = outer_type_params.clone();
        merged_type_params.extend(type_params.iter().cloned());
        self.type_params_in_scope = merged_type_params;

        let result = self.parse_closure_expr_rest(start, type_params);
        self.type_params_in_scope = outer_type_params;
        result
    }

    #[inline(never)]
    fn parse_closure_expr_rest(&mut self, start: (usize, usize), type_params: Vec<String>) -> Parsed<Box<Expr>> {
        self.expect(TokenKind::LParen, "'(' after 'fn'")?;
        let mut params = Vec::new();
        while !self.check(TokenKind::RParen) {
            let param_name = self.expect_ident_any("parameter name")?;
            self.expect(TokenKind::Colon, "':' after parameter name")?;
            let ty = self.parse_type_expr()?;
            params.push(FnParam { name: param_name, ty });
            if !self.consume_comma() && !self.check(TokenKind::RParen) {
                return Err(self.missing_at(self.index, "expected ',' or ')' in closure parameter list"));
            }
        }
        self.expect(TokenKind::RParen, "')' after closure parameter list")?;
        if !self.check(TokenKind::Arrow) && !self.check_ident("returns") {
            return Err(self.missing_at(self.index, "expected '->' or 'returns' followed by a return type after a closure's parameters"));
        }
        self.advance();
        let return_type = self.parse_type_expr()?;
        self.expect(TokenKind::LBrace, "'{' to start closure body")?;
        let mut body = Vec::new();
        while !self.closes() {
            if self.consume_comma() {
                continue;
            }
            self.declaration_into(&mut body, true)?;
        }
        self.expect(TokenKind::RBrace, "'}' to end closure body")?;
        let span = self.span_since(start);
        Ok(expr_of(|| Expr::Closure { type_params, params, return_type, body, span }))
    }

    /// `confirm <marker>` for any one of `markers`: `synthesise` takes
    /// `confirm hardware` or the narrower `confirm synthesis`, `sequence`
    /// `confirm hardware` or `confirm sequencing`.
    fn consume_confirmation_any(&mut self, markers: &[&str]) -> Parsed<bool> {
        if !self.check_ident("confirm") {
            return Ok(false);
        }
        self.advance();
        match markers.iter().find(|m| self.check_ident(m)) {
            Some(_) => {
                self.advance();
                Ok(true)
            }
            None => Err(self.error_here(format!("expected {} after 'confirm'", markers.iter().map(|m| format!("'{m}'")).collect::<Vec<_>>().join(" or ")))),
        }
    }

    fn consume_confirmation(&mut self, marker: &str) -> Parsed<bool> {
        if !self.check_ident("confirm") {
            return Ok(false);
        }
        self.advance();
        self.expect_ident_text(marker)?;
        Ok(true)
    }

    #[inline(never)]
    fn parse_store(&mut self) -> Parsed<StoreOp> {
        let start = self.start_span();
        let simulate = if self.check_ident("simulate") {
            self.advance();
            self.expect_ident_text("store")?;
            true
        } else {
            self.expect_ident_text("store")?;
            false
        };
        let file = self.parse_file_arg()?;
        self.expect_ident_text("into")?;
        let pool = self.expect_pool_name()?;
        let options = if self.check(TokenKind::LBrace) {
            self.parse_store_options()?
        } else {
            StoreOptions::default()
        };
        Ok(StoreOp { simulate, file, pool, options, span: self.span_since(start) })
    }

    /// The file of a `store` or `delete`: StringLiteral | Identifier.
    fn parse_file_arg(&mut self) -> Parsed<FileArg> {
        if self.check(TokenKind::String(String::new())) {
            self.expect_string("file path").map(FileArg::Quoted)
        } else {
            self.expect_ident_any("file variable").map(FileArg::Name)
        }
    }

    fn parse_store_options(&mut self) -> Parsed<StoreOptions> {
        self.expect(TokenKind::LBrace, "'{' to start store options")?;
        let mut options = StoreOptions::default();
        let mut given = Given::default();
        while !self.closes() {
            let at = self.index;
            if self.check_ident("expect") {
                self.advance();
                self.expect_ident_text("recovery")?;
                self.expect(TokenKind::Gt, "'>' after recovery")?;
                options.expect_recovery_gt = Some(self.expect_percent("recovery percentage")?);
                self.note(&mut given, at, 3);
            } else {
                let key = self.expect_ident_any("store option")?;
                self.expect(TokenKind::Colon, "':' after store option")?;
                match key.to_ascii_lowercase().as_str() {
                    "redundancy" => options.redundancy = Some(self.expect_multiplier("redundancy multiplier")?),
                    "coverage" => options.coverage = Some(self.expect_multiplier("coverage multiplier")?),
                    // A file has every tag it is given.
                    "tag" | "tags" => {
                        options.tags.extend(self.parse_string_list()?);
                        self.consume_comma();
                        continue;
                    }
                    "retain" => options.retain_years = Some(self.expect_suffixed_number("retention, e.g. 1000y", &['y'])?),
                    other => return Err(self.error_previous(format!("unknown store option '{}'", other))),
                }
                self.note(&mut given, at, 2);
            }
            self.consume_comma();
        }
        self.expect(TokenKind::RBrace, "'}' after store options")?;
        options.given_twice = given.twice();
        Ok(options)
    }

    /// Notes the option written from token `at` to here, whose value comes
    /// after `skip` tokens.
    fn note(&self, given: &mut Given, at: usize, skip: usize) {
        let text = |tokens: &[Token]| {
            let words: Vec<&str> = tokens
                .iter()
                .filter_map(|token| match &token.kind {
                    TokenKind::Ident(text) | TokenKind::Number(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            words.join(" ")
        };
        let option = text(&self.tokens[at..at + skip]).to_ascii_lowercase();
        let value = text(&self.tokens[at + skip..self.index]);
        given.0.push((option, value, self.span_since((self.tokens[at].line, self.tokens[at].column))));
    }

    /// `decode` `reads` StringLiteral `against` StringLiteral
    /// (`{` (`blind` | `limit` `:` Number | `expect` `recovery` `>` Percent),* `}`)?
    #[inline(never)]
    fn parse_decode(&mut self) -> Parsed<DecodeReadsOp> {
        let start = self.start_span();
        self.expect_ident_text("decode")?;
        self.expect_ident_text("reads")?;
        let reads = self.expect_string("reads file")?;
        self.expect_ident_text("against")?;
        let references = self.expect_string("references file")?;
        let (mut blind, mut limit, mut expect_recovery_gt) = (false, None, None);
        let mut given = Given::default();
        if self.check(TokenKind::LBrace) {
            self.advance();
            while !self.closes() {
                let at = self.index;
                if self.check_ident("expect") {
                    self.advance();
                    self.expect_ident_text("recovery")?;
                    self.expect(TokenKind::Gt, "'>' after recovery")?;
                    expect_recovery_gt = Some(self.expect_percent("recovery percentage")?);
                    self.note(&mut given, at, 3);
                } else if self.check_ident("blind") {
                    self.advance();
                    blind = true;
                } else {
                    let key = self.expect_ident_any("decode option")?;
                    self.expect(TokenKind::Colon, "':' after decode option")?;
                    match key.as_str() {
                        "limit" => {
                            let raw = self.expect_number("number of references")?;
                            let n = raw.parse::<usize>().ok().filter(|&n| n > 0);
                            limit = Some(n.ok_or_else(|| self.error_previous(format!("limit must be a whole number of references above 0, not '{}'", raw)))?);
                        }
                        other => return Err(self.error_previous(format!("unknown decode option '{}'; expected blind, limit or expect recovery", other))),
                    }
                    self.note(&mut given, at, 2);
                }
                self.consume_comma();
            }
            self.expect(TokenKind::RBrace, "'}' after decode options")?;
        }
        Ok(DecodeReadsOp { reads, references, blind, limit, expect_recovery_gt, given_twice: given.twice(), span: self.span_since(start) })
    }

    #[inline(never)]
    fn parse_retrieve(&mut self) -> Parsed<RetrieveOp> {
        let start = self.start_span();
        self.expect_ident_text("retrieve")?;
        self.expect_ident_text("from")?;
        let pool = self.expect_pool_name()?;
        let mut query = Vec::new();
        if self.check_ident("where") {
            self.advance();
            self.expect(TokenKind::LBrace, "'{' to start query")?;
            while !self.closes() {
                query.push(self.parse_query_predicate()?);
                self.consume_comma();
            }
            self.expect(TokenKind::RBrace, "'}' after query")?;
        }
        Ok(RetrieveOp { pool, query, span: self.span_since(start) })
    }

    #[inline(never)]
    fn parse_delete(&mut self) -> Parsed<DeleteOp> {
        let start = self.start_span();
        self.expect_ident_text("delete")?;
        let file = self.parse_file_arg()?;
        self.expect_ident_text("from")?;
        let pool = self.expect_pool_name()?;
        let confirmed = self.consume_confirmation("physical_key")?;
        Ok(DeleteOp { file, pool, confirmed, span: self.span_since(start) })
    }

    fn parse_query_predicate(&mut self) -> Parsed<QueryPredicate> {
        let field = self.expect_ident_any("query field")?;
        let op = if self.check_ident("contains") {
            self.advance();
            QueryOp::Contains
        } else if self.check(TokenKind::Gt) {
            self.advance();
            QueryOp::Gt
        } else if self.check(TokenKind::Lt) {
            self.advance();
            QueryOp::Lt
        } else if self.check(TokenKind::Eq) {
            self.advance();
            QueryOp::Eq
        } else {
            return Err(self.missing_at(self.index, "expected query operator: contains, >, <, or ="));
        };
        let value = self.parse_query_value()?;
        Ok(QueryPredicate { field, op, value })
    }

    fn parse_query_value(&mut self) -> Parsed<QueryValue> {
        match self.advance().kind.clone() {
            TokenKind::String(value) => Ok(QueryValue::String(value)),
            TokenKind::Ident(value) => Ok(QueryValue::Ident(value)),
            TokenKind::Number(raw) => {
                if raw.contains('-') {
                    Ok(QueryValue::Date(raw))
                } else if let Some((digits, unit)) = [("mb", 1024 * 1024), ("kb", 1024)]
                    .iter()
                    .find(|(suffix, _)| raw.to_ascii_lowercase().ends_with(suffix))
                    .map(|(suffix, unit)| (&raw[..raw.len() - suffix.len()], unit))
                {
                    let n = digits.parse::<u64>().map_err(|_| self.error_previous(format!("invalid size '{raw}'")))?;
                    // No file is as large as the largest number either.
                    Ok(QueryValue::SizeBytes(n.saturating_mul(*unit)))
                } else {
                    Ok(QueryValue::Number(raw.parse::<f64>().map_err(|_| self.error_previous("invalid number literal"))?))
                }
            }
            _ => Err(self.error_previous("expected query value")),
        }
    }

    #[inline(never)]
    fn parse_pipeline(&mut self, doc: Option<String>) -> Parsed<PipelineDecl> {
        let start = self.start_span();
        self.expect_ident_text("pipeline")?;
        let name = self.expect_ident_any("pipeline name")?;
        self.expect(TokenKind::LBrace, "'{' to start pipeline")?;
        let mut steps = Vec::new();
        while !self.closes() {
            if self.check_ident("encode") {
                self.advance();
                let path = self.expect_string("path to encode")?;
                self.expect_ident_text("using")?;
                let codec_name = self.expect_ident_any("codec")?;
                let codec = Codec::parse(&codec_name).ok_or_else(|| self.error_previous(format!("unknown codec '{}'", codec_name)))?;
                steps.push(PipelineStep::Encode { path, codec });
            } else if self.check_ident("protect") {
                self.advance();
                self.expect_ident_text("with")?;
                self.expect_ident_text("redundancy")?;
                let redundancy = self.expect_multiplier("redundancy multiplier")?;
                steps.push(PipelineStep::Protect { redundancy });
            } else if self.check_ident("store") {
                self.advance();
                self.expect_ident_text("into")?;
                let pool = self.expect_pool_name()?;
                steps.push(PipelineStep::Store { pool });
            } else if self.check_ident("verify") {
                self.advance();
                self.expect_ident_text("roundtrip")?;
                steps.push(PipelineStep::VerifyRoundtrip);
            } else {
                return Err(self.error_here("expected pipeline step"));
            }
            self.consume_comma();
        }
        self.expect(TokenKind::RBrace, "'}' after pipeline")?;
        Ok(PipelineDecl { name, steps, span: self.span_since(start), doc })
    }

    fn parse_string_list(&mut self) -> Parsed<Vec<String>> {
        if self.check(TokenKind::String(String::new())) {
            return Ok(vec![self.expect_string("tag")?]);
        }
        self.expect(TokenKind::LBracket, "'[' to start string list")?;
        let mut values = Vec::new();
        while !self.check(TokenKind::RBracket) {
            values.push(self.expect_string("string list item")?);
            if !self.consume_comma() && !self.check(TokenKind::RBracket) {
                return Err(self.missing_at(self.index, "expected ',' or ']' in string list"));
            }
        }
        self.expect(TokenKind::RBracket, "']' after string list")?;
        Ok(values)
    }

    fn expect_multiplier(&mut self, what: &str) -> Parsed<usize> {
        let raw = self.expect_number(what)?;
        let trimmed = raw.trim_end_matches('x').trim_end_matches('X');
        let value = trimmed.parse::<usize>().map_err(|_| self.error_previous(format!("invalid {} '{}'", what, raw)))?;
        if value == 0 {
            return Err(self.error_previous(format!("{} must be at least 1", what)));
        }
        Ok(value)
    }

    /// A number literal carrying exactly one of `suffixes` (`4C`, `-20C`,
    /// `1000y`), returned without it.
    fn expect_suffixed_number(&mut self, what: &str, suffixes: &[char]) -> Parsed<f64> {
        let raw = self.expect_number(what)?;
        let Some(body) = raw.strip_suffix(|c: char| suffixes.contains(&c)) else {
            return Err(self.error_previous(format!("expected {}, got '{}'", what, raw)));
        };
        body.parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| self.error_previous(format!("invalid {} '{}'", what, raw)))
    }

    fn expect_percent(&mut self, what: &str) -> Parsed<f64> {
        let raw = self.expect_number(what)?;
        let trimmed = raw.trim_end_matches('%');
        trimmed.parse::<f64>().ok().filter(|percent| percent.is_finite()).ok_or_else(|| self.error_previous(format!("invalid {} '{}'", what, raw)))
    }

    fn expect_number(&mut self, what: &str) -> Parsed<String> {
        match self.advance().kind.clone() {
            TokenKind::Number(value) => Ok(value),
            _ => Err(self.missing_at(self.index - 1, format!("expected {}", what))),
        }
    }

    fn expect_string(&mut self, what: &str) -> Parsed<String> {
        match self.advance().kind.clone() {
            TokenKind::String(value) => Ok(value),
            _ => Err(self.missing_at(self.index - 1, format!("expected {} string", what))),
        }
    }

    fn expect_ident_text(&mut self, expected: &str) -> Parsed<()> {
        match &self.advance().kind {
            TokenKind::Ident(actual) if actual.eq_ignore_ascii_case(expected) => Ok(()),
            _ => Err(self.missing_at(self.index - 1, format!("expected '{}'", expected))),
        }
    }

    fn expect_ident_any(&mut self, what: &str) -> Parsed<String> {
        match self.advance().kind.clone() {
            TokenKind::Ident(value) => Ok(value),
            _ => Err(self.missing_at(self.index - 1, format!("expected {}", what))),
        }
    }

    /// The name of a pool, after `into` or `from`. Any word can be one, but not
    /// what starts the next statement: `store "a" into`, and on the line below
    /// `store "b" into hot`.
    fn expect_pool_name(&mut self) -> Parsed<String> {
        let word = |at: usize| self.tokens.get(at).and_then(|token| if let TokenKind::Ident(word) = &token.kind { Some(word.as_str()) } else { None });
        let at = self.index;
        let starts = word(at).is_some_and(|name| STARTS.contains(&name)) && self.tokens[at - 1].line < self.tokens[at].line;
        // What comes after the name of a pool, if that is what it is.
        let after = word(at + 1).is_some_and(|next| STARTS.contains(&next) || matches!(next, "where" | "confirm"));
        let of_a_statement = matches!(self.tokens.get(at + 1).map(|token| &token.kind), Some(TokenKind::Ident(_) | TokenKind::String(_) | TokenKind::Number(_)));
        if starts && of_a_statement && !after {
            return Err(self.missing_at(at, "expected pool name"));
        }
        self.expect_ident_any("pool name")
    }

    fn expect(&mut self, kind: TokenKind, what: &str) -> Parsed<()> {
        if self.check(kind.clone()) {
            self.advance();
            Ok(())
        } else {
            Err(if self.is_eof() && kind == TokenKind::RBrace { self.unclosed() } else { self.missing_at(self.index, format!("expected {}", what)) })
        }
    }

    fn check(&self, kind: TokenKind) -> bool {
        std::mem::discriminant(&self.peek().kind) == std::mem::discriminant(&kind)
    }

    /// Whether what a `{` opened ends here, or the file does. The `}` is asked
    /// for after that.
    fn closes(&self) -> bool {
        self.is_eof() || self.check(TokenKind::RBrace)
    }

    /// The file ends where a `}` is wanted.
    #[cold]
    #[inline(never)]
    fn unclosed(&self) -> Box<ParseError> {
        // The innermost one that is still open is what the parser is in.
        let mut open: Vec<usize> = Vec::new();
        for (at, token) in self.tokens.iter().enumerate() {
            match token.kind {
                TokenKind::LBrace => open.push(at),
                TokenKind::RBrace => drop(open.pop()),
                _ => {}
            }
        }
        let opened = open.last().map_or(0, |&at| self.tokens[at].line);
        let more = if open.len() > 1 { format!(", and {} more around it", open.len() - 1) } else { String::new() };
        self.missing_at(self.index, format!("a '}}' is missing: the file ends inside the block that opens on line {opened}{more}"))
    }

    fn check_ident(&self, expected: &str) -> bool {
        matches!(&self.peek().kind, TokenKind::Ident(actual) if actual.eq_ignore_ascii_case(expected))
    }

    /// Like `check_ident`, but for the token `offset` positions ahead of
    /// the current one -- used to disambiguate `simulate <pool> under
    /// ...` (`Expr::SimulatePool`) from `simulate store <file> into ...`
    /// (a `StoreOp` with `simulate: true`) before committing to either
    /// parse, since both start with the same keyword.
    fn check_ident_ahead(&self, offset: usize, expected: &str) -> bool {
        matches!(self.tokens.get(self.index + offset).map(|t| &t.kind), Some(TokenKind::Ident(actual)) if actual.eq_ignore_ascii_case(expected))
    }

    fn consume_comma(&mut self) -> bool {
        if self.check(TokenKind::Comma) {
            self.advance();
            true
        } else {
            false
        }
    }

    /// Line/column of the next token, to be paired with `span_since` once
    /// the declaration/operation that starts there has finished parsing.
    fn start_span(&self) -> (usize, usize) {
        let token = self.peek();
        (token.line, token.column)
    }

    /// Build a `Span` from a `start_span()` point to the last token this
    /// parser actually consumed -- good enough to underline "this
    /// declaration" in an editor without needing per-character end
    /// tracking in the lexer.
    fn span_since(&self, start: (usize, usize)) -> Span {
        let end = &self.tokens[self.index.saturating_sub(1)];
        Span { line: start.0, column: start.1, end_line: end.line, end_column: end.column }
    }

    fn is_eof(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Eof)
    }

    fn peek(&self) -> &Token {
        &self.tokens[self.index]
    }

    fn advance(&mut self) -> &Token {
        if !self.is_eof() {
            self.index += 1;
        }
        &self.tokens[self.index - 1]
    }

    fn error_here(&self, message: impl Into<String>) -> Box<ParseError> {
        Box::new(ParseError { line: self.peek().line, column: self.peek().column, message: message.into() })
    }

    /// The error that something else is wanted where the token `at` is, in the
    /// middle of something. If that is the first on its line, what is wanted is
    /// missing at the end of the line before.
    fn missing_at(&self, at: usize, message: impl Into<String>) -> Box<ParseError> {
        let token = &self.tokens[at];
        let before = at.checked_sub(1).map(|before| &self.tokens[before]).filter(|before| before.line < token.line);
        let place = before.unwrap_or(token);
        Box::new(ParseError { line: place.line, column: place.column, message: message.into() })
    }

    fn error_previous(&self, message: impl Into<String>) -> Box<ParseError> {
        let token = &self.tokens[self.index.saturating_sub(1)];
        Box::new(ParseError { line: token.line, column: token.column, message: message.into() })
    }
}

/// Makes an expression where nothing that goes deeper has it on its stack.
#[inline(never)]
fn expr_of(make: impl FnOnce() -> Expr) -> Box<Expr> {
    Box::new(make())
}

/// Moves what is in the box to the end of the list, likewise. Without the box
/// it would be on the stack of whoever calls this.
#[allow(clippy::boxed_local)]
#[inline(never)]
fn add<T>(list: &mut Vec<T>, last: Box<T>) {
    list.push(*last);
}

#[inline(never)]
fn let_of(name: String, annotation: TypeExpr, expr: Box<Expr>, span: Span) -> Box<Declaration> {
    Box::new(Declaration::Let(LetDecl { name, annotation, expr: *expr, span }))
}

#[inline(never)]
fn if_of(condition: Box<Expr>, then_branch: Vec<Declaration>, else_branch: Option<Vec<Declaration>>, span: Span) -> Box<Declaration> {
    Box::new(Declaration::If(IfDecl { condition: *condition, then_branch, else_branch, span }))
}

#[inline(never)]
fn assert_of(condition: Box<Expr>, message: Option<String>, span: Span) -> Box<Declaration> {
    Box::new(Declaration::Operation(Operation::Assert(AssertOp { condition: *condition, message, span })))
}

#[inline(never)]
fn declaration_of(make: impl FnOnce() -> Declaration) -> Box<Declaration> {
    Box::new(make())
}

/// The options of a declaration or an operation with their values, as they are
/// written.
#[derive(Default)]
struct Given(Vec<(String, String, Span)>);

impl Given {
    /// Those given different values.
    fn twice(self) -> Vec<GivenTwice> {
        let mut found: Vec<GivenTwice> = Vec::new();
        for (option, value, span) in self.0 {
            match found.iter_mut().find(|before| before.option == option) {
                Some(before) => {
                    before.values.push(value);
                    before.span = span;
                }
                None => found.push(GivenTwice { option, values: vec![value], span }),
            }
        }
        found.retain(|given| given.values.iter().any(|value| *value != given.values[0]));
        found
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at {}:{}", self.message, self.line, self.column)
    }
}

impl std::error::Error for ParseError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::Lexer;

    fn parse(src: &str) -> Program {
        let tokens = Lexer::new(src).tokenize().unwrap();
        Parser::new(tokens).parse_program().unwrap()
    }

    #[test]
    fn parses_report_program() {
        let src = r#"
            pool archive: DnaPool { codec: YinYang, redundancy: 3x, profile: Illumina }
            store "genome.fasta" into archive { redundancy: 4x, tag: ["medical", "genomics", "2026"] }
            retrieve from archive where { tag contains "medical", date > 2025-01-01, size < 10MB }
            simulate store "archive.tar" into archive { coverage: 10x, expect recovery > 99.5% }
            pipeline backup { encode "records/" using YinYang, protect with redundancy 3x, store into archive, verify roundtrip }
        "#;
        let program = parse(src);
        assert_eq!(program.declarations.len(), 5);
    }

    #[test]
    fn parses_sequence_literals() {
        let src = r#"
            seq primer_p0: Sequence = "ATCGATCGGCTAGCTA"
            let primer_p1 = seq"ATCGATCG-GCTAGCTA"
            let primer_p2: Sequence = seq"GCTAGCTA-ATCGATCG"
        "#;
        let program = parse(src);
        assert_eq!(program.declarations.len(), 3);
        assert!(matches!(program.declarations[0], Declaration::Sequence(_)));
    }

    #[test]
    fn parses_probabilistic_pool_bindings() {
        let src = r#"
            pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
            let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina
            let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
        "#;
        let program = parse(src);
        assert_eq!(program.declarations.len(), 3);
        assert!(matches!(program.declarations[1], Declaration::Let(_)));
        assert!(matches!(program.declarations[2], Declaration::Let(_)));
    }

    #[test]
    fn parses_effectful_operations() {
        let src = r#"
            pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Twist }
            let strands: Pool<Twist, 0.03%> = synthesise archive via Twist confirm hardware
            delete "old.bin" from archive confirm physical_key
        "#;
        let program = parse(src);
        assert_eq!(program.declarations.len(), 3);
        assert!(matches!(program.declarations[1], Declaration::Let(_)));
        assert!(matches!(program.declarations[2], Declaration::Operation(Operation::Delete(_))));
    }

    #[test]
    fn parses_package_imports() {
        let src = r#"import { medical_archive, reliable_store as store_recipe } from "nuclescript/presets""#;
        let program = parse(src);
        assert_eq!(program.declarations.len(), 1);
        let Declaration::Import(import) = &program.declarations[0] else {
            panic!("expected import declaration");
        };
        assert_eq!(import.items.len(), 2);
        assert_eq!(import.items[1].alias.as_deref(), Some("store_recipe"));
    }

    #[test]
    fn attaches_a_doc_comment_to_a_pool_declaration() {
        let src = "/// The main archive.\npool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }";
        let program = parse(src);
        let Declaration::Pool(pool) = &program.declarations[0] else { panic!("expected pool declaration") };
        assert_eq!(pool.doc.as_deref(), Some("The main archive."));
    }

    #[test]
    fn joins_consecutive_doc_comment_lines() {
        let src = "/// Line one.\n/// Line two.\nfn helper(x: Void) returns Void {\n}";
        let program = parse(src);
        let Declaration::Function(func) = &program.declarations[0] else { panic!("expected function declaration") };
        assert_eq!(func.doc.as_deref(), Some("Line one.\nLine two."));
    }

    #[test]
    fn rejects_a_doc_comment_before_a_declaration_that_cannot_carry_one() {
        for src in [
            "pool a: DnaPool { codec: Ternary, redundancy: 1x, profile: Illumina }\n/// bad\nstore \"x\" into a",
            "pool a: DnaPool { codec: Ternary, redundancy: 1x, profile: Illumina }\n/// bad\nlet noisy: Pool<Illumina, 0.35%> = simulate a under Illumina",
            "/// bad\nif 1.0 > 0.5 {\n}",
            "/// bad\ntest \"x\" {\n}",
        ] {
            let tokens = Lexer::new(src).tokenize().unwrap();
            let result = Parser::new(tokens).parse_program();
            assert!(result.is_err(), "expected a parse error for: {src}");
        }
    }
}
