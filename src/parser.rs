use crate::ast::{
    Alias, Arm, ArrayExpr, BinOp, CatchBody, CatchKind, Enum, ErrorDef, ErrorSet, Expr, ExprKind,
    Fails, Field, FieldInit, Func, Global, Ident, Owner, Param, Pattern, PatternKind, Pointer,
    Program, Slice, Stmt, StmtKind, Struct, Type, TypeName, UnaryOp, Use, UseItems, UsePath,
    Variant, intern,
};
use crate::diag::{Diagnostic, Span};
use crate::lexer::unescape;
use crate::token::{Token, TokenKind};

/// Parses the file `src` of module `module`, whose spans start at `base`, into `program`.
pub fn parse(
    src: &str,
    base: usize,
    tokens: &[Token],
    diags: &mut Vec<Diagnostic>,
    program: &mut Program,
    module: usize,
) {
    let mut p = Parser {
        src,
        base,
        tokens,
        pos: 0,
        diags,
        program,
        module,
        closers: closers(tokens),
        try_end: None,
        in_struct: None,
    };
    let mut declared = false;
    while p.peek() != TokenKind::Eof {
        let start = p.pos;
        if p.peek() == TokenKind::Use {
            if declared {
                let warning = Diagnostic::warning(
                    p.tokens[p.pos].span,
                    "'use' after a declaration; move it to the top of the file",
                );
                p.diags.push(warning);
            }
            if let Err(e) = p.use_decl() {
                p.diags.push(e);
                p.resync(start);
                p.skip_item();
            }
            continue;
        }
        declared = true;
        let is_pub = p.peek() == TokenKind::Pub;
        if is_pub {
            p.next();
        }
        let item = match p.peek() {
            TokenKind::Run if is_pub => Err(p.error_here("'run' cannot be pub")),
            TokenKind::Fn | TokenKind::Run => p.func(is_pub, None).map(|f| p.program.funcs.push(f)),
            TokenKind::Const => p.global(is_pub),
            TokenKind::Enum => p.enum_decl(is_pub).map(|e| p.program.enums.push(e)),
            TokenKind::Struct => p.struct_decl(is_pub).map(|s| p.program.structs.push(s)),
            TokenKind::Error => p.error_decl(is_pub).map(|e| p.program.errors.push(e)),
            TokenKind::Use => Err(p.error_here("'use' cannot be pub")),
            _ if is_pub => Err(p.error_here("expected 'fn', 'const', 'enum', 'struct' or 'error'")),
            _ => Err(p.error_here(
                "expected 'use', 'pub', 'fn', 'run', 'const', 'enum', 'struct' or 'error'",
            )),
        };
        if let Err(e) = item {
            p.diags.push(e);
            p.resync(start);
            p.skip_item();
        }
    }
}

struct Parser<'a> {
    src: &'a str,
    /// Where the file's spans start.
    base: usize,
    tokens: &'a [Token],
    pos: usize,
    diags: &'a mut Vec<Diagnostic>,
    program: &'a mut Program,
    module: usize,
    /// For each `(`, `[` or `{` token, the index of the token that closes it, if one does.
    closers: Vec<Option<usize>>,
    /// The token right after the last `try` expression, where its operand stopped.
    try_end: Option<usize>,
    /// The struct whose body is being parsed, and its type parameters, which `Self` stands for.
    in_struct: Option<(Ident, Vec<Ident>)>,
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

/// The span from the first name of `path` to its last.
fn path_span(path: &[Ident]) -> Span {
    Span {
        start: path[0].span.start,
        end: path[path.len() - 1].span.end,
    }
}

/// Whether a token starts a top-level item, where error recovery stops.
fn starts_item(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Fn
            | TokenKind::Run
            | TokenKind::Enum
            | TokenKind::Struct
            | TokenKind::Error
            | TokenKind::Use
            | TokenKind::Pub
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

    /// The source text at `span`.
    fn text(&self, span: Span) -> &str {
        &self.src[span.start - self.base..span.end - self.base]
    }

    fn ident(&mut self, what: &str) -> Result<Ident, Diagnostic> {
        let t = self.expect(TokenKind::Ident, what)?;
        Ok(Ident {
            name: self.text(t.span).to_string(),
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

    /// A function, or with `owner`, a function in the body of that struct, whose type parameters
    /// come first in its own.
    fn func(&mut self, is_pub: bool, owner: Option<Owner>) -> Result<Func, Diagnostic> {
        let is_run = self.next().kind == TokenKind::Run;
        let name = self.ident("function name")?;
        self.expect(TokenKind::LParen, "'('")?;
        let mut type_params = match &owner {
            Some(_) => self.in_struct.clone().expect("a struct is open").1,
            None => Vec::new(),
        };
        let mut params: Vec<Param> = Vec::new();
        let mut context = None;
        loop {
            if self.peek() == TokenKind::RParen {
                self.next();
                break;
            }
            if self.peek() == TokenKind::Semi {
                self.context_group(&mut context, params.len())?;
                continue;
            }
            let is_const = self.peek() == TokenKind::Const
                && self.tokens[self.pos + 1].kind == TokenKind::SelfValue;
            if is_const || self.peek() == TokenKind::SelfValue {
                let start = self.next().span;
                let end = if is_const { self.next().span } else { start };
                let span = Span {
                    start: start.start,
                    end: end.end,
                };
                let own = owner.as_ref().map_or(0, |o| o.params);
                if owner.is_none() || !params.is_empty() || type_params.len() > own {
                    let message = "'self' must be the first parameter of a function in a struct";
                    return Err(Diagnostic::error(span, message));
                }
                if self.peek() == TokenKind::Colon {
                    let message = "'self' takes no type: write 'self' or 'const self'";
                    return Err(self.error_here(message));
                }
                let to = self.self_type(span)?;
                let k = intern(&mut self.program.pointers, Pointer { to, is_const });
                params.push(Param {
                    name: Ident {
                        name: "self".to_string(),
                        span: end,
                    },
                    ty: Type::Ptr(k),
                    ty_span: span,
                });
                if self.peek() != TokenKind::Semi && !self.list_separator()? {
                    break;
                }
                continue;
            }
            let name = self.ident("parameter name")?;
            self.expect(TokenKind::Colon, "':'")?;
            let (ty, ty_span) = self.ty()?;
            if ty == Type::Meta {
                // A method's `self` comes before its type parameters.
                if params.iter().any(|p| p.name.name != "self") || context.is_some() {
                    let message = "type parameters must come before every other parameter";
                    self.diags.push(Diagnostic::error(name.span, message));
                }
                type_params.push(name);
            } else {
                params.push(Param { name, ty, ty_span });
            }
            if self.peek() != TokenKind::Semi && !self.list_separator()? {
                break;
            }
        }
        self.expect(TokenKind::Arrow, "'->'")?;
        let fails = self.error_sets()?;
        let (ret, ret_span) = self.ty()?;
        let (body, end) = self.block()?;
        Ok(Func {
            module: self.module,
            is_pub,
            is_run,
            name,
            type_params,
            params,
            context,
            ret,
            ret_span,
            fails,
            body,
            end,
            inst: None,
            owner,
        })
    }

    /// Parses `{ statements }`. Returns the statements and the closing brace.
    fn block(&mut self) -> Result<(Vec<Stmt>, Span), Diagnostic> {
        self.expect(TokenKind::LBrace, "'{'")?;
        let mut stmts = Vec::new();
        while !matches!(self.peek(), TokenKind::RBrace | TokenKind::Eof)
            && (!starts_item(self.peek()) || self.peek() == TokenKind::Use)
        {
            let start = self.pos;
            if self.peek() == TokenKind::Use {
                let message = "'use' is only allowed at the top level";
                self.diags.push(self.error_here(message));
                self.next();
                self.skip_stmt();
                continue;
            }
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
        if matches!(self.peek(), TokenKind::RParen | TokenKind::Semi) {
            self.diags
                .push(Diagnostic::warning(comma.span, "trailing comma"));
        }
        Ok(true)
    }

    /// The `: T` after the name of a const or var, `name`. Without one, a `=` must follow, and the
    /// type is `Type::Infer`, at the name.
    fn annotation(&mut self, name: &Ident) -> Result<(Type, Span), Diagnostic> {
        match self.peek() {
            TokenKind::Colon => {
                self.next();
                self.ty()
            }
            TokenKind::Eq => Ok((Type::Infer, name.span)),
            _ => Err(self.error_here("expected ':' or '='")),
        }
    }

    /// A global const, or a type alias: `const NAME: type = T;`.
    fn global(&mut self, is_pub: bool) -> Result<(), Diagnostic> {
        self.next();
        let name = self.ident("name")?;
        let (ty, ty_span) = self.annotation(&name)?;
        if ty == Type::Meta {
            if self.peek() != TokenKind::Eq {
                let message = format!("const '{}' must be initialized", name.name);
                return Err(Diagnostic::error(name.span, message));
            }
            self.next();
            let (ty, ty_span) = self.ty()?;
            self.semi()?;
            self.program.aliases.push(Alias {
                module: self.module,
                is_pub,
                name,
                ty,
                ty_span,
            });
            return Ok(());
        }
        let init = self.const_init(&name)?;
        self.semi()?;
        self.program.globals.push(Global {
            module: self.module,
            is_pub,
            name,
            ty,
            ty_span,
            init,
        });
        Ok(())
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

    /// The error part of a return type, `!` or `A | B !`, if there is one.
    fn error_sets(&mut self) -> Result<Option<Fails>, Diagnostic> {
        if self.peek() == TokenKind::Bang {
            let span = self.next().span;
            return Ok(Some(Fails {
                span,
                sets: Vec::new(),
            }));
        }
        let ahead = self.tokens[self.pos..]
            .iter()
            .position(|t| !matches!(t.kind, TokenKind::Ident | TokenKind::ColonColon));
        let after = ahead.map(|n| self.tokens[self.pos + n].kind);
        if self.peek() != TokenKind::Ident
            || !matches!(after, Some(TokenKind::Bang | TokenKind::Pipe))
        {
            return Ok(None);
        }
        let sets = self.set_names()?;
        let span = self.expect(TokenKind::Bang, "'!'")?.span;
        Ok(Some(Fails { span, sets }))
    }

    /// `A | B | ...`: error set names, each a `Type::Named`, and their spans.
    fn set_names(&mut self) -> Result<Vec<(Type, Span)>, Diagnostic> {
        let mut sets = Vec::new();
        loop {
            let path = self.path()?;
            let span = path_span(&path);
            sets.push((self.type_name(path, Vec::new()), span));
            if self.peek() != TokenKind::Pipe {
                return Ok(sets);
            }
            self.next();
        }
    }

    /// `error Name { Variant, ... }` or `error Name = A | B;`.
    fn error_decl(&mut self, is_pub: bool) -> Result<ErrorSet, Diagnostic> {
        self.next();
        let name = self.ident("error set name")?;
        let def = if self.peek() == TokenKind::Eq {
            self.next();
            let sets = self.set_names()?;
            self.semi()?;
            ErrorDef::Union(sets)
        } else {
            self.expect(TokenKind::LBrace, "'{' or '='")?;
            let mut variants = Vec::new();
            while self.peek() != TokenKind::RBrace {
                variants.push(self.ident("variant name")?);
                self.arm_separator()?;
            }
            self.next();
            ErrorDef::Variants(variants)
        };
        Ok(ErrorSet {
            module: self.module,
            is_pub,
            name,
            def,
        })
    }

    fn ty(&mut self) -> Result<(Type, Span), Diagnostic> {
        let (ty, span) = self.ty_part()?;
        if self.peek() == TokenKind::Bang {
            return Err(self.error_here("an error union is only allowed as a return type"));
        }
        Ok((ty, span))
    }

    fn ty_part(&mut self) -> Result<(Type, Span), Diagnostic> {
        let t = self.tokens[self.pos];
        if t.kind == TokenKind::Bang {
            return Err(self.error_here("an error union is only allowed as a return type"));
        }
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
            let k = intern(&mut self.program.pointers, Pointer { to, is_const });
            return Ok((Type::Ptr(k), span));
        }
        if t.kind == TokenKind::LBracket {
            return self.bracket_type();
        }
        if t.kind == TokenKind::SelfType {
            self.next();
            return Ok((self.self_type(t.span)?, t.span));
        }
        if t.kind == TokenKind::Ident {
            let path = self.path()?;
            let mut span = path_span(&path);
            let mut args = Vec::new();
            if self.peek() == TokenKind::LParen {
                args = self.type_args()?;
                span.end = self.tokens[self.pos - 1].span.end;
            }
            return Ok((self.type_name(path, args), span));
        }
        let ty = match t.kind {
            TokenKind::I8 => Type::I8,
            TokenKind::I16 => Type::I16,
            TokenKind::I32 => Type::I32,
            TokenKind::I64 => Type::I64,
            TokenKind::I128 => Type::I128,
            TokenKind::U8 => Type::U8,
            TokenKind::U16 => Type::U16,
            TokenKind::U32 => Type::U32,
            TokenKind::U64 => Type::U64,
            TokenKind::U128 => Type::U128,
            TokenKind::Isize => Type::Isize,
            TokenKind::Usize => Type::Usize,
            TokenKind::F32 => Type::F32,
            TokenKind::F64 => Type::F64,
            TokenKind::Bool => Type::Bool,
            TokenKind::Void => Type::Void,
            TokenKind::Type => Type::Meta,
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
                &mut self.program.slices,
                Slice {
                    elem,
                    is_const: const_span.is_some(),
                },
            );
            return Ok((Type::Slice(k), Span { start, end }));
        }
        self.next();
        // `_`: the length is counted from the initializer.
        let len = if self.peek() == TokenKind::Ident
            && self.text(self.tokens[self.pos].span) == "_"
            && self.tokens[self.pos + 1].kind == TokenKind::RBracket
        {
            self.next();
            None
        } else {
            Some(self.expr()?)
        };
        let end = self.expect(TokenKind::RBracket, "']'")?.span.end;
        if let Some(span) = const_span {
            let message = "array elements cannot be const; the binding decides";
            self.diags.push(Diagnostic::error(span, message));
        }
        let span = Span { start, end };
        self.program.array_exprs.push(ArrayExpr {
            module: self.module,
            elem,
            elem_span,
            len,
            resolved: None,
        });
        Ok((Type::ArrayExpr(self.program.array_exprs.len() - 1), span))
    }

    /// `use path;`, `use path::name;`, `use path::{a, b as c};` or `use "./dir/*"::*;`, each with an
    /// optional `as` where it renames one thing.
    fn use_decl(&mut self) -> Result<(), Diagnostic> {
        self.next();
        let path = if self.peek() == TokenKind::Str {
            let t = self.next();
            let Ok(text) = String::from_utf8(self.literal(t)) else {
                return Err(Diagnostic::error(t.span, "path is not valid UTF-8"));
            };
            UsePath::File(text, t.span)
        } else {
            let mut path = vec![self.ident("module name or path")?];
            while self.peek() == TokenKind::ColonColon
                && self.tokens[self.pos + 1].kind == TokenKind::Ident
            {
                self.next();
                path.push(self.ident("name")?);
            }
            UsePath::Std(path)
        };
        let items = if self.peek() == TokenKind::ColonColon {
            self.next();
            match self.peek() {
                TokenKind::LBrace => {
                    self.next();
                    let mut names = Vec::new();
                    while self.peek() != TokenKind::RBrace {
                        let name = self.ident("name")?;
                        let alias = self.alias()?;
                        names.push((name, alias));
                        self.arm_separator()?;
                    }
                    if names.is_empty() {
                        return Err(self.error_here("expected name"));
                    }
                    self.next();
                    UseItems::Names(names)
                }
                TokenKind::Star => {
                    let span = self.next().span;
                    match &path {
                        UsePath::File(text, _) if text.ends_with("/*") => {}
                        UsePath::File(..) => {
                            let message = "'::*' only imports the files of a directory";
                            return Err(Diagnostic::error(span, message));
                        }
                        UsePath::Std(_) => {
                            let message = "importing every item with '::*' is not supported";
                            return Err(Diagnostic::error(span, message));
                        }
                    }
                    UseItems::All(span)
                }
                _ => {
                    let name = self.ident("name, '{' or '*'")?;
                    let alias = self.alias()?;
                    UseItems::Names(vec![(name, alias)])
                }
            }
        } else {
            UseItems::Whole(self.alias()?)
        };
        if self.peek() == TokenKind::As {
            let message = "'as' can only rename one name";
            return Err(self.error_here(message));
        }
        self.semi()?;
        self.program.uses.push(Use {
            module: self.module,
            path,
            items,
        });
        Ok(())
    }

    /// `as name`, if it's next.
    fn alias(&mut self) -> Result<Option<Ident>, Diagnostic> {
        if self.peek() != TokenKind::As {
            return Ok(None);
        }
        self.next();
        Ok(Some(self.ident("name")?))
    }

    /// A name and any `::name`s after it.
    fn path(&mut self) -> Result<Vec<Ident>, Diagnostic> {
        let mut path = vec![self.ident("name")?];
        while self.peek() == TokenKind::ColonColon {
            self.next();
            path.push(self.ident("name")?);
        }
        Ok(path)
    }

    /// The `Type::Named` for a type name written here, with its type arguments.
    /// The type `Self`, written at `span`, stands for: the struct whose body is being parsed, with
    /// its own type parameters as the type arguments of a generic one.
    fn self_type(&mut self, span: Span) -> Result<Type, Diagnostic> {
        let Some((name, params)) = self.in_struct.clone() else {
            return Err(Diagnostic::error(
                span,
                "'Self' is only valid inside a struct body",
            ));
        };
        let at = |name: String| vec![Ident { name, span }];
        let args = params
            .into_iter()
            .map(|p| (self.type_name(at(p.name), Vec::new()), span))
            .collect();
        Ok(self.type_name(at(name.name), args))
    }

    fn type_name(&mut self, path: Vec<Ident>, args: Vec<(Type, Span)>) -> Type {
        let module = self.module;
        self.program
            .type_names
            .push(TypeName { module, path, args });
        Type::Named(self.program.type_names.len() - 1)
    }

    /// `(T, U)`: the type arguments of a generic struct.
    fn type_args(&mut self) -> Result<Vec<(Type, Span)>, Diagnostic> {
        self.next();
        let mut args = Vec::new();
        loop {
            if self.peek() == TokenKind::RParen {
                self.next();
                break;
            }
            args.push(self.ty()?);
            if !self.list_separator()? {
                break;
            }
        }
        Ok(args)
    }

    /// `enum Name: T { Variant, Variant = value, default Variant }`.
    fn enum_decl(&mut self, is_pub: bool) -> Result<Enum, Diagnostic> {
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
            module: self.module,
            is_pub,
            name,
            backing,
            backing_span,
            variants,
            default,
            fill: None,
        })
    }

    /// `struct Name { field: T, field: const T = default }`, or a generic struct,
    /// `struct Name(T: type) { ... }`.
    fn struct_decl(&mut self, is_pub: bool) -> Result<Struct, Diagnostic> {
        self.next();
        let name = self.ident("struct name")?;
        let mut type_params = Vec::new();
        if self.peek() == TokenKind::LParen {
            let open = self.next().span;
            loop {
                if self.peek() == TokenKind::RParen {
                    self.next();
                    break;
                }
                let param = self.ident("parameter name")?;
                self.expect(TokenKind::Colon, "':'")?;
                let (ty, ty_span) = self.ty()?;
                if ty != Type::Meta {
                    let message = "a struct's parameters must have type 'type'";
                    self.diags.push(Diagnostic::error(ty_span, message));
                }
                type_params.push(param);
                if !self.list_separator()? {
                    break;
                }
            }
            if type_params.is_empty() {
                let message = "a generic struct needs at least one type parameter";
                self.diags.push(Diagnostic::error(open, message));
            }
        }
        self.expect(TokenKind::LBrace, "'{'")?;
        self.in_struct = Some((name.clone(), type_params.clone()));
        let body = self.struct_body(&name, type_params.len());
        self.in_struct = None;
        let (fields, funcs) = body?;
        self.program.funcs.extend(funcs);
        Ok(Struct {
            module: self.module,
            is_pub,
            name,
            type_params,
            fields,
            inst: None,
        })
    }

    /// The fields and functions of struct `name`'s body, after the `{`, through the `}`. `params`
    /// is how many type parameters the struct has.
    fn struct_body(
        &mut self,
        name: &Ident,
        params: usize,
    ) -> Result<(Vec<Field>, Vec<Func>), Diagnostic> {
        let mut fields = Vec::new();
        let mut funcs = Vec::new();
        while self.peek() != TokenKind::RBrace {
            let is_pub = self.peek() == TokenKind::Pub;
            if is_pub {
                self.next();
            }
            match self.peek() {
                TokenKind::Fn => {
                    let owner = Owner {
                        name: name.clone(),
                        params,
                    };
                    funcs.push(self.func(is_pub, Some(owner))?);
                    continue;
                }
                TokenKind::Run => return Err(self.error_here("'run' must be at the top level")),
                _ => {}
            }
            let name = self.ident("field name")?;
            if !funcs.is_empty() {
                let message = format!(
                    "field '{}' after a function; put fields first so the layout reads in one place",
                    name.name
                );
                self.diags.push(Diagnostic::warning(name.span, message));
            }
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
                is_pub,
                is_const,
                ty,
                ty_span,
                default,
                fill: None,
            });
            self.arm_separator()?;
        }
        self.next();
        Ok((fields, funcs))
    }

    fn stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.tokens[self.pos].span;
        let kind = match self.peek() {
            TokenKind::Const | TokenKind::Var => {
                let mutable = self.next().kind == TokenKind::Var;
                let name = self.ident("name")?;
                let (ty, ty_span) = self.annotation(&name)?;
                if ty == Type::Meta {
                    let message = if mutable {
                        "a variable cannot have type 'type'"
                    } else {
                        "a type alias must be a global const"
                    };
                    return Err(Diagnostic::error(ty_span, message));
                }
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
            TokenKind::Defer | TokenKind::Errdefer => return self.defer_stmt(),
            _ => self.simple_stmt()?,
        };
        self.semi()?;
        Ok(Stmt { kind, span })
    }

    /// `defer stmt` or `defer { ... }`, and the same with `errdefer`.
    fn defer_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let t = self.next();
        let body = if self.peek() == TokenKind::LBrace {
            self.block()?.0
        } else {
            vec![self.stmt()?]
        };
        Ok(Stmt {
            kind: StmtKind::Defer {
                body,
                err: t.kind == TokenKind::Errdefer,
            },
            span: t.span,
        })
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
                    return self.assignment_rest(e, None);
                }
                if let ExprKind::Try { operand } = &e.kind
                    && operand.is_place()
                    && self.at_assign_op()
                {
                    let start = e.span.start;
                    let ExprKind::Try { operand } = e.kind else {
                        unreachable!("matched above")
                    };
                    let try_span = Span {
                        start,
                        end: start + "try".len(),
                    };
                    return self.assignment_rest(*operand, Some(try_span));
                }
                if !e.is_call() {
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
        self.assignment_rest(target, None)
    }

    /// The `=` or `op=` and the value after an assignment's target.
    fn assignment_rest(
        &mut self,
        target: Expr,
        try_span: Option<Span>,
    ) -> Result<StmtKind, Diagnostic> {
        let t = self.next();
        let op = compound_op(t.kind).map(|op| (op, t.span));
        let value = self.expr()?;
        Ok(StmtKind::Assign {
            target,
            op,
            value,
            try_span,
        })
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
            | TokenKind::Match
            | TokenKind::Defer
            | TokenKind::Errdefer => {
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
                    errors: Vec::new(),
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
            errors: Vec::new(),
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

    /// `catch` binds looser than everything else, and chains to the left.
    fn expr(&mut self) -> Result<Expr, Diagnostic> {
        let mut e = self.binary(1)?;
        while self.peek() == TokenKind::Catch {
            if self.try_end == Some(self.pos) {
                let message =
                    "'try' reaches this 'catch': write '(try a) catch b' or 'try (a catch b)'";
                return Err(self.error_here(message));
            }
            let span = self.next().span;
            let handler = match self.peek() {
                TokenKind::LBrace => CatchKind::Arms(self.catch_arms()?),
                TokenKind::LParen => {
                    self.next();
                    let name = self.ident("name")?;
                    self.expect(TokenKind::RParen, "')'")?;
                    let open = self.tokens[self.pos].span;
                    let (body, _) = self.block()?;
                    CatchKind::Named { name, body, open }
                }
                TokenKind::Return | TokenKind::Break | TokenKind::Continue => {
                    let span = self.tokens[self.pos].span;
                    let kind = self.simple_stmt()?;
                    CatchKind::Leave(Box::new(Stmt { kind, span }))
                }
                _ => CatchKind::Value(Box::new(self.binary(1)?)),
            };
            let span_all = Span {
                start: e.span.start,
                end: self.tokens[self.pos - 1].span.end,
            };
            let kind = ExprKind::Catch {
                operand: Box::new(e),
                handler: Box::new(handler),
                span,
            };
            e = Expr::new(kind, span_all);
        }
        Ok(e)
    }

    /// `{ patterns => body, ... }` after `catch`.
    fn catch_arms(&mut self) -> Result<Vec<Arm<CatchBody>>, Diagnostic> {
        self.next();
        let mut arms = Vec::new();
        while self.peek() != TokenKind::RBrace {
            let (patterns, span) = self.arm_patterns()?;
            self.expect(TokenKind::FatArrow, "'=>'")?;
            let body = match self.peek() {
                TokenKind::LBrace => {
                    let open = self.tokens[self.pos].span;
                    let (body, _) = self.block()?;
                    if self.peek() == TokenKind::Comma {
                        self.next();
                    }
                    CatchBody::Block(body, open)
                }
                TokenKind::Return | TokenKind::Break | TokenKind::Continue => {
                    let span = self.tokens[self.pos].span;
                    let kind = self.simple_stmt()?;
                    self.arm_separator()?;
                    CatchBody::Leave(Box::new(Stmt { kind, span }))
                }
                _ => {
                    let e = self.expr()?;
                    self.arm_separator()?;
                    CatchBody::Expr(e)
                }
            };
            arms.push(Arm {
                patterns,
                span,
                body,
            });
        }
        self.next();
        Ok(arms)
    }

    /// Precedence climbing over the binary levels; `cast` handles the tighter ones.
    fn binary(&mut self, min_prec: u8) -> Result<Expr, Diagnostic> {
        let mut lhs = self.cast()?;
        while let Some((op, prec)) = binop(self.peek())
            && prec >= min_prec
        {
            let op_span = self.next().span;
            let rhs = self.binary(prec + 1)?;
            // The error goes at whichever operator comes second.
            if let Some(first) = mixed(op, &lhs) {
                let message = format!("mixing '{first}' and '{op}' needs parentheses");
                return Err(Diagnostic::error(op_span, message));
            }
            if let Some(second) = mixed(op, &rhs) {
                let ExprKind::Binary { op_span, .. } = rhs.kind else {
                    unreachable!("only binary expressions mix")
                };
                let message = format!("mixing '{op}' and '{second}' needs parentheses");
                return Err(Diagnostic::error(op_span, message));
            }
            let span = Span {
                start: lhs.span.start,
                end: rhs.span.end,
            };
            let kind = ExprKind::Binary {
                op,
                op_span,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                parens: false,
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

    /// `-`, `!`, `~` and `&`. The operand of `&` is everything after it at this level, so `&s.x`
    /// is the address of field `x`.
    fn unary(&mut self) -> Result<Expr, Diagnostic> {
        let op = match self.peek() {
            TokenKind::Minus => Some(UnaryOp::Neg),
            TokenKind::Bang => Some(UnaryOp::Not),
            TokenKind::Tilde => Some(UnaryOp::BitNot),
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

    /// A primary expression or a dereference, then any `.field`s, `.len()`s, `.ptr()`s, `[...]`s
    /// and postfix `!`s, which bind tighter than unary operators.
    fn postfix(&mut self) -> Result<Expr, Diagnostic> {
        let mut e = if self.peek() == TokenKind::Star
            && self.tokens[self.pos + 1].kind == TokenKind::Const
        {
            let (ty, span) = self.ty_part()?;
            Expr::new(ExprKind::Type(ty), span)
        } else if self.peek() == TokenKind::Star {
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
                    if matches!(name.name.as_str(), "len" | "ptr")
                        && self.peek() == TokenKind::LParen
                        && self.tokens[self.pos + 1].kind == TokenKind::RParen
                    {
                        self.next();
                        let end = self.expect(TokenKind::RParen, "')'")?.span.end;
                        let base = Box::new(e);
                        let kind = if name.name == "len" {
                            ExprKind::Len { base }
                        } else {
                            ExprKind::Ptr { base }
                        };
                        Expr::new(kind, Span { start, end })
                    } else if self.peek() == TokenKind::LParen {
                        let (args, context) = self.args()?;
                        let end = self.tokens[self.pos - 1].span.end;
                        let kind = ExprKind::Call {
                            path: vec![name],
                            args: [e].into_iter().chain(args).collect(),
                            context: context.map(|c| c + 1),
                            func: None,
                            owner: None,
                            method: true,
                        };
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
                TokenKind::Bang => {
                    let end = self.next().span.end;
                    let kind = ExprKind::Unwrap {
                        operand: Box::new(e),
                    };
                    Expr::new(kind, Span { start, end })
                }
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

    /// `Name { field: value, ... }` or `Name(T) { ... }`, after the name `path`.
    fn struct_lit(&mut self, path: Vec<Ident>) -> Result<Expr, Diagnostic> {
        let mut ty_span = path_span(&path);
        let mut args = Vec::new();
        if self.peek() == TokenKind::LParen {
            args = self.type_args()?;
            ty_span.end = self.tokens[self.pos - 1].span.end;
        }
        let ty = self.type_name(path, args);
        self.struct_fields(ty, ty_span)
    }

    /// The `{ field: value, ... }` of a literal of struct type `ty`, written at `ty_span`.
    fn struct_fields(&mut self, ty: Type, ty_span: Span) -> Result<Expr, Diagnostic> {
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
            ty,
            ty_span,
            fields,
        };
        let span = Span {
            start: ty_span.start,
            end,
        };
        Ok(Expr::new(kind, span))
    }

    /// `::name(args)` after `owner`, a struct type that isn't a plain path: `List(i32)::new()`
    /// or `Self::new()`.
    fn owner_call(&mut self, owner: Expr) -> Result<Expr, Diagnostic> {
        self.next();
        let name = self.ident("function name")?;
        if self.peek() != TokenKind::LParen {
            return Err(self.error_here("expected '('"));
        }
        let (args, context) = self.args()?;
        let span = Span {
            start: owner.span.start,
            end: self.tokens[self.pos - 1].span.end,
        };
        let kind = ExprKind::Call {
            path: vec![name],
            args,
            context,
            func: None,
            owner: Some(Box::new(owner)),
            method: false,
        };
        Ok(Expr::new(kind, span))
    }

    fn primary(&mut self) -> Result<Expr, Diagnostic> {
        let t = self.tokens[self.pos];
        let kind = match t.kind {
            TokenKind::Int => {
                self.next();
                let text = self.text(t.span);
                let value = match text.get(..2) {
                    Some("0x") => u128::from_str_radix(&text[2..], 16),
                    Some("0b") => u128::from_str_radix(&text[2..], 2),
                    Some("0o") => u128::from_str_radix(&text[2..], 8),
                    _ => text.parse(),
                }
                .map_err(|_| Diagnostic::error(t.span, "integer literal too large"))?;
                ExprKind::Int(value)
            }
            TokenKind::Float => {
                self.next();
                ExprKind::Float(self.text(t.span).to_string())
            }
            TokenKind::Char => {
                self.next();
                ExprKind::Char(self.literal(t)[0])
            }
            TokenKind::Str => {
                self.next();
                ExprKind::Str(self.literal(t))
            }
            // What can only be a type, such as a type argument, is parsed as one.
            TokenKind::LBracket if self.tokens[self.pos + 1].kind == TokenKind::Const => {
                let (ty, span) = self.ty()?;
                return Ok(Expr::new(ExprKind::Type(ty), span));
            }
            TokenKind::I8
            | TokenKind::I16
            | TokenKind::I32
            | TokenKind::I64
            | TokenKind::I128
            | TokenKind::U8
            | TokenKind::U16
            | TokenKind::U32
            | TokenKind::U64
            | TokenKind::U128
            | TokenKind::Isize
            | TokenKind::Usize
            | TokenKind::F32
            | TokenKind::F64
            | TokenKind::Bool
            | TokenKind::Void
            | TokenKind::Type => {
                let (ty, span) = self.ty_part()?;
                return Ok(Expr::new(ExprKind::Type(ty), span));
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
                let mut path = self.path()?;
                let span = path_span(&path);
                match self.peek() {
                    // Conditions are always in parentheses, so a name before `{` is a literal,
                    // and so is a name and `(...)` before `{`, a generic struct's.
                    TokenKind::LBrace => return self.struct_lit(path),
                    TokenKind::LParen
                        if self.closers[self.pos]
                            .is_some_and(|c| self.tokens[c + 1].kind == TokenKind::LBrace) =>
                    {
                        return self.struct_lit(path);
                    }
                    TokenKind::LParen => {}
                    _ if path.len() == 1 => {
                        let name = path.pop().expect("a path has a name").name;
                        return Ok(Expr::new(ExprKind::Name(name), span));
                    }
                    _ => return Ok(Expr::new(ExprKind::Path(path), span)),
                }
                let (args, context) = self.args()?;
                let span = Span {
                    start: t.span.start,
                    end: self.tokens[self.pos - 1].span.end,
                };
                let kind = ExprKind::Call {
                    path,
                    args,
                    context,
                    func: None,
                    owner: None,
                    method: false,
                };
                let call = Expr::new(kind, span);
                // `List(i32)::new()`: the call was a generic struct instance.
                if self.peek() == TokenKind::ColonColon {
                    return self.owner_call(call);
                }
                return Ok(call);
            }
            TokenKind::SelfType => {
                self.next();
                let ty = self.self_type(t.span)?;
                return match self.peek() {
                    TokenKind::LBrace => self.struct_fields(ty, t.span),
                    TokenKind::ColonColon => self.owner_call(Expr::new(ExprKind::Type(ty), t.span)),
                    _ => Ok(Expr::new(ExprKind::Type(ty), t.span)),
                };
            }
            TokenKind::SelfValue => {
                self.next();
                ExprKind::Name("self".to_string())
            }
            TokenKind::Builtin => {
                self.next();
                let name = Ident {
                    name: self.text(t.span)[1..].to_string(),
                    span: t.span,
                };
                let (args, context) = self.args()?;
                if context.is_some() {
                    let message = format!("'@{}' takes no context group", name.name);
                    return Err(Diagnostic::error(name.span, message));
                }
                let span = Span {
                    start: t.span.start,
                    end: self.tokens[self.pos - 1].span.end,
                };
                let kind = ExprKind::Builtin {
                    name,
                    args,
                    shown: None,
                };
                return Ok(Expr::new(kind, span));
            }
            TokenKind::If => {
                self.next();
                let cond = self.condition()?;
                let then = self.expr()?;
                self.expect(TokenKind::Else, "'else'")?;
                // Every binary level, so `else` extends as far right as possible, but not over a
                // `catch`, which takes the whole `if` to its left.
                let els = self.binary(1)?;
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
            // Like `else`: as far right as possible, short of a `catch`.
            TokenKind::Try => {
                self.next();
                let operand = self.binary(1)?;
                self.try_end = Some(self.pos);
                let span = Span {
                    start: t.span.start,
                    end: operand.span.end,
                };
                let kind = ExprKind::Try {
                    operand: Box::new(operand),
                };
                return Ok(Expr::new(kind, span));
            }
            TokenKind::Match => return self.match_expr(),
            TokenKind::LParen => {
                self.next();
                let mut inner = self.expr()?;
                if let ExprKind::Binary { parens, .. } = &mut inner.kind {
                    *parens = true;
                }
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
        let text = self.text(t.span);
        unescape(&text[1..text.len() - 1]).expect("the lexer checked escapes")
    }

    /// `( args )` after a function or builtin name, and where a context group starts, if one
    /// does: `(a, b; c)`.
    fn args(&mut self) -> Result<(Vec<Expr>, Option<usize>), Diagnostic> {
        self.expect(TokenKind::LParen, "'('")?;
        let mut args = Vec::new();
        let mut context = None;
        loop {
            if self.peek() == TokenKind::RParen {
                self.next();
                break;
            }
            if self.peek() == TokenKind::Semi {
                self.context_group(&mut context, args.len())?;
                continue;
            }
            args.push(self.expr()?);
            if self.peek() != TokenKind::Semi && !self.list_separator()? {
                break;
            }
        }
        Ok((args, context))
    }

    /// The `;` that starts a context group, after `count` other parameters or arguments, at most
    /// once, and with something after it.
    fn context_group(
        &mut self,
        context: &mut Option<usize>,
        count: usize,
    ) -> Result<(), Diagnostic> {
        let semi = self.next().span;
        if context.is_some() {
            return Err(Diagnostic::error(
                semi,
                "only one ';' separates the context group",
            ));
        }
        if self.peek() == TokenKind::RParen {
            return Err(Diagnostic::error(semi, "a context group cannot be empty"));
        }
        *context = Some(count);
        Ok(())
    }
}

fn compound_op(kind: TokenKind) -> Option<BinOp> {
    Some(match kind {
        TokenKind::PlusEq => BinOp::Add,
        TokenKind::MinusEq => BinOp::Sub,
        TokenKind::StarEq => BinOp::Mul,
        TokenKind::SlashEq => BinOp::Div,
        TokenKind::PercentEq => BinOp::Rem,
        TokenKind::AmpEq => BinOp::BitAnd,
        TokenKind::PipeEq => BinOp::BitOr,
        TokenKind::CaretEq => BinOp::BitXor,
        TokenKind::ShlEq => BinOp::Shl,
        TokenKind::ShrEq => BinOp::Shr,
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
        TokenKind::Pipe => (BinOp::BitOr, 4),
        TokenKind::Caret => (BinOp::BitXor, 5),
        TokenKind::Amp => (BinOp::BitAnd, 6),
        TokenKind::Shl => (BinOp::Shl, 7),
        TokenKind::Shr => (BinOp::Shr, 7),
        TokenKind::Plus => (BinOp::Add, 8),
        TokenKind::Minus => (BinOp::Sub, 8),
        TokenKind::Star => (BinOp::Mul, 9),
        TokenKind::Slash => (BinOp::Div, 9),
        TokenKind::Percent => (BinOp::Rem, 9),
        _ => return None,
    })
}

/// The operator of `operand`, if `op` can't take it unparenthesized: both are arithmetic or
/// bitwise, at least one is bitwise, and they differ.
fn mixed(op: BinOp, operand: &Expr) -> Option<BinOp> {
    let ExprKind::Binary {
        op: inner,
        parens: false,
        ..
    } = operand.kind
    else {
        return None;
    };
    let level = |o: BinOp| o.is_arithmetic() || o.is_bitwise();
    (level(op) && level(inner) && (op.is_bitwise() || inner.is_bitwise()) && op != inner)
        .then_some(inner)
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
        let mut program = Program::default();
        parse(&src, 0, &tokens, &mut diags, &mut program, 0);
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
            ExprKind::Call { path, args, .. } => {
                let args: Vec<String> = args.iter().map(show).collect();
                format!("{}({})", path[0].name, args.join(" "))
            }
            ExprKind::Field { base, name, .. } => format!("(. {} {})", show(base), name.name),
            ExprKind::Deref { operand } => format!("(deref {})", show(operand)),
            ExprKind::Addr { operand } => format!("(addr {})", show(operand)),
            ExprKind::Unary { op, operand } => {
                let op = match op {
                    UnaryOp::Neg => "-",
                    UnaryOp::Not => "!",
                    UnaryOp::BitNot => "~",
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
            ExprKind::Ptr { base } => format!("(ptr {})", show(base)),
            ExprKind::ArrayLit(elems) => {
                let elems: Vec<String> = elems.iter().map(show).collect();
                format!("[{}]", elems.join(" "))
            }
            ExprKind::ArrayFill(value) => format!("[{} ..]", show(value)),
            ExprKind::If { cond, then, els } => {
                format!("(if {} {} {})", show(cond), show(then), show(els))
            }
            ExprKind::Try { operand } => format!("(try {})", show(operand)),
            ExprKind::Unwrap { operand } => format!("(unwrap {})", show(operand)),
            ExprKind::Catch {
                operand, handler, ..
            } => {
                let handler = match &**handler {
                    CatchKind::Value(v) => show(v),
                    CatchKind::Leave(_) => "leave".to_string(),
                    CatchKind::Arms(arms) => format!("{} arms", arms.len()),
                    CatchKind::Named { name, .. } => format!("({})", name.name),
                };
                format!("(catch {} {handler})", show(operand))
            }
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
        assert_eq!(expr("s.ptr()"), "(ptr s)");
        assert_eq!(expr("s.ptr"), "(. s ptr)");
    }

    #[test]
    fn try_reaches_right() {
        assert_eq!(expr("try a[i] + b[j]"), "(try (+ (index a i) (index b j)))");
        assert_eq!(
            expr("(try a[i]) + b[j]"),
            "(+ (try (index a i)) (index b j))"
        );
        assert_eq!(expr("a * try b + c"), "(* a (try (+ b c)))");
        assert_eq!(expr("try f(try g())"), "(try f((try g())))");
    }

    #[test]
    fn catch_takes_the_left() {
        assert_eq!(expr("a[i] + b catch 0"), "(catch (+ (index a i) b) 0)");
        assert_eq!(expr("x == f() catch y"), "(catch (== x f()) y)");
        assert_eq!(expr("f() catch g() catch 0"), "(catch (catch f() g()) 0)");
        assert_eq!(expr("f() catch 1 + 2"), "(catch f() (+ 1 2))");
        assert_eq!(
            expr("if (c) f() else g() catch 0"),
            "(catch (if c f() g()) 0)"
        );
        assert_eq!(expr("(try f()) catch 0"), "(catch (try f()) 0)");
        assert_eq!(expr("try (f() catch 0)"), "(try (catch f() 0))");
        assert_eq!(expr("f() catch (e) { return e; }"), "(catch f() (e))");
        assert_eq!(expr("f() catch { else => 1 }"), "(catch f() 1 arms)");
        assert_eq!(expr("f() catch return 1"), "(catch f() leave)");
    }

    #[test]
    fn unwrap_binds_like_fields() {
        assert_eq!(expr("f()!"), "(unwrap f())");
        assert_eq!(expr("f()!.x"), "(. (unwrap f()) x)");
        assert_eq!(expr("f()![0]"), "(index (unwrap f()) 0)");
        assert_eq!(expr("-f()!"), "(- (unwrap f()))");
        assert_eq!(expr("!f()!"), "(! (unwrap f()))");
        assert_eq!(expr("*f()!"), "(unwrap (deref f()))");
        assert_eq!(expr("f()!= x"), "(!= f() x)");
    }

    #[test]
    fn array_literals() {
        assert_eq!(expr("[1, 2, 3]"), "[1 2 3]");
        assert_eq!(expr("[1, 2,]"), "[1 2]");
        assert_eq!(expr("[0, ..]"), "[0 ..]");
        assert_eq!(expr("[[1, 2], [3, 4]]"), "[[1 2] [3 4]]");
        assert_eq!(expr("[x, ..][0]"), "(index [x ..] 0)");
    }

    #[test]
    fn bitwise_precedence() {
        assert_eq!(expr("a & m == 0"), "(== (& a m) 0)");
        assert_eq!(expr("a | b != 0 && c"), "(&& (!= (| a b) 0) c)");
        assert_eq!(expr("a | b | c"), "(| (| a b) c)");
        assert_eq!(expr("a << 1 << 2"), "(<< (<< a 1) 2)");
        assert_eq!(expr("(a & b) | c"), "(| (& a b) c)");
        assert_eq!(expr("a | (b & c)"), "(| a (& b c))");
        assert_eq!(expr("~a & b"), "(& (~ a) b)");
        assert_eq!(expr("-a | b"), "(| (- a) b)");
        assert_eq!(expr("a & b as u8"), "(& a (as b))");
        assert_eq!(expr("a & &b"), "(& a (addr b))");
        assert_eq!(expr("a&&b"), "(&& a b)");
        assert_eq!(expr("a + b * c"), "(+ a (* b c))");
    }

    #[test]
    fn prefixed_literals() {
        assert_eq!(expr("0xFf"), "255");
        assert_eq!(expr("0b1010"), "10");
        assert_eq!(expr("0o755"), "493");
        assert_eq!(
            expr("0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF"),
            u128::MAX.to_string()
        );
    }
}
