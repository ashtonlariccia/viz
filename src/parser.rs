use crate::ast::{
    Arm, ArrayExpr, BinOp, Enum, Expr, ExprKind, Field, FieldInit, Func, Global, Ident, Param,
    Pattern, PatternKind, Pointer, Program, Slice, Stmt, StmtKind, Struct, Type, UnaryOp, Variant,
    intern,
};
use crate::diag::{Diagnostic, Span};
use crate::lexer::unescape;
use crate::token::{Token, TokenKind};

pub fn parse(src: &str, tokens: &[Token], diags: &mut Vec<Diagnostic>) -> Program {
    let mut p = Parser {
        src,
        tokens,
        pos: 0,
        diags,
        type_names: Vec::new(),
        pointers: Vec::new(),
        slices: Vec::new(),
        array_exprs: Vec::new(),
        closers: closers(tokens),
    };
    let mut program = Program {
        funcs: Vec::new(),
        globals: Vec::new(),
        enums: Vec::new(),
        structs: Vec::new(),
        type_names: Vec::new(),
        pointers: Vec::new(),
        slices: Vec::new(),
        array_exprs: Vec::new(),
        arrays: Vec::new(),
    };
    while p.peek() != TokenKind::Eof {
        let start = p.pos;
        let item = match p.peek() {
            TokenKind::Fn | TokenKind::Run => p.func().map(|f| program.funcs.push(f)),
            TokenKind::Const => p.global().map(|g| program.globals.push(g)),
            TokenKind::Enum => p.enum_decl().map(|e| program.enums.push(e)),
            TokenKind::Struct => p.struct_decl().map(|s| program.structs.push(s)),
            _ => Err(p.error_here("expected 'fn', 'run', 'const', 'enum' or 'struct'")),
        };
        if let Err(e) = item {
            p.diags.push(e);
            p.resync(start);
            p.skip_item();
        }
    }
    program.type_names = p.type_names;
    program.pointers = p.pointers;
    program.slices = p.slices;
    program.array_exprs = p.array_exprs;
    program
}

struct Parser<'a> {
    src: &'a str,
    tokens: &'a [Token],
    pos: usize,
    diags: &'a mut Vec<Diagnostic>,
    type_names: Vec<String>,
    pointers: Vec<Pointer>,
    slices: Vec<Slice>,
    array_exprs: Vec<ArrayExpr>,
    /// For each `(`, `[` or `{` token, the index of the token that closes it, if one does.
    closers: Vec<Option<usize>>,
}

/// For each `(`, `[` or `{` token, the index of the token that closes it. A closer that doesn't
/// match the innermost open delimiter closes the nearest one it matches, leaving those inside it
/// unclosed, and a closer that matches none is ignored.
fn closers(tokens: &[Token]) -> Vec<Option<usize>> {
    let mut closers = vec![None; tokens.len()];
    let mut open: Vec<usize> = Vec::new();
    for (i, t) in tokens.iter().enumerate() {
        let opener = match t.kind {
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                open.push(i);
                continue;
            }
            TokenKind::RParen => TokenKind::LParen,
            TokenKind::RBracket => TokenKind::LBracket,
            TokenKind::RBrace => TokenKind::LBrace,
            _ => continue,
        };
        if let Some(at) = open.iter().rposition(|&o| tokens[o].kind == opener) {
            closers[open[at]] = Some(i);
            open.truncate(at);
        }
    }
    closers
}

/// Whether a token starts a top-level item, where error recovery stops.
fn starts_item(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Fn | TokenKind::Run | TokenKind::Enum | TokenKind::Struct
    )
}

impl Parser<'_> {
    fn peek(&self) -> TokenKind {
        self.tokens[self.pos].kind
    }

    fn next(&mut self) -> Token {
        let t = self.tokens[self.pos];
        if t.kind != TokenKind::Eof {
            self.pos += 1;
        }
        t
    }

    fn error_here(&self, message: &str) -> Diagnostic {
        Diagnostic::error(self.tokens[self.pos].span, message)
    }

    fn expect(&mut self, kind: TokenKind, what: &str) -> Result<Token, Diagnostic> {
        if self.peek() == kind {
            Ok(self.next())
        } else {
            Err(self.error_here(&format!("expected {what}")))
        }
    }

    fn ident(&mut self, what: &str) -> Result<Ident, Diagnostic> {
        let t = self.expect(TokenKind::Ident, what)?;
        Ok(Ident {
            name: self.src[t.span.start..t.span.end].to_string(),
            span: t.span,
        })
    }

    /// After an error in what starts at token `start`, moves past the closer of the outermost
    /// `(`, `[` or `{` opened since `start` and still open, so the skipping that follows can't
    /// take that closer for the end of the enclosing block.
    fn resync(&mut self, start: usize) {
        let mut i = start;
        while i < self.pos {
            match self.closers[i] {
                Some(close) if close >= self.pos => {
                    self.pos = close + 1;
                    return;
                }
                Some(close) => i = close + 1,
                None => i += 1,
            }
        }
    }

    /// Skips to the next item at brace depth zero.
    fn skip_item(&mut self) {
        let mut depth = 0usize;
        loop {
            match self.peek() {
                TokenKind::Eof => return,
                kind if depth == 0 && (starts_item(kind) || kind == TokenKind::Const) => return,
                TokenKind::LBrace => depth += 1,
                TokenKind::RBrace => depth = depth.saturating_sub(1),
                _ => {}
            }
            self.next();
        }
    }

    /// Skips past the next `;` or `{ ... }` that ends a statement, or up to a token that ends the
    /// enclosing block.
    fn skip_stmt(&mut self) {
        let mut depth = 0usize;
        loop {
            match self.peek() {
                TokenKind::Semi if depth == 0 => {
                    self.next();
                    return;
                }
                TokenKind::RBrace if depth == 0 => return,
                kind if kind == TokenKind::Eof || starts_item(kind) => return,
                TokenKind::LBrace => {
                    depth += 1;
                    self.next();
                }
                TokenKind::RBrace => {
                    depth -= 1;
                    self.next();
                    if depth == 0 && !matches!(self.peek(), TokenKind::Else | TokenKind::Semi) {
                        return;
                    }
                }
                _ => {
                    self.next();
                }
            }
        }
    }

    fn func(&mut self) -> Result<Func, Diagnostic> {
        let is_run = self.next().kind == TokenKind::Run;
        let name = self.ident("function name")?;
        self.expect(TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        loop {
            if self.peek() == TokenKind::RParen {
                self.next();
                break;
            }
            let name = self.ident("parameter name")?;
            self.expect(TokenKind::Colon, "':'")?;
            let (ty, ty_span) = self.ty()?;
            params.push(Param { name, ty, ty_span });
            if !self.list_separator()? {
                break;
            }
        }
        self.expect(TokenKind::Arrow, "'->'")?;
        let (ret, ret_span) = self.ty()?;
        let (body, end) = self.block()?;
        Ok(Func {
            is_run,
            name,
            params,
            ret,
            ret_span,
            body,
            end,
        })
    }

    /// Parses `{ statements }`. Returns the statements and the closing brace.
    fn block(&mut self) -> Result<(Vec<Stmt>, Span), Diagnostic> {
        self.expect(TokenKind::LBrace, "'{'")?;
        let mut stmts = Vec::new();
        while !matches!(self.peek(), TokenKind::RBrace | TokenKind::Eof)
            && !starts_item(self.peek())
        {
            let start = self.pos;
            match self.stmt() {
                Ok(s) => stmts.push(s),
                Err(e) => {
                    self.diags.push(e);
                    self.resync(start);
                    self.skip_stmt();
                }
            }
        }
        let end = self.expect(TokenKind::RBrace, "'}'")?.span;
        Ok((stmts, end))
    }

    /// Consumes the `,` or `)` after a list element. Returns whether more elements follow.
    fn list_separator(&mut self) -> Result<bool, Diagnostic> {
        if self.peek() != TokenKind::Comma {
            self.expect(TokenKind::RParen, "',' or ')'")?;
            return Ok(false);
        }
        let comma = self.next();
        if self.peek() == TokenKind::RParen {
            self.diags
                .push(Diagnostic::warning(comma.span, "trailing comma"));
        }
        Ok(true)
    }

    fn global(&mut self) -> Result<Global, Diagnostic> {
        self.next();
        let name = self.ident("name")?;
        self.expect(TokenKind::Colon, "':'")?;
        let (ty, ty_span) = self.ty()?;
        let init = self.const_init(&name)?;
        self.semi()?;
        Ok(Global {
            name,
            ty,
            ty_span,
            init,
        })
    }

    fn const_init(&mut self, name: &Ident) -> Result<Expr, Diagnostic> {
        if self.peek() != TokenKind::Eq {
            let message = format!("const '{}' must be initialized", name.name);
            return Err(Diagnostic::error(name.span, message));
        }
        self.next();
        if self.peek() == TokenKind::Undef {
            return Err(self.error_here("a const cannot be 'undef'"));
        }
        self.expr()
    }

    fn semi(&mut self) -> Result<(), Diagnostic> {
        if self.peek() == TokenKind::Eq || compound_op(self.peek()).is_some() {
            return Err(self.error_here("assignment is not an expression"));
        }
        if self.peek() != TokenKind::Semi {
            // Point just past the previous token, where the `;` belongs.
            let end = self.tokens[self.pos - 1].span.end;
            return Err(Diagnostic::error(Span { start: end, end }, "expected ';'"));
        }
        self.next();
        Ok(())
    }

    fn ty(&mut self) -> Result<(Type, Span), Diagnostic> {
        let t = self.tokens[self.pos];
        if t.kind == TokenKind::Star {
            self.next();
            let is_const = self.peek() == TokenKind::Const;
            if is_const {
                self.next();
            }
            let (to, to_span) = self.ty()?;
            if to == Type::Void {
                self.diags
                    .push(Diagnostic::error(to_span, "cannot point to void"));
            }
            let span = Span {
                start: t.span.start,
                end: to_span.end,
            };
            let k = intern(&mut self.pointers, Pointer { to, is_const });
            return Ok((Type::Ptr(k), span));
        }
        if t.kind == TokenKind::LBracket {
            return self.bracket_type();
        }
        let ty = match t.kind {
            TokenKind::I8 => Type::I8,
            TokenKind::I16 => Type::I16,
            TokenKind::I32 => Type::I32,
            TokenKind::I64 => Type::I64,
            TokenKind::U8 => Type::U8,
            TokenKind::U16 => Type::U16,
            TokenKind::U32 => Type::U32,
            TokenKind::U64 => Type::U64,
            TokenKind::Usize => Type::Usize,
            TokenKind::F32 => Type::F32,
            TokenKind::F64 => Type::F64,
            TokenKind::Bool => Type::Bool,
            TokenKind::Void => Type::Void,
            TokenKind::Ident => self.type_name(t.span),
            _ => return Err(Diagnostic::error(t.span, "expected type")),
        };
        self.next();
        Ok((ty, t.span))
    }

    /// `[T, N]`, `[T]` or `[const T]`: a type then `,` is an array, a type then `]` a slice.
    fn bracket_type(&mut self) -> Result<(Type, Span), Diagnostic> {
        let start = self.next().span.start;
        let const_span = (self.peek() == TokenKind::Const).then(|| self.next().span);
        let (elem, elem_span) = self.ty()?;
        if elem == Type::Void {
            let error = Diagnostic::error(elem_span, "element type cannot be void");
            self.diags.push(error);
        }
        if self.peek() != TokenKind::Comma {
            let end = self.expect(TokenKind::RBracket, "',' or ']'")?.span.end;
            let k = intern(
                &mut self.slices,
                Slice {
                    elem,
                    is_const: const_span.is_some(),
                },
            );
            return Ok((Type::Slice(k), Span { start, end }));
        }
        self.next();
        let len = self.expr()?;
        let end = self.expect(TokenKind::RBracket, "']'")?.span.end;
        if let Some(span) = const_span {
            let message = "array elements cannot be const; the binding decides";
            self.diags.push(Diagnostic::error(span, message));
        }
        let span = Span { start, end };
        self.array_exprs.push(ArrayExpr {
            elem,
            elem_span,
            len,
            resolved: None,
        });
        Ok((Type::ArrayExpr(self.array_exprs.len() - 1), span))
    }

    /// The `Type::Named` for the type name at `span`.
    fn type_name(&mut self, span: Span) -> Type {
        let name = &self.src[span.start..span.end];
        let id = match self.type_names.iter().position(|n| n == name) {
            Some(id) => id,
            None => {
                self.type_names.push(name.to_string());
                self.type_names.len() - 1
            }
        };
        Type::Named(id)
    }

    /// `enum Name: T { Variant, Variant = value, default Variant }`.
    fn enum_decl(&mut self) -> Result<Enum, Diagnostic> {
        self.next();
        let name = self.ident("enum name")?;
        self.expect(TokenKind::Colon, "':' and a backing type")?;
        let (backing, backing_span) = self.ty()?;
        self.expect(TokenKind::LBrace, "'{'")?;
        let mut variants = Vec::new();
        let mut default = None;
        // Each `default` keyword, and whether an entry follows it.
        let mut defaults: Vec<(Span, bool)> = Vec::new();
        while self.peek() != TokenKind::RBrace {
            let first = self.ident("variant name")?;
            if let Some(last) = defaults.last_mut() {
                last.1 = true;
            }
            // `default` is a keyword only here, as the first word of an entry.
            if first.name == "default" && self.peek() == TokenKind::Ident {
                defaults.push((first.span, false));
                default = Some(self.ident("variant name")?);
            } else {
                let init = if self.peek() == TokenKind::Eq {
                    self.next();
                    Some(self.expr()?)
                } else {
                    None
                };
                variants.push(Variant {
                    name: first,
                    init,
                    value: 0,
                });
            }
            self.arm_separator()?;
        }
        self.next();
        for (span, followed) in defaults {
            if followed {
                let error = Diagnostic::error(span, "'default' must be the last entry");
                self.diags.push(error);
            }
        }
        Ok(Enum {
            name,
            backing,
            backing_span,
            variants,
            default,
            fill: None,
        })
    }

    /// `struct Name { field: T, field: const T = default }`.
    fn struct_decl(&mut self) -> Result<Struct, Diagnostic> {
        self.next();
        let name = self.ident("struct name")?;
        self.expect(TokenKind::LBrace, "'{'")?;
        let mut fields = Vec::new();
        while self.peek() != TokenKind::RBrace {
            let name = self.ident("field name")?;
            self.expect(TokenKind::Colon, "':'")?;
            let is_const = self.peek() == TokenKind::Const;
            if is_const {
                self.next();
            }
            let (ty, ty_span) = self.ty()?;
            let default = if self.peek() == TokenKind::Eq {
                self.next();
                Some(self.expr()?)
            } else {
                None
            };
            fields.push(Field {
                name,
                is_const,
                ty,
                ty_span,
                default,
                fill: None,
            });
            self.arm_separator()?;
        }
        self.next();
        Ok(Struct { name, fields })
    }

    fn stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.tokens[self.pos].span;
        let kind = match self.peek() {
            TokenKind::Const | TokenKind::Var => {
                let mutable = self.next().kind == TokenKind::Var;
                let name = self.ident("name")?;
                self.expect(TokenKind::Colon, "':'")?;
                let (ty, ty_span) = self.ty()?;
                let mut undef = false;
                let init = if !mutable {
                    Some(self.const_init(&name)?)
                } else if self.peek() != TokenKind::Eq {
                    None
                } else if self.tokens[self.pos + 1].kind == TokenKind::Undef {
                    self.pos += 2;
                    undef = true;
                    if self.peek() != TokenKind::Semi {
                        let message = "'undef' cannot be part of an expression";
                        return Err(self.error_here(message));
                    }
                    None
                } else {
                    self.next();
                    Some(self.expr()?)
                };
                StmtKind::Local {
                    mutable,
                    name,
                    ty,
                    ty_span,
                    init,
                    undef,
                }
            }
            TokenKind::If => return self.if_stmt(),
            TokenKind::While => return self.while_stmt(),
            TokenKind::Match => return self.match_stmt(),
            _ => self.simple_stmt()?,
        };
        self.semi()?;
        Ok(Stmt { kind, span })
    }

    /// A `return`, `break`, `continue`, assignment or call, without what ends it.
    fn simple_stmt(&mut self) -> Result<StmtKind, Diagnostic> {
        Ok(match self.peek() {
            TokenKind::Return => {
                self.next();
                if matches!(
                    self.peek(),
                    TokenKind::Semi | TokenKind::Comma | TokenKind::RBrace
                ) {
                    StmtKind::Return(None)
                } else {
                    StmtKind::Return(Some(self.expr()?))
                }
            }
            TokenKind::Break => {
                self.next();
                StmtKind::Break
            }
            TokenKind::Continue => {
                self.next();
                StmtKind::Continue
            }
            _ => {
                let e = self.expr()?;
                if e.is_place() && self.at_assign_op() {
                    return self.assignment_rest(e);
                }
                if !matches!(e.kind, ExprKind::Call { .. } | ExprKind::Builtin { .. }) {
                    return Err(Diagnostic::error(
                        e.span,
                        "expression statement must be a call",
                    ));
                }
                StmtKind::Expr(e)
            }
        })
    }

    fn at_assign_op(&self) -> bool {
        self.peek() == TokenKind::Eq || compound_op(self.peek()).is_some()
    }

    /// `target = value` or `target op= value`, without the `;`.
    fn assignment(&mut self) -> Result<StmtKind, Diagnostic> {
        let start = self.tokens[self.pos].span;
        let target = self.expr()?;
        if !target.is_place() || !self.at_assign_op() {
            return Err(Diagnostic::error(start, "expected assignment"));
        }
        self.assignment_rest(target)
    }

    /// The `=` or `op=` and the value after an assignment's target.
    fn assignment_rest(&mut self, target: Expr) -> Result<StmtKind, Diagnostic> {
        let t = self.next();
        let op = compound_op(t.kind).map(|op| (op, t.span));
        let value = self.expr()?;
        Ok(StmtKind::Assign { target, op, value })
    }

    fn if_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.next().span;
        let mut branches = Vec::new();
        let mut els = None;
        loop {
            let cond = self.condition()?;
            let (body, _) = self.block()?;
            branches.push((cond, body));
            if self.peek() != TokenKind::Else {
                break;
            }
            self.next();
            if self.peek() != TokenKind::If {
                els = Some(self.block()?.0);
                break;
            }
            self.next();
        }
        Ok(Stmt {
            kind: StmtKind::If { branches, els },
            span,
        })
    }

    fn while_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.next().span;
        let cond = self.condition()?;
        let mut step = Vec::new();
        if self.peek() == TokenKind::Colon {
            self.next();
            self.expect(TokenKind::LParen, "'('")?;
            loop {
                let span = self.tokens[self.pos].span;
                let kind = self.assignment()?;
                step.push(Stmt { kind, span });
                if !self.list_separator()? {
                    break;
                }
                if self.peek() == TokenKind::RParen {
                    self.next();
                    break;
                }
            }
        }
        let (body, _) = self.block()?;
        Ok(Stmt {
            kind: StmtKind::While { cond, step, body },
            span,
        })
    }

    fn match_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.next().span;
        let scrutinee = self.condition()?;
        self.expect(TokenKind::LBrace, "'{'")?;
        let mut arms = Vec::new();
        while !matches!(self.peek(), TokenKind::RBrace | TokenKind::Eof)
            && !starts_item(self.peek())
        {
            let start = self.pos;
            match self.stmt_arm() {
                Ok(arm) => arms.push(arm),
                Err(e) => {
                    self.diags.push(e);
                    self.resync(start);
                    self.skip_arm();
                }
            }
        }
        self.expect(TokenKind::RBrace, "'}'")?;
        Ok(Stmt {
            kind: StmtKind::Match { scrutinee, arms },
            span,
        })
    }

    fn stmt_arm(&mut self) -> Result<Arm<Vec<Stmt>>, Diagnostic> {
        let (patterns, span) = self.arm_patterns()?;
        self.expect(TokenKind::FatArrow, "'=>'")?;
        let body = match self.peek() {
            TokenKind::LBrace => {
                let (body, _) = self.block()?;
                if self.peek() == TokenKind::Comma {
                    self.next();
                }
                body
            }
            TokenKind::Const
            | TokenKind::Var
            | TokenKind::If
            | TokenKind::While
            | TokenKind::Match => {
                return Err(self.error_here("this match arm needs braces"));
            }
            _ => {
                let span = self.tokens[self.pos].span;
                let kind = self.simple_stmt()?;
                self.arm_separator()?;
                vec![Stmt { kind, span }]
            }
        };
        Ok(Arm {
            patterns,
            span,
            body,
        })
    }

    /// Consumes the `,` after a match arm or an entry in braces, which is optional after the last one.
    fn arm_separator(&mut self) -> Result<(), Diagnostic> {
        if self.peek() != TokenKind::RBrace {
            self.expect(TokenKind::Comma, "',' or '}'")?;
        }
        Ok(())
    }

    /// Skips past the rest of a statement-form arm.
    fn skip_arm(&mut self) {
        let mut depth = 0usize;
        loop {
            match self.peek() {
                kind if kind == TokenKind::Eof || starts_item(kind) => return,
                TokenKind::RBrace if depth == 0 => return,
                TokenKind::Comma if depth == 0 => {
                    self.next();
                    return;
                }
                TokenKind::LBrace => depth += 1,
                TokenKind::RBrace => {
                    depth -= 1;
                    if depth == 0 {
                        self.next();
                        if self.peek() == TokenKind::Comma {
                            self.next();
                        }
                        return;
                    }
                }
                _ => {}
            }
            self.next();
        }
    }

    fn match_expr(&mut self) -> Result<Expr, Diagnostic> {
        let start = self.next().span.start;
        let scrutinee = self.condition()?;
        self.expect(TokenKind::LBrace, "'{'")?;
        let mut arms = Vec::new();
        while self.peek() != TokenKind::RBrace {
            let (patterns, span) = self.arm_patterns()?;
            self.expect(TokenKind::FatArrow, "'=>'")?;
            let body = self.expr()?;
            self.arm_separator()?;
            arms.push(Arm {
                patterns,
                span,
                body,
            });
        }
        let end = self.next().span.end;
        let kind = ExprKind::Match {
            scrutinee: Box::new(scrutinee),
            arms,
        };
        Ok(Expr::new(kind, Span { start, end }))
    }

    /// An arm's `|`-separated patterns, or none for `else`, and the span of the first one.
    fn arm_patterns(&mut self) -> Result<(Vec<Pattern>, Span), Diagnostic> {
        if self.peek() == TokenKind::Else {
            return Ok((Vec::new(), self.next().span));
        }
        let mut patterns = vec![self.pattern()?];
        while self.peek() == TokenKind::Pipe {
            self.next();
            patterns.push(self.pattern()?);
        }
        let span = patterns[0].span;
        Ok((patterns, span))
    }

    fn pattern(&mut self) -> Result<Pattern, Diagnostic> {
        let lo = self.pattern_value()?;
        let inclusive = match self.peek() {
            TokenKind::DotDot => false,
            TokenKind::DotDotEq => true,
            _ => {
                return Ok(Pattern {
                    span: lo.span,
                    kind: PatternKind::Value(lo),
                    interval: None,
                });
            }
        };
        self.next();
        let hi = self.pattern_value()?;
        let span = Span {
            start: lo.span.start,
            end: hi.span.end,
        };
        Ok(Pattern {
            kind: PatternKind::Range { lo, hi, inclusive },
            span,
            interval: None,
        })
    }

    /// A literal, a negated number literal, or a name.
    fn pattern_value(&mut self) -> Result<Expr, Diagnostic> {
        match self.peek() {
            TokenKind::Minus
                if matches!(
                    self.tokens[self.pos + 1].kind,
                    TokenKind::Int | TokenKind::Float
                ) =>
            {
                self.unary()
            }
            TokenKind::Int
            | TokenKind::Float
            | TokenKind::Char
            | TokenKind::True
            | TokenKind::False => self.primary(),
            TokenKind::Ident if self.tokens[self.pos + 1].kind == TokenKind::ColonColon => {
                self.primary()
            }
            TokenKind::Ident => {
                let name = self.ident("name")?;
                Ok(Expr::new(ExprKind::Name(name.name), name.span))
            }
            _ => Err(self.error_here("expected pattern")),
        }
    }

    /// `( expr )` after `if`, `while` or `match`.
    fn condition(&mut self) -> Result<Expr, Diagnostic> {
        self.expect(TokenKind::LParen, "'('")?;
        let cond = self.expr()?;
        self.expect(TokenKind::RParen, "')'")?;
        Ok(cond)
    }

    fn expr(&mut self) -> Result<Expr, Diagnostic> {
        self.binary(1)
    }

    /// Precedence climbing over the binary levels; `cast` handles the tighter ones.
    fn binary(&mut self, min_prec: u8) -> Result<Expr, Diagnostic> {
        let mut lhs = self.cast()?;
        while let Some((op, prec)) = binop(self.peek())
            && prec >= min_prec
        {
            let op_span = self.next().span;
            let rhs = self.binary(prec + 1)?;
            let span = Span {
                start: lhs.span.start,
                end: rhs.span.end,
            };
            let kind = ExprKind::Binary {
                op,
                op_span,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
            lhs = Expr::new(kind, span);
            if op.is_comparison() && binop(self.peek()).is_some_and(|(o, _)| o.is_comparison()) {
                return Err(self.error_here("comparison operators cannot be chained"));
            }
        }
        Ok(lhs)
    }

    /// `as` and `as!` bind tighter than every binary operator and looser than unary ones.
    fn cast(&mut self) -> Result<Expr, Diagnostic> {
        let mut e = self.unary()?;
        while matches!(self.peek(), TokenKind::As | TokenKind::AsBang) {
            let op = self.next();
            let (ty, ty_span) = self.ty()?;
            let span = Span {
                start: e.span.start,
                end: ty_span.end,
            };
            let kind = ExprKind::Cast {
                operand: Box::new(e),
                ty,
                ty_span,
                lossy: op.kind == TokenKind::AsBang,
                op_span: op.span,
            };
            e = Expr::new(kind, span);
        }
        Ok(e)
    }

    /// `-`, `!` and `&`. The operand of `&` is everything after it at this level, so `&s.x` is
    /// the address of field `x`.
    fn unary(&mut self) -> Result<Expr, Diagnostic> {
        let op = match self.peek() {
            TokenKind::Minus => Some(UnaryOp::Neg),
            TokenKind::Bang => Some(UnaryOp::Not),
            TokenKind::Amp => None,
            _ => return self.postfix(),
        };
        let start = self.next().span.start;
        let operand = Box::new(self.unary()?);
        let span = Span {
            start,
            end: operand.span.end,
        };
        let kind = match op {
            Some(op) => ExprKind::Unary { op, operand },
            None => ExprKind::Addr { operand },
        };
        Ok(Expr::new(kind, span))
    }

    /// A primary expression or a dereference, then any `.field`s, `.len()`s, and `[...]`s, which
    /// bind tighter than unary operators.
    fn postfix(&mut self) -> Result<Expr, Diagnostic> {
        let mut e = if self.peek() == TokenKind::Star {
            self.deref()?
        } else {
            self.primary()?
        };
        loop {
            let start = e.span.start;
            e = match self.peek() {
                TokenKind::Dot => {
                    self.next();
                    let name = self.ident("field name")?;
                    if name.name == "len" && self.peek() == TokenKind::LParen {
                        self.next();
                        let end = self.expect(TokenKind::RParen, "')'")?.span.end;
                        let kind = ExprKind::Len { base: Box::new(e) };
                        Expr::new(kind, Span { start, end })
                    } else {
                        let span = Span {
                            start,
                            end: name.span.end,
                        };
                        let kind = ExprKind::Field {
                            base: Box::new(e),
                            name,
                            index: None,
                        };
                        Expr::new(kind, span)
                    }
                }
                TokenKind::LBracket => self.index(e)?,
                _ => return Ok(e),
            };
        }
    }

    /// `[index]` or `[lo..hi]` and the other range forms, after `base`.
    fn index(&mut self, base: Expr) -> Result<Expr, Diagnostic> {
        self.next();
        let start = base.span.start;
        let lo = if matches!(self.peek(), TokenKind::DotDot | TokenKind::DotDotEq) {
            None
        } else {
            let lo = self.expr()?;
            if self.peek() == TokenKind::RBracket {
                let end = self.next().span.end;
                let kind = ExprKind::Index {
                    base: Box::new(base),
                    index: Box::new(lo),
                };
                return Ok(Expr::new(kind, Span { start, end }));
            }
            Some(Box::new(lo))
        };
        let inclusive = match self.peek() {
            TokenKind::DotDot => false,
            TokenKind::DotDotEq => true,
            _ => return Err(self.error_here("expected ']' or '..'")),
        };
        self.next();
        let hi = if self.peek() == TokenKind::RBracket {
            if inclusive {
                return Err(self.error_here("expected the end of the range after '..='"));
            }
            None
        } else {
            Some(Box::new(self.expr()?))
        };
        let end = self.expect(TokenKind::RBracket, "']'")?.span.end;
        let kind = ExprKind::Slice {
            base: Box::new(base),
            lo,
            hi,
            inclusive,
        };
        Ok(Expr::new(kind, Span { start, end }))
    }

    /// `[a, b, c]` or `[value, ..]`.
    fn array_lit(&mut self) -> Result<Expr, Diagnostic> {
        let start = self.next().span.start;
        if self.peek() == TokenKind::RBracket {
            return Err(self.error_here("array literal cannot be empty"));
        }
        let first = self.expr()?;
        let mut elems = vec![first];
        while self.peek() == TokenKind::Comma {
            self.next();
            match self.peek() {
                TokenKind::RBracket => break,
                TokenKind::DotDot if elems.len() == 1 => {
                    self.next();
                    let end = self.expect(TokenKind::RBracket, "']'")?.span.end;
                    let kind = ExprKind::ArrayFill(Box::new(elems.remove(0)));
                    return Ok(Expr::new(kind, Span { start, end }));
                }
                TokenKind::DotDot => {
                    let message = "'..' fills from a single value: write '[v, ..]'";
                    return Err(self.error_here(message));
                }
                _ => elems.push(self.expr()?),
            }
        }
        let end = self.expect(TokenKind::RBracket, "',' or ']'")?.span.end;
        Ok(Expr::new(ExprKind::ArrayLit(elems), Span { start, end }))
    }

    /// `*` and the nearest operand: another dereference or a primary expression, but not the
    /// `.field`s after it, so `*p.x` is `(*p).x`.
    fn deref(&mut self) -> Result<Expr, Diagnostic> {
        let start = self.next().span.start;
        let operand = if self.peek() == TokenKind::Star {
            self.deref()?
        } else {
            self.primary()?
        };
        let span = Span {
            start,
            end: operand.span.end,
        };
        let kind = ExprKind::Deref {
            operand: Box::new(operand),
        };
        Ok(Expr::new(kind, span))
    }

    /// `Name { field: value, ... }`, after the name at `ty_span`.
    fn struct_lit(&mut self, ty_span: Span) -> Result<Expr, Diagnostic> {
        self.next();
        let mut fields = Vec::new();
        while self.peek() != TokenKind::RBrace {
            let name = self.ident("field name")?;
            self.expect(TokenKind::Colon, "':'")?;
            let value = self.expr()?;
            fields.push(FieldInit {
                name,
                value,
                index: None,
            });
            self.arm_separator()?;
        }
        let end = self.next().span.end;
        let kind = ExprKind::StructLit {
            ty: self.type_name(ty_span),
            ty_span,
            fields,
        };
        let span = Span {
            start: ty_span.start,
            end,
        };
        Ok(Expr::new(kind, span))
    }

    fn primary(&mut self) -> Result<Expr, Diagnostic> {
        let t = self.tokens[self.pos];
        let kind = match t.kind {
            TokenKind::Int => {
                self.next();
                let value = self.src[t.span.start..t.span.end]
                    .parse()
                    .map_err(|_| Diagnostic::error(t.span, "integer literal too large"))?;
                ExprKind::Int(value)
            }
            TokenKind::Float => {
                self.next();
                ExprKind::Float(self.src[t.span.start..t.span.end].to_string())
            }
            TokenKind::Char => {
                self.next();
                ExprKind::Char(self.literal(t)[0])
            }
            TokenKind::Str => {
                self.next();
                ExprKind::Str(self.literal(t))
            }
            TokenKind::LBracket => return self.array_lit(),
            TokenKind::Undef => {
                let message = "'undef' can only initialize a 'var'";
                return Err(Diagnostic::error(t.span, message));
            }
            TokenKind::True | TokenKind::False => {
                self.next();
                ExprKind::Bool(t.kind == TokenKind::True)
            }
            TokenKind::Ident => {
                let name = self.ident("name")?;
                match self.peek() {
                    TokenKind::ColonColon => {
                        self.next();
                        let variant = self.ident("variant name")?;
                        let span = Span {
                            start: t.span.start,
                            end: variant.span.end,
                        };
                        let kind = ExprKind::Variant {
                            ty: self.type_name(t.span),
                            ty_span: t.span,
                            name: variant,
                        };
                        return Ok(Expr::new(kind, span));
                    }
                    // Conditions are always in parentheses, so a name before `{` is a literal.
                    TokenKind::LBrace => return self.struct_lit(t.span),
                    TokenKind::LParen => {}
                    _ => return Ok(Expr::new(ExprKind::Name(name.name), t.span)),
                }
                let args = self.args()?;
                let span = Span {
                    start: t.span.start,
                    end: self.tokens[self.pos - 1].span.end,
                };
                return Ok(Expr::new(ExprKind::Call { name, args }, span));
            }
            TokenKind::Builtin => {
                self.next();
                let name = Ident {
                    name: self.src[t.span.start + 1..t.span.end].to_string(),
                    span: t.span,
                };
                let args = self.args()?;
                let span = Span {
                    start: t.span.start,
                    end: self.tokens[self.pos - 1].span.end,
                };
                return Ok(Expr::new(ExprKind::Builtin { name, args }, span));
            }
            TokenKind::If => {
                self.next();
                let cond = self.condition()?;
                let then = self.expr()?;
                self.expect(TokenKind::Else, "'else'")?;
                // A full expression, so `else` extends as far right as possible.
                let els = self.expr()?;
                let span = Span {
                    start: t.span.start,
                    end: els.span.end,
                };
                let kind = ExprKind::If {
                    cond: Box::new(cond),
                    then: Box::new(then),
                    els: Box::new(els),
                };
                return Ok(Expr::new(kind, span));
            }
            TokenKind::Match => return self.match_expr(),
            TokenKind::LParen => {
                self.next();
                let inner = self.expr()?;
                let close = self.expect(TokenKind::RParen, "')'")?;
                let span = Span {
                    start: t.span.start,
                    end: close.span.end,
                };
                return Ok(Expr { span, ..inner });
            }
            _ => return Err(Diagnostic::error(t.span, "expected expression")),
        };
        Ok(Expr::new(kind, t.span))
    }

    /// The bytes of the char or string literal `t`.
    fn literal(&self, t: Token) -> Vec<u8> {
        unescape(&self.src[t.span.start + 1..t.span.end - 1]).expect("the lexer checked escapes")
    }

    /// `( args )` after a function or builtin name.
    fn args(&mut self) -> Result<Vec<Expr>, Diagnostic> {
        self.expect(TokenKind::LParen, "'('")?;
        let mut args = Vec::new();
        loop {
            if self.peek() == TokenKind::RParen {
                self.next();
                break;
            }
            args.push(self.expr()?);
            if !self.list_separator()? {
                break;
            }
        }
        Ok(args)
    }
}

fn compound_op(kind: TokenKind) -> Option<BinOp> {
    Some(match kind {
        TokenKind::PlusEq => BinOp::Add,
        TokenKind::MinusEq => BinOp::Sub,
        TokenKind::StarEq => BinOp::Mul,
        TokenKind::SlashEq => BinOp::Div,
        TokenKind::PercentEq => BinOp::Rem,
        _ => return None,
    })
}

/// Binary operator and its precedence; higher binds tighter.
fn binop(kind: TokenKind) -> Option<(BinOp, u8)> {
    Some(match kind {
        TokenKind::OrOr => (BinOp::Or, 1),
        TokenKind::AndAnd => (BinOp::And, 2),
        TokenKind::EqEq => (BinOp::Eq, 3),
        TokenKind::BangEq => (BinOp::Ne, 3),
        TokenKind::Lt => (BinOp::Lt, 3),
        TokenKind::Le => (BinOp::Le, 3),
        TokenKind::Gt => (BinOp::Gt, 3),
        TokenKind::Ge => (BinOp::Ge, 3),
        TokenKind::Plus => (BinOp::Add, 4),
        TokenKind::Minus => (BinOp::Sub, 4),
        TokenKind::Star => (BinOp::Mul, 5),
        TokenKind::Slash => (BinOp::Div, 5),
        TokenKind::Percent => (BinOp::Rem, 5),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer;

    /// Parses `src` as the body of a function and returns its statements and pointer types.
    fn body(src: &str) -> (Vec<Stmt>, Vec<Pointer>) {
        let src = format!("fn f() -> void {{ {src} }}");
        let mut diags = Vec::new();
        let tokens = lexer::lex(&src, &mut diags);
        let mut program = parse(&src, &tokens, &mut diags);
        let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
        assert!(messages.is_empty(), "{messages:?}");
        (program.funcs.remove(0).body, program.pointers)
    }

    /// The expression `src` as an s-expression.
    fn expr(src: &str) -> String {
        let (mut stmts, _) = body(&format!("return {src};"));
        let StmtKind::Return(Some(e)) = stmts.remove(0).kind else {
            unreachable!("a return statement")
        };
        show(&e)
    }

    /// The target of the assignment statement `src`, as an s-expression.
    fn target(src: &str) -> String {
        let (mut stmts, _) = body(src);
        let StmtKind::Assign { target, .. } = stmts.remove(0).kind else {
            panic!("not an assignment: {src}")
        };
        show(&target)
    }

    fn show(e: &Expr) -> String {
        match &e.kind {
            ExprKind::Name(n) => n.clone(),
            ExprKind::Int(v) => v.to_string(),
            ExprKind::Call { name, args } => {
                let args: Vec<String> = args.iter().map(show).collect();
                format!("{}({})", name.name, args.join(" "))
            }
            ExprKind::Field { base, name, .. } => format!("(. {} {})", show(base), name.name),
            ExprKind::Deref { operand } => format!("(deref {})", show(operand)),
            ExprKind::Addr { operand } => format!("(addr {})", show(operand)),
            ExprKind::Unary { op, operand } => {
                let op = match op {
                    UnaryOp::Neg => "-",
                    UnaryOp::Not => "!",
                };
                format!("({op} {})", show(operand))
            }
            ExprKind::Binary { op, lhs, rhs, .. } => {
                format!("({op} {} {})", show(lhs), show(rhs))
            }
            ExprKind::Cast { operand, .. } => format!("(as {})", show(operand)),
            ExprKind::Index { base, index } => format!("(index {} {})", show(base), show(index)),
            ExprKind::Slice {
                base,
                lo,
                hi,
                inclusive,
            } => {
                let end = |e: &Option<Box<Expr>>| e.as_deref().map_or("_".to_string(), show);
                let op = if *inclusive { "..=" } else { ".." };
                format!("(slice {} {}{op}{})", show(base), end(lo), end(hi))
            }
            ExprKind::Len { base } => format!("(len {})", show(base)),
            ExprKind::ArrayLit(elems) => {
                let elems: Vec<String> = elems.iter().map(show).collect();
                format!("[{}]", elems.join(" "))
            }
            ExprKind::ArrayFill(value) => format!("[{} ..]", show(value)),
            _ => unreachable!("not used in these tests"),
        }
    }

    #[test]
    fn deref_binds_before_fields() {
        assert_eq!(expr("*p"), "(deref p)");
        assert_eq!(expr("*p.x"), "(. (deref p) x)");
        assert_eq!(expr("*p.x.y"), "(. (. (deref p) x) y)");
        assert_eq!(expr("*f().x"), "(. (deref f()) x)");
        assert_eq!(expr("*(s.ptr)"), "(deref (. s ptr))");
        assert_eq!(
            expr("*(*a.next).value"),
            "(. (deref (. (deref a) next)) value)"
        );
        assert_eq!(expr("**pp"), "(deref (deref pp))");
        assert_eq!(expr("**pp.x"), "(. (deref (deref pp)) x)");
    }

    #[test]
    fn deref_and_binary_star() {
        assert_eq!(expr("a * *p"), "(* a (deref p))");
        assert_eq!(expr("a**p"), "(* a (deref p))");
        assert_eq!(expr("*p * *q"), "(* (deref p) (deref q))");
        assert_eq!(expr("*r.w * *r.h"), "(* (. (deref r) w) (. (deref r) h))");
        assert_eq!(expr("*p + 1"), "(+ (deref p) 1)");
        assert_eq!(expr("-*p"), "(- (deref p))");
        assert_eq!(expr("!*p.ok"), "(! (. (deref p) ok))");
        assert_eq!(expr("*p.x as i64"), "(as (. (deref p) x))");
    }

    #[test]
    fn addr_takes_the_whole_chain() {
        assert_eq!(expr("&x"), "(addr x)");
        assert_eq!(expr("&s.x"), "(addr (. s x))");
        assert_eq!(expr("&s.origin.x"), "(addr (. (. s origin) x))");
        assert_eq!(expr("&*p.x"), "(addr (. (deref p) x))");
        assert_eq!(expr("&*p"), "(addr (deref p))");
        assert_eq!(expr("&f().x"), "(addr (. f() x))");
        assert_eq!(expr("&a == &b"), "(== (addr a) (addr b))");
        assert_eq!(expr("f(&x, &s.y)"), "f((addr x) (addr (. s y)))");
    }

    #[test]
    fn assignment_targets() {
        assert_eq!(target("x = 1;"), "x");
        assert_eq!(target("s.a.b = 1;"), "(. (. s a) b)");
        assert_eq!(target("*p = 1;"), "(deref p)");
        assert_eq!(target("*p.x = 1;"), "(. (deref p) x)");
        assert_eq!(target("*p.x += 1;"), "(. (deref p) x)");
        assert_eq!(target("**pp = 1;"), "(deref (deref pp))");
        assert_eq!(target("*(s.ptr) = 1;"), "(deref (. s ptr))");
        assert_eq!(target("*p *= *q;"), "(deref p)");
        assert_eq!(target("a[i] = 1;"), "(index a i)");
        assert_eq!(target("*p[i] += 1;"), "(index (deref p) i)");
        assert_eq!(target("s.items[0].x = 1;"), "(. (index (. s items) 0) x)");
        assert_eq!(target("f()[0] = 1;"), "(index f() 0)");
    }

    #[test]
    fn pointer_types() {
        let (stmts, pointers) =
            body("var a: **i32 = x; var b: *const *i32 = x; var c: **const i32 = x;");
        let show = |ty: Type| {
            let mut s = String::new();
            let mut ty = ty;
            while let Type::Ptr(k) = ty {
                s.push_str(if pointers[k].is_const { "*const " } else { "*" });
                ty = pointers[k].to;
            }
            s + &ty.to_string()
        };
        let types: Vec<String> = stmts
            .iter()
            .map(|s| match s.kind {
                StmtKind::Local { ty, .. } => show(ty),
                _ => unreachable!("only locals"),
            })
            .collect();
        assert_eq!(types, ["**i32", "*const *i32", "**const i32"]);
    }

    #[test]
    fn index_binds_like_fields() {
        assert_eq!(expr("a[i]"), "(index a i)");
        assert_eq!(expr("*p[i]"), "(index (deref p) i)");
        assert_eq!(expr("*p.items[i]"), "(index (. (deref p) items) i)");
        assert_eq!(expr("grid[r][c]"), "(index (index grid r) c)");
        assert_eq!(expr("s.items[2].x"), "(. (index (. s items) 2) x)");
        assert_eq!(expr("&a[i]"), "(addr (index a i))");
        assert_eq!(expr("-a[i] * b[j]"), "(* (- (index a i)) (index b j))");
        assert_eq!(expr("f()[0]"), "(index f() 0)");
        assert_eq!(expr("*(p[i])"), "(deref (index p i))");
        assert_eq!(expr("a[i + 1]"), "(index a (+ i 1))");
    }

    #[test]
    fn ranges_and_len() {
        assert_eq!(expr("a[..]"), "(slice a _.._)");
        assert_eq!(expr("a[1..3]"), "(slice a 1..3)");
        assert_eq!(expr("a[1..=3]"), "(slice a 1..=3)");
        assert_eq!(expr("a[1..]"), "(slice a 1.._)");
        assert_eq!(expr("a[..3]"), "(slice a _..3)");
        assert_eq!(expr("a[..=3]"), "(slice a _..=3)");
        assert_eq!(expr("*p[1..][0]"), "(index (slice (deref p) 1.._) 0)");
        assert_eq!(expr("a.len()"), "(len a)");
        assert_eq!(expr("*p.len()"), "(len (deref p))");
        assert_eq!(expr("a[1..].len() - 1"), "(- (len (slice a 1.._)) 1)");
        assert_eq!(expr("s.len"), "(. s len)");
    }

    #[test]
    fn array_literals() {
        assert_eq!(expr("[1, 2, 3]"), "[1 2 3]");
        assert_eq!(expr("[1, 2,]"), "[1 2]");
        assert_eq!(expr("[0, ..]"), "[0 ..]");
        assert_eq!(expr("[[1, 2], [3, 4]]"), "[[1 2] [3 4]]");
        assert_eq!(expr("[x, ..][0]"), "(index [x ..] 0)");
    }
}
