use crate::ast::{
    AugOp, BinaryOp, CallArg, Decorator, DestructPattern, EnumVariantDef, Expr, ExprKind,
    HandleClause, ImportItem, InterfaceMethodSig, MatchPattern, Param, Program, Stmt, StmtKind,
    TypeExpr, UnaryOp, Visibility,
};
use crate::diagnostics::{Diagnostic, DiagnosticKind, Span};
use crate::lexer::{Token, TokenKind};

const MAX_PARSE_DEPTH: usize = 256;

/// Recursive-descent statement parser paired with a Pratt expression parser.
pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            pos: 0,
            depth: 0,
        }
    }

    pub fn parse_program(mut self) -> Result<Program, Diagnostic> {
        let mut statements = Vec::new();
        self.skip_newlines();
        while !self.at_eof() {
            statements.push(self.parse_stmt()?);
            self.skip_newlines();
        }
        Ok(Program { statements })
    }

    fn parse_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        self.enter_depth()?;
        let res = self.parse_stmt_inner();
        self.depth -= 1;
        res
    }

    fn parse_stmt_inner(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        match self.peek_kind() {
            TokenKind::Cont => self.parse_const_decl(Visibility::Public),
            TokenKind::If => self.parse_if_stmt(),
            TokenKind::Check => self.parse_check_stmt(),
            TokenKind::Match => self.parse_match_stmt(),
            TokenKind::While => self.parse_while_stmt(),
            TokenKind::For => self.parse_for_stmt(false),
            TokenKind::Par => {
                self.advance(); // par
                if !matches!(self.peek_kind(), TokenKind::For) {
                    return Err(Diagnostic::new(
                        DiagnosticKind::SyntaxError,
                        "expected 'for' after 'par'",
                        Some(self.current_span()),
                    ));
                }
                self.parse_for_stmt(true)
            }
            TokenKind::Async => {
                self.advance(); // async
                if !matches!(self.peek_kind(), TokenKind::Fn) {
                    return Err(Diagnostic::new(
                        DiagnosticKind::SyntaxError,
                        "expected 'fn' after 'async'",
                        Some(self.current_span()),
                    ));
                }
                self.parse_fn_decl(true, Visibility::Public, false, Vec::new())
            }
            TokenKind::Fn => self.parse_fn_decl(false, Visibility::Public, false, Vec::new()),
            TokenKind::Class => self.parse_class_decl(false, false, false, Vec::new()),
            TokenKind::Enum => self.parse_enum_decl(),
            TokenKind::Interface => self.parse_interface_decl(),
            TokenKind::At
            | TokenKind::Public
            | TokenKind::Private
            | TokenKind::Protected
            | TokenKind::Abstract
            | TokenKind::Final
            | TokenKind::Frozen => self.parse_decorated_or_modified_decl(),
            TokenKind::Pass => {
                self.advance();
                self.expect_stmt_end()?;
                Ok(Stmt::new(StmtKind::Pass, span))
            }
            TokenKind::Try => self.parse_try_stmt(),
            TokenKind::Throw => self.parse_throw_stmt(),
            TokenKind::Import => self.parse_import_stmt(),
            TokenKind::From => self.parse_from_import_stmt(),
            TokenKind::Export => self.parse_export_stmt(),
            TokenKind::Return => self.parse_return_stmt(),
            TokenKind::Yield => self.parse_yield_stmt(),
            TokenKind::Skip => {
                self.advance();
                self.expect_stmt_end()?;
                Ok(Stmt::new(StmtKind::Skip, span))
            }
            TokenKind::Stop => {
                self.advance();
                self.expect_stmt_end()?;
                Ok(Stmt::new(StmtKind::Stop, span))
            }
            TokenKind::LParen | TokenKind::LBracket => {
                if let Some(stmt) = self.try_parse_destruct_assign(false)? {
                    return Ok(stmt);
                }
                let expr = self.parse_expr()?;
                self.expect_stmt_end()?;
                Ok(Stmt::new(StmtKind::ExprStmt(expr), span))
            }
            TokenKind::Identifier(_) => self.parse_ident_led_stmt(),
            _ => {
                let expr = self.parse_expr()?;
                self.expect_stmt_end()?;
                Ok(Stmt::new(StmtKind::ExprStmt(expr), span))
            }
        }
    }

    fn parse_const_decl(&mut self, visibility: Visibility) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // cont
        if matches!(self.peek_kind(), TokenKind::LParen | TokenKind::LBracket)
            || (matches!(self.peek_kind(), TokenKind::Identifier(_))
                && matches!(self.peek_kind_at(1), Some(TokenKind::Comma)))
        {
            let saved = self.pos;
            if let Ok(pat) = self.parse_destruct_pattern_or_comma() {
                if self.match_kind(&TokenKind::Assign) {
                    let value = self.parse_expr()?;
                    self.expect_stmt_end()?;
                    return Ok(Stmt::new(
                        StmtKind::DestructAssign {
                            pattern: pat,
                            is_const: true,
                            value,
                        },
                        span,
                    ));
                }
            }
            self.pos = saved;
        }
        let name = self.expect_identifier("expected constant name after 'cont'")?;
        let type_ann = if self.match_kind(&TokenKind::Colon) {
            Some(self.parse_type_expr()?)
        } else {
            None
        };
        self.expect(&TokenKind::Assign, "expected '=' in constant declaration")?;
        let value = self.parse_expr()?;
        self.expect_stmt_end()?;
        Ok(Stmt::new(
            StmtKind::Assign {
                name,
                is_const: true,
                type_ann,
                visibility,
                value,
            },
            span,
        ))
    }

    fn parse_ident_led_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();

        // Check for contextual `unsafe:` memory block
        if matches!(self.peek_kind(), TokenKind::Identifier(ref n) if n == "unsafe")
            && matches!(self.peek_kind_at(1), Some(TokenKind::Colon))
        {
            self.advance(); // unsafe
            self.advance(); // :
            let body = self.parse_block()?;
            return Ok(Stmt::new(StmtKind::Unsafe { body }, span));
        }

        // Check for contextual `arena:` or `arena name:` scoped allocation block
        if matches!(self.peek_kind(), TokenKind::Identifier(ref n) if n == "arena") {
            if matches!(self.peek_kind_at(1), Some(TokenKind::Colon)) {
                self.advance(); // arena
                self.advance(); // :
                let body = self.parse_block()?;
                return Ok(Stmt::new(
                    StmtKind::Arena {
                        binding: None,
                        body,
                    },
                    span,
                ));
            }
            if matches!(self.peek_kind_at(1), Some(TokenKind::Identifier(_)))
                && matches!(self.peek_kind_at(2), Some(TokenKind::Colon))
            {
                self.advance(); // arena
                let binding = self.expect_identifier("expected arena handle name")?;
                self.advance(); // :
                let body = self.parse_block()?;
                return Ok(Stmt::new(
                    StmtKind::Arena {
                        binding: Some(binding),
                        body,
                    },
                    span,
                ));
            }
        }

        // Check for constructor declaration shorthand `init(self, ...):`
        if matches!(self.peek_kind(), TokenKind::Identifier(ref n) if n == "init")
            && matches!(self.peek_kind_at(1), Some(TokenKind::LParen))
        {
            if let Some(stmt) = self.try_parse_init_decl(Visibility::Public, false, Vec::new())? {
                return Ok(stmt);
            }
        }

        // Check for `self.private x[: T] = expr` / `self.protected ...` / `self.public ...`
        if matches!(self.peek_kind(), TokenKind::Identifier(ref n) if n == "self")
            && matches!(self.peek_kind_at(1), Some(TokenKind::Dot))
            && matches!(
                self.peek_kind_at(2),
                Some(TokenKind::Public | TokenKind::Private | TokenKind::Protected)
            )
        {
            self.advance(); // self
            self.advance(); // .
            let vis = match self.peek_kind() {
                TokenKind::Private => Visibility::Private,
                TokenKind::Protected => Visibility::Protected,
                TokenKind::Public => Visibility::Public,
                _ => unreachable!(),
            };
            self.advance();
            let field = self.expect_identifier("expected attribute name after access modifier")?;
            let type_ann = if self.match_kind(&TokenKind::Colon) {
                Some(self.parse_type_expr()?)
            } else {
                None
            };
            self.expect(&TokenKind::Assign, "expected '=' after attribute name")?;
            let value = self.parse_expr()?;
            self.expect_stmt_end()?;
            return Ok(Stmt::new(
                StmtKind::FieldAssign {
                    target: Expr::new(ExprKind::Ident("self".to_string()), span),
                    field,
                    visibility: Some(vis),
                    type_ann,
                    value,
                },
                span,
            ));
        }

        // Check for typed declaration: `name: type = expr`
        if matches!(self.peek_kind_at(1), Some(TokenKind::Colon)) {
            let name = self.expect_identifier("expected variable name")?;
            self.advance(); // :
            let type_ann = self.parse_type_expr()?;
            self.expect(&TokenKind::Assign, "expected '=' after type annotation")?;
            let value = self.parse_expr()?;
            self.expect_stmt_end()?;
            return Ok(Stmt::new(
                StmtKind::Assign {
                    name,
                    is_const: false,
                    type_ann: Some(type_ann),
                    visibility: Visibility::Public,
                    value,
                },
                span,
            ));
        }

        // Check for simple assignment: `name = expr`
        if matches!(self.peek_kind_at(1), Some(TokenKind::Assign)) {
            let name = self.expect_identifier("expected variable name")?;
            self.advance(); // =
            let value = self.parse_expr()?;
            self.expect_stmt_end()?;
            return Ok(Stmt::new(
                StmtKind::Assign {
                    name,
                    is_const: false,
                    type_ann: None,
                    visibility: Visibility::Public,
                    value,
                },
                span,
            ));
        }

        // Check for augmented assignment: `name += expr`, etc.
        if let Some(op) = self.peek_kind_at(1).and_then(token_to_aug_op) {
            let name = self.expect_identifier("expected variable name")?;
            self.advance(); // op
            let value = self.parse_expr()?;
            self.expect_stmt_end()?;
            return Ok(Stmt::new(StmtKind::AugAssign { name, op, value }, span));
        }

        // Check for tuple/destructuring unpacking: `x, y = expr`, `x, *rest = expr`, `a, (b, c) = expr`
        if matches!(self.peek_kind_at(1), Some(TokenKind::Comma)) {
            let saved_pos = self.pos;
            if let Ok(pat) = self.parse_destruct_pattern_or_comma() {
                if self.match_kind(&TokenKind::Assign) {
                    let value = self.parse_expr()?;
                    self.expect_stmt_end()?;
                    if let DestructPattern::Tuple(ref elems) = pat {
                        if elems.len() >= 2
                            && elems
                                .iter()
                                .all(|e| matches!(e, DestructPattern::Ident(n) if n != "_"))
                        {
                            let names = elems
                                .iter()
                                .filter_map(|e| match e {
                                    DestructPattern::Ident(n) => Some(n.clone()),
                                    _ => None,
                                })
                                .collect();
                            return Ok(Stmt::new(StmtKind::TupleUnpack { names, value }, span));
                        }
                    }
                    return Ok(Stmt::new(
                        StmtKind::DestructAssign {
                            pattern: pat,
                            is_const: false,
                            value,
                        },
                        span,
                    ));
                }
            }
            self.pos = saved_pos;
        }

        // Fallback: expression statement, index assignment (`t[i] = v`), typed/field assignment (`o.f[:T] = v`), or aug field assignment (`o.f += v`)
        let expr = self.parse_expr()?;
        if matches!(expr.kind, ExprKind::FieldAccess { .. }) && self.match_kind(&TokenKind::Colon) {
            let ExprKind::FieldAccess { target, field } = expr.kind else {
                unreachable!()
            };
            let type_ann = self.parse_type_expr()?;
            self.expect(
                &TokenKind::Assign,
                "expected '=' after attribute type annotation",
            )?;
            let value = self.parse_expr()?;
            self.expect_stmt_end()?;
            return Ok(Stmt::new(
                StmtKind::FieldAssign {
                    target: *target,
                    field,
                    visibility: None,
                    type_ann: Some(type_ann),
                    value,
                },
                span,
            ));
        }
        if let Some(aug_op) = token_to_aug_op(self.peek_kind()) {
            if let ExprKind::FieldAccess { target, field } = expr.kind {
                self.advance();
                let rhs = self.parse_expr()?;
                self.expect_stmt_end()?;
                let bin_op = match aug_op {
                    AugOp::Add => BinaryOp::Add,
                    AugOp::Sub => BinaryOp::Sub,
                    AugOp::Mul => BinaryOp::Mul,
                    AugOp::Div => BinaryOp::Div,
                    AugOp::FloorDiv => BinaryOp::FloorDiv,
                    AugOp::Mod => BinaryOp::Mod,
                };
                let read_lhs = Expr::new(
                    ExprKind::FieldAccess {
                        target: Box::new((*target).clone()),
                        field: field.clone(),
                    },
                    span,
                );
                let combined = Expr::new(
                    ExprKind::Binary {
                        left: Box::new(read_lhs),
                        op: bin_op,
                        right: Box::new(rhs),
                    },
                    span,
                );
                return Ok(Stmt::new(
                    StmtKind::FieldAssign {
                        target: *target,
                        field,
                        visibility: None,
                        type_ann: None,
                        value: combined,
                    },
                    span,
                ));
            }
        }
        if self.match_kind(&TokenKind::Assign) {
            match expr.kind {
                ExprKind::Index { target, index } => {
                    let value = self.parse_expr()?;
                    self.expect_stmt_end()?;
                    return Ok(Stmt::new(
                        StmtKind::IndexAssign {
                            target: *target,
                            index: *index,
                            value,
                        },
                        span,
                    ));
                }
                ExprKind::FieldAccess { target, field } => {
                    let value = self.parse_expr()?;
                    self.expect_stmt_end()?;
                    return Ok(Stmt::new(
                        StmtKind::FieldAssign {
                            target: *target,
                            field,
                            visibility: None,
                            type_ann: None,
                            value,
                        },
                        span,
                    ));
                }
                _ => {
                    return Err(Diagnostic::new(
                        DiagnosticKind::SyntaxError,
                        "invalid assignment target",
                        Some(span),
                    ));
                }
            }
        }
        self.expect_stmt_end()?;
        Ok(Stmt::new(StmtKind::ExprStmt(expr), span))
    }

    fn parse_check_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // check
        self.expect(&TokenKind::Colon, "expected ':' after 'check'")?;
        self.expect(&TokenKind::Newline, "expected newline before check block")?;
        self.skip_newlines();
        self.expect(
            &TokenKind::Indent,
            "expected indented block in check statement",
        )?;

        let mut branches = Vec::new();
        let mut else_body = None;

        self.skip_newlines();
        while !matches!(self.peek_kind(), TokenKind::Dedent | TokenKind::Eof) {
            if self.match_kind(&TokenKind::Else) {
                if else_body.is_some() {
                    return Err(Diagnostic::new(
                        DiagnosticKind::SyntaxError,
                        "duplicate 'else:' in check statement",
                        Some(self.current_span()),
                    ));
                }
                self.expect(&TokenKind::Colon, "expected ':' after 'else'")?;
                else_body = Some(self.parse_block()?);
                self.skip_newlines();
                if !matches!(self.peek_kind(), TokenKind::Dedent | TokenKind::Eof) {
                    return Err(Diagnostic::new(
                        DiagnosticKind::SyntaxError,
                        "'else:' must be the last branch in 'check:'",
                        Some(self.current_span()),
                    ));
                }
                break;
            }
            let cond = self.parse_expr()?;
            self.expect(&TokenKind::Colon, "expected ':' after check condition")?;
            let body = self.parse_block()?;
            branches.push((cond, body));
            self.skip_newlines();
        }
        self.expect(&TokenKind::Dedent, "expected dedent after check statement")?;
        Ok(Stmt::new(
            StmtKind::Check {
                branches,
                else_body,
            },
            span,
        ))
    }

    fn parse_match_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // match
        let subject = self.parse_expr()?;
        self.expect(&TokenKind::Colon, "expected ':' after match subject")?;
        self.expect(&TokenKind::Newline, "expected newline before match block")?;
        self.skip_newlines();
        self.expect(
            &TokenKind::Indent,
            "expected indented block in match statement",
        )?;

        let mut arms = Vec::new();
        self.skip_newlines();
        while !matches!(self.peek_kind(), TokenKind::Dedent | TokenKind::Eof) {
            let arm_span = self.current_span();
            let pattern = self.parse_match_pattern()?;
            let guard = if self.match_kind(&TokenKind::If) {
                Some(self.parse_expr()?)
            } else {
                None
            };
            self.expect(&TokenKind::Colon, "expected ':' after match pattern")?;
            let body = self.parse_block()?;
            arms.push((pattern, guard, arm_span, body));
            self.skip_newlines();
        }
        self.expect(&TokenKind::Dedent, "expected dedent after match statement")?;
        Ok(Stmt::new(StmtKind::Match { subject, arms }, span))
    }

    fn parse_match_pattern(&mut self) -> Result<MatchPattern, Diagnostic> {
        let first = self.parse_match_atom()?;
        if !matches!(self.peek_kind(), TokenKind::Pipe) {
            return Ok(first);
        }
        let mut alts = vec![first];
        while self.match_kind(&TokenKind::Pipe) {
            alts.push(self.parse_match_atom()?);
        }
        Ok(MatchPattern::Or(alts))
    }

    fn parse_match_int(&mut self) -> Result<i64, Diagnostic> {
        let span = self.current_span();
        let neg = self.match_kind(&TokenKind::Minus);
        match self.peek_kind().clone() {
            TokenKind::Int(n) => {
                self.advance();
                Ok(if neg { -n } else { n })
            }
            _ => Err(Diagnostic::new(
                DiagnosticKind::SyntaxError,
                "expected integer in match range pattern",
                Some(span),
            )),
        }
    }

    fn parse_match_atom(&mut self) -> Result<MatchPattern, Diagnostic> {
        let span = self.current_span();
        match self.peek_kind().clone() {
            TokenKind::Identifier(ref s) if s == "_" => {
                self.advance();
                if matches!(self.peek_kind(), TokenKind::Colon) {
                    let saved = self.pos;
                    self.advance(); // :
                    if let Ok(ty) = self.parse_type_expr() {
                        if matches!(self.peek_kind(), TokenKind::Colon | TokenKind::If) {
                            return Ok(MatchPattern::TypePattern { binding: None, ty });
                        }
                    }
                    self.pos = saved;
                }
                Ok(MatchPattern::Wildcard)
            }
            TokenKind::Int(n) => {
                self.advance();
                if self.match_kind(&TokenKind::To) {
                    let end = self.parse_match_int()?;
                    return Ok(MatchPattern::Range {
                        start: n,
                        end,
                        inclusive: false,
                    });
                }
                Ok(MatchPattern::Int(n))
            }
            TokenKind::Minus => {
                self.advance();
                match self.peek_kind().clone() {
                    TokenKind::Int(n) => {
                        self.advance();
                        let start = -n;
                        if self.match_kind(&TokenKind::To) {
                            let end = self.parse_match_int()?;
                            return Ok(MatchPattern::Range {
                                start,
                                end,
                                inclusive: false,
                            });
                        }
                        Ok(MatchPattern::Int(start))
                    }
                    TokenKind::Float(x) => {
                        self.advance();
                        Ok(MatchPattern::Float(-x))
                    }
                    _ => Err(Diagnostic::new(
                        DiagnosticKind::SyntaxError,
                        "expected number after '-' in match pattern",
                        Some(span),
                    )),
                }
            }
            TokenKind::Float(x) => {
                self.advance();
                Ok(MatchPattern::Float(x))
            }
            TokenKind::Bool(b) => {
                self.advance();
                Ok(MatchPattern::Bool(b))
            }
            TokenKind::Str(s) => {
                self.advance();
                Ok(MatchPattern::Str(s))
            }
            TokenKind::Null => {
                self.advance();
                Ok(MatchPattern::Null)
            }
            TokenKind::Star => {
                self.advance();
                match self.peek_kind().clone() {
                    TokenKind::Identifier(n) if n == "_" => {
                        self.advance();
                        Ok(MatchPattern::Rest(None))
                    }
                    TokenKind::Identifier(n) => {
                        self.advance();
                        Ok(MatchPattern::Rest(Some(n)))
                    }
                    _ => Err(Diagnostic::new(
                        DiagnosticKind::SyntaxError,
                        "expected identifier or '_' after '*' in match pattern",
                        Some(span),
                    )),
                }
            }
            TokenKind::LParen => {
                self.advance(); // (
                let mut elems = Vec::new();
                if !matches!(self.peek_kind(), TokenKind::RParen) {
                    loop {
                        elems.push(self.parse_match_pattern()?);
                        if !self.match_kind(&TokenKind::Comma) {
                            break;
                        }
                        if matches!(self.peek_kind(), TokenKind::RParen) {
                            break;
                        }
                    }
                }
                self.expect(&TokenKind::RParen, "expected ')' in tuple match pattern")?;
                Ok(MatchPattern::Tuple(elems))
            }
            TokenKind::LBracket => {
                self.advance(); // [
                let mut elems = Vec::new();
                if !matches!(self.peek_kind(), TokenKind::RBracket) {
                    loop {
                        elems.push(self.parse_match_pattern()?);
                        if !self.match_kind(&TokenKind::Comma) {
                            break;
                        }
                        if matches!(self.peek_kind(), TokenKind::RBracket) {
                            break;
                        }
                    }
                }
                self.expect(&TokenKind::RBracket, "expected ']' in list match pattern")?;
                Ok(MatchPattern::List(elems))
            }
            TokenKind::Identifier(name) => {
                self.advance();
                if self.match_kind(&TokenKind::Dot) {
                    let variant =
                        self.expect_identifier("expected variant name after '.' in pattern")?;
                    let mut args = Vec::new();
                    if self.match_kind(&TokenKind::LParen) {
                        if !matches!(self.peek_kind(), TokenKind::RParen) {
                            loop {
                                args.push(self.parse_match_pattern()?);
                                if !self.match_kind(&TokenKind::Comma) {
                                    break;
                                }
                                if matches!(self.peek_kind(), TokenKind::RParen) {
                                    break;
                                }
                            }
                        }
                        self.expect(&TokenKind::RParen, "expected ')' after enum pattern args")?;
                    }
                    return Ok(MatchPattern::Enum {
                        enum_name: Some(name),
                        variant,
                        args,
                    });
                }
                if self.match_kind(&TokenKind::LParen) {
                    let mut args = Vec::new();
                    if !matches!(self.peek_kind(), TokenKind::RParen) {
                        loop {
                            args.push(self.parse_match_pattern()?);
                            if !self.match_kind(&TokenKind::Comma) {
                                break;
                            }
                            if matches!(self.peek_kind(), TokenKind::RParen) {
                                break;
                            }
                        }
                    }
                    self.expect(
                        &TokenKind::RParen,
                        "expected ')' after variant pattern args",
                    )?;
                    return Ok(MatchPattern::Enum {
                        enum_name: None,
                        variant: name,
                        args,
                    });
                }
                if matches!(self.peek_kind(), TokenKind::Colon) {
                    let saved = self.pos;
                    self.advance(); // :
                    if let Ok(ty) = self.parse_type_expr() {
                        if matches!(self.peek_kind(), TokenKind::Colon | TokenKind::If) {
                            return Ok(MatchPattern::TypePattern {
                                binding: Some(name),
                                ty,
                            });
                        }
                    }
                    self.pos = saved;
                }
                Ok(MatchPattern::Binding(name))
            }
            other => Err(Diagnostic::new(
                DiagnosticKind::SyntaxError,
                format!("invalid match pattern {:?}", other),
                Some(span),
            )),
        }
    }

    fn parse_if_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // if
        let mut branches = Vec::new();

        let cond = self.parse_expr()?;
        self.expect(&TokenKind::Colon, "expected ':' after if condition")?;
        let body = self.parse_block()?;
        branches.push((cond, body));

        let mut else_body = None;
        loop {
            self.skip_newlines();
            if self.match_kind(&TokenKind::Else) {
                if self.match_kind(&TokenKind::If) {
                    let elif_cond = self.parse_expr()?;
                    self.expect(&TokenKind::Colon, "expected ':' after else if condition")?;
                    let elif_body = self.parse_block()?;
                    branches.push((elif_cond, elif_body));
                } else {
                    self.expect(&TokenKind::Colon, "expected ':' after else")?;
                    else_body = Some(self.parse_block()?);
                    break;
                }
            } else {
                break;
            }
        }

        Ok(Stmt::new(
            StmtKind::If {
                branches,
                else_body,
            },
            span,
        ))
    }

    fn parse_while_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // while
        let cond = self.parse_expr()?;
        self.expect(&TokenKind::Colon, "expected ':' after while condition")?;
        let body = self.parse_block()?;
        Ok(Stmt::new(StmtKind::While { cond, body }, span))
    }

    fn parse_for_stmt(&mut self, is_parallel: bool) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // for
        let (var, var_pattern) = if is_parallel {
            (
                self.expect_identifier("expected loop variable after 'for'")?,
                None,
            )
        } else {
            let pat = self.parse_destruct_pattern_or_comma()?;
            match pat {
                DestructPattern::Ident(v) => (v, None),
                other => ("_destruct".to_string(), Some(other)),
            }
        };
        self.expect(&TokenKind::In, "expected 'in' after loop variable")?;
        let iter = self.parse_expr()?;
        let filter = if self.match_kind(&TokenKind::If) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        self.expect(&TokenKind::Colon, "expected ':' after for header")?;
        let body = self.parse_block()?;
        let kind = if is_parallel {
            StmtKind::ParallelFor {
                var,
                iter,
                filter,
                body,
            }
        } else {
            StmtKind::For {
                var,
                var_pattern,
                iter,
                filter,
                body,
            }
        };
        Ok(Stmt::new(kind, span))
    }

    fn parse_fn_decl(
        &mut self,
        is_async: bool,
        visibility: Visibility,
        is_final: bool,
        decorators: Vec<Decorator>,
    ) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // fn

        let return_type = if self.match_kind(&TokenKind::Colon) {
            Some(self.parse_type_expr()?)
        } else {
            None
        };

        let name = self.expect_identifier("expected function name")?;
        let type_params = self.parse_type_params()?;
        let params = self.parse_fn_params()?;
        let mut return_type = return_type;
        if return_type.is_none()
            && matches!(self.peek_kind(), TokenKind::Minus)
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Greater)
        {
            self.advance(); // -
            self.advance(); // >
            return_type = Some(self.parse_type_expr()?);
        }

        let is_abstract_fn = decorators.contains(&Decorator::Abstract);
        let body = if is_abstract_fn && !matches!(self.peek_kind(), TokenKind::Colon) {
            self.expect_stmt_end()?;
            vec![Stmt::new(StmtKind::Pass, span)]
        } else {
            self.expect(&TokenKind::Colon, "expected ':' before function body")?;
            self.parse_block()?
        };

        Ok(Stmt::new(
            StmtKind::FnDecl {
                name,
                type_params,
                params,
                return_type,
                body,
                is_async,
                visibility,
                is_final,
                decorators,
            },
            span,
        ))
    }

    fn parse_fn_params(&mut self) -> Result<Vec<Param>, Diagnostic> {
        self.expect(&TokenKind::LParen, "expected '(' after function name")?;
        let mut params = Vec::new();
        if !matches!(self.peek_kind(), TokenKind::RParen) {
            loop {
                let p_span = self.current_span();
                let p_name = self.expect_identifier("expected parameter name")?;
                let type_ann = if self.match_kind(&TokenKind::Colon) {
                    Some(self.parse_type_expr()?)
                } else {
                    None
                };
                let default = if self.match_kind(&TokenKind::Assign) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                params.push(Param {
                    name: p_name,
                    type_ann,
                    default,
                    span: p_span,
                });
                if !self.match_kind(&TokenKind::Comma) {
                    break;
                }
            }
        }
        self.expect(&TokenKind::RParen, "expected ')' after parameters")?;
        Ok(params)
    }

    fn try_parse_init_decl(
        &mut self,
        visibility: Visibility,
        is_final: bool,
        decorators: Vec<Decorator>,
    ) -> Result<Option<Stmt>, Diagnostic> {
        let saved = self.pos;
        let span = self.current_span();
        self.advance(); // init
        if !matches!(self.peek_kind(), TokenKind::LParen) {
            self.pos = saved;
            return Ok(None);
        }
        let Ok(params) = self.parse_fn_params() else {
            self.pos = saved;
            return Ok(None);
        };
        if !self.match_kind(&TokenKind::Colon) {
            self.pos = saved;
            return Ok(None);
        }
        let body = self.parse_block()?;
        Ok(Some(Stmt::new(
            StmtKind::FnDecl {
                name: "init".to_string(),
                type_params: Vec::new(),
                params,
                return_type: None,
                body,
                is_async: false,
                visibility,
                is_final,
                decorators,
            },
            span,
        )))
    }

    fn parse_decorated_or_modified_decl(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        let mut decorators = Vec::new();
        while self.match_kind(&TokenKind::At) {
            let is_stmt_end_next = matches!(
                self.peek_kind_at(1),
                Some(TokenKind::Newline | TokenKind::Dedent | TokenKind::Eof)
            );
            let dec = if self.match_kind(&TokenKind::Abstract) {
                Decorator::Abstract
            } else if is_stmt_end_next
                && matches!(
                    self.peek_kind(),
                    TokenKind::Identifier(dname)
                        if matches!(
                            dname.as_str(),
                            "staticmethod" | "classmethod" | "property" | "setter" | "abstract"
                        )
                )
            {
                let dname = self.expect_identifier("expected decorator name after '@'")?;
                match dname.as_str() {
                    "staticmethod" => Decorator::StaticMethod,
                    "classmethod" => Decorator::ClassMethod,
                    "property" => Decorator::Property,
                    "setter" => Decorator::Setter,
                    "abstract" => Decorator::Abstract,
                    _ => unreachable!(),
                }
            } else {
                let expr = self.parse_expr()?;
                Decorator::Custom(expr)
            };
            decorators.push(dec);
            self.expect_stmt_end()?;
            self.skip_newlines();
        }

        let mut visibility = Visibility::Public;
        let mut is_abstract = false;
        let mut is_final = false;
        let mut is_frozen = false;

        loop {
            match self.peek_kind() {
                TokenKind::Public => {
                    visibility = Visibility::Public;
                    self.advance();
                }
                TokenKind::Private => {
                    visibility = Visibility::Private;
                    self.advance();
                }
                TokenKind::Protected => {
                    visibility = Visibility::Protected;
                    self.advance();
                }
                TokenKind::Abstract => {
                    is_abstract = true;
                    self.advance();
                }
                TokenKind::Final => {
                    is_final = true;
                    self.advance();
                }
                TokenKind::Frozen => {
                    is_frozen = true;
                    self.advance();
                }
                _ => break,
            }
        }

        match self.peek_kind() {
            TokenKind::Class => self.parse_class_decl(is_abstract, is_final, is_frozen, decorators),
            TokenKind::Async => {
                self.advance();
                if !matches!(self.peek_kind(), TokenKind::Fn) {
                    return Err(Diagnostic::new(
                        DiagnosticKind::SyntaxError,
                        "expected 'fn' after 'async'",
                        Some(self.current_span()),
                    ));
                }
                self.parse_fn_decl(true, visibility, is_final, decorators)
            }
            TokenKind::Fn => self.parse_fn_decl(false, visibility, is_final, decorators),
            TokenKind::Identifier(n) if n == "init" => self
                .try_parse_init_decl(visibility, is_final, decorators)?
                .ok_or_else(|| {
                    Diagnostic::new(
                        DiagnosticKind::SyntaxError,
                        "expected constructor 'init(self, ...):'",
                        Some(span),
                    )
                }),
            TokenKind::Cont => self.parse_const_decl(visibility),
            TokenKind::Identifier(_) => {
                let name = self.expect_identifier("expected field or attribute name")?;
                let type_ann = if self.match_kind(&TokenKind::Colon) {
                    Some(self.parse_type_expr()?)
                } else {
                    None
                };
                self.expect(
                    &TokenKind::Assign,
                    "expected '=' in member attribute declaration",
                )?;
                let value = self.parse_expr()?;
                self.expect_stmt_end()?;
                Ok(Stmt::new(
                    StmtKind::Assign {
                        name,
                        is_const: false,
                        type_ann,
                        visibility,
                        value,
                    },
                    span,
                ))
            }
            _ => Err(Diagnostic::new(
                DiagnosticKind::SyntaxError,
                "expected 'fn', 'init', 'class', or attribute declaration after modifiers",
                Some(self.current_span()),
            )),
        }
    }

    fn parse_class_decl(
        &mut self,
        is_abstract: bool,
        is_final: bool,
        is_frozen: bool,
        decorators: Vec<Decorator>,
    ) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // class
        let name = self.expect_identifier("expected class name after 'class'")?;
        let type_params = self.parse_type_params()?;
        let mut parent = None;
        let mut parent_type_args = Vec::new();
        let mut interfaces = Vec::new();

        if self.match_kind(&TokenKind::LParen) {
            let p = self.expect_identifier("expected parent class name")?;
            if self.match_kind(&TokenKind::LBracket) {
                parent_type_args = self.parse_type_arg_list()?;
            }
            self.expect(&TokenKind::RParen, "expected ')' after parent class name")?;
            parent = Some(p);
        } else if self.match_kind(&TokenKind::Extends) {
            parent = Some(self.expect_identifier("expected parent class name after 'extends'")?);
            if self.match_kind(&TokenKind::LBracket) {
                parent_type_args = self.parse_type_arg_list()?;
            }
        }

        if self.match_kind(&TokenKind::Implements) {
            loop {
                interfaces
                    .push(self.expect_identifier("expected interface name after 'implements'")?);
                if !self.match_kind(&TokenKind::Comma) {
                    break;
                }
            }
        }

        self.expect(&TokenKind::Colon, "expected ':' before class body")?;
        let body = self.parse_block()?;
        let has_abstract_method = body.iter().any(|s| {
            matches!(
                &s.kind,
                StmtKind::FnDecl { decorators, .. } if decorators.contains(&Decorator::Abstract)
            )
        });
        Ok(Stmt::new(
            StmtKind::ClassDecl {
                name,
                type_params,
                parent,
                parent_type_args,
                interfaces,
                is_abstract: is_abstract || has_abstract_method,
                is_final,
                is_frozen,
                decorators,
                body,
            },
            span,
        ))
    }

    fn parse_enum_decl(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // enum
        let name = self.expect_identifier("expected enum name after 'enum'")?;
        let type_params = self.parse_type_params()?;
        self.expect(&TokenKind::Colon, "expected ':' before enum body")?;
        self.expect(&TokenKind::Newline, "expected newline before enum body")?;
        self.skip_newlines();
        self.expect(&TokenKind::Indent, "expected indented enum body")?;

        let mut variants = Vec::new();
        let mut methods = Vec::new();
        self.skip_newlines();
        while !matches!(self.peek_kind(), TokenKind::Dedent | TokenKind::Eof) {
            match self.peek_kind() {
                TokenKind::Pass => {
                    self.advance();
                    self.expect_stmt_end()?;
                }
                TokenKind::Fn
                | TokenKind::Async
                | TokenKind::At
                | TokenKind::Public
                | TokenKind::Private
                | TokenKind::Protected
                | TokenKind::Final => {
                    methods.push(self.parse_stmt()?);
                }
                _ => {
                    let v_span = self.current_span();
                    let vname = self.expect_identifier("expected enum variant name")?;
                    let mut fields = Vec::new();
                    let mut value = None;
                    if self.match_kind(&TokenKind::LParen) {
                        if !matches!(self.peek_kind(), TokenKind::RParen) {
                            loop {
                                if matches!(self.peek_kind(), TokenKind::Identifier(_))
                                    && matches!(self.peek_kind_at(1), Some(TokenKind::Colon))
                                {
                                    let fname = self.expect_identifier("expected field name")?;
                                    self.advance(); // :
                                    let fty = self.parse_type_expr()?;
                                    fields.push((Some(fname), Some(fty)));
                                } else if matches!(
                                    self.peek_kind(),
                                    TokenKind::Identifier(id)
                                        if id.chars().next().is_some_and(|c| c.is_lowercase())
                                            && !matches!(
                                                id.as_str(),
                                                "ig" | "f"
                                                    | "b"
                                                    | "s"
                                                    | "c"
                                                    | "big"
                                                    | "cx"
                                                    | "list"
                                                    | "tuple"
                                                    | "set"
                                                    | "map"
                                                    | "fn"
                                            )
                                            && matches!(
                                                self.peek_kind_at(1),
                                                Some(TokenKind::Comma | TokenKind::RParen)
                                            )
                                ) {
                                    let fname = self.expect_identifier("expected field name")?;
                                    fields.push((Some(fname), None));
                                } else {
                                    let fty = self.parse_type_expr()?;
                                    fields.push((None, Some(fty)));
                                }
                                if !self.match_kind(&TokenKind::Comma) {
                                    break;
                                }
                                if matches!(self.peek_kind(), TokenKind::RParen) {
                                    break;
                                }
                            }
                        }
                        self.expect(&TokenKind::RParen, "expected ')' after variant fields")?;
                    } else if self.match_kind(&TokenKind::Assign) {
                        value = Some(self.parse_expr()?);
                    }
                    self.expect_stmt_end()?;
                    variants.push(EnumVariantDef {
                        name: vname,
                        fields,
                        value,
                        span: v_span,
                    });
                }
            }
            self.skip_newlines();
        }
        self.expect(&TokenKind::Dedent, "expected dedent after enum body")?;
        Ok(Stmt::new(
            StmtKind::EnumDecl {
                name,
                type_params,
                variants,
                methods,
            },
            span,
        ))
    }

    fn parse_interface_decl(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // interface
        let name = self.expect_identifier("expected interface name after 'interface'")?;
        let type_params = self.parse_type_params()?;
        self.expect(&TokenKind::Colon, "expected ':' after interface name")?;
        self.expect(
            &TokenKind::Newline,
            "expected newline before interface body",
        )?;
        self.skip_newlines();
        self.expect(&TokenKind::Indent, "expected indented interface body")?;

        let mut methods = Vec::new();
        self.skip_newlines();
        while !matches!(self.peek_kind(), TokenKind::Dedent | TokenKind::Eof) {
            if self.match_kind(&TokenKind::Pass) {
                self.expect_stmt_end()?;
                self.skip_newlines();
                continue;
            }
            let m_span = self.current_span();
            self.expect(
                &TokenKind::Fn,
                "expected 'fn' method signature inside interface",
            )?;
            let return_type = if self.match_kind(&TokenKind::Colon) {
                Some(self.parse_type_expr()?)
            } else {
                None
            };
            let mname = self.expect_identifier("expected method name inside interface")?;
            let params = self.parse_fn_params()?;
            let mut return_type = return_type;
            if return_type.is_none()
                && matches!(self.peek_kind(), TokenKind::Minus)
                && self
                    .tokens
                    .get(self.pos + 1)
                    .is_some_and(|t| t.kind == TokenKind::Greater)
            {
                self.advance(); // -
                self.advance(); // >
                return_type = Some(self.parse_type_expr()?);
            }
            if self.match_kind(&TokenKind::Colon) {
                let _ = self.parse_block()?;
            } else {
                self.expect_stmt_end()?;
            }
            methods.push(InterfaceMethodSig {
                name: mname,
                params,
                return_type,
                span: m_span,
            });
            self.skip_newlines();
        }
        self.expect(&TokenKind::Dedent, "expected dedent after interface body")?;
        Ok(Stmt::new(
            StmtKind::InterfaceDecl {
                name,
                type_params,
                methods,
            },
            span,
        ))
    }

    fn parse_try_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // try
        self.expect(&TokenKind::Colon, "expected ':' after 'try'")?;
        let body = self.parse_block()?;

        let mut handlers = Vec::new();
        let mut finally_body = None;

        loop {
            self.skip_newlines();
            if self.match_kind(&TokenKind::Handle) {
                let h_span = self.current_span();
                let (error_type, binding) = if self.match_kind(&TokenKind::Colon) {
                    (None, None)
                } else {
                    let err_ty =
                        self.expect_identifier("expected error type or ':' after 'handle'")?;
                    let var_name = if self.match_kind(&TokenKind::As) {
                        Some(self.expect_identifier("expected binding name after 'as'")?)
                    } else {
                        None
                    };
                    self.expect(&TokenKind::Colon, "expected ':' after handle clause")?;
                    (Some(err_ty), var_name)
                };
                let h_body = self.parse_block()?;
                handlers.push(HandleClause {
                    error_type,
                    binding,
                    body: h_body,
                    span: h_span,
                });
            } else {
                break;
            }
        }

        self.skip_newlines();
        if self.match_kind(&TokenKind::Finally) {
            self.expect(&TokenKind::Colon, "expected ':' after 'finally'")?;
            finally_body = Some(self.parse_block()?);
        }

        if handlers.is_empty() && finally_body.is_none() {
            return Err(Diagnostic::new(
                DiagnosticKind::SyntaxError,
                "'try:' must be followed by at least one 'handle' or 'finally' block",
                Some(span),
            ));
        }

        Ok(Stmt::new(
            StmtKind::Try {
                body,
                handlers,
                finally_body,
            },
            span,
        ))
    }

    fn parse_throw_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // throw
        let expr = if self.at_stmt_end() {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect_stmt_end()?;
        Ok(Stmt::new(StmtKind::Throw { expr }, span))
    }

    fn parse_module_path(&mut self) -> Result<Vec<String>, Diagnostic> {
        let mut parts = vec![self.expect_identifier("expected module name")?];
        while self.match_kind(&TokenKind::Dot) {
            parts.push(self.expect_identifier("expected submodule name after '.'")?);
        }
        Ok(parts)
    }

    fn parse_import_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // import
        let path = self.parse_module_path()?;
        let alias = if self.match_kind(&TokenKind::As) {
            Some(self.expect_identifier("expected alias after 'as'")?)
        } else {
            None
        };
        self.expect_stmt_end()?;
        Ok(Stmt::new(
            StmtKind::Import(ImportItem::Module { path, alias }),
            span,
        ))
    }

    fn parse_from_import_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // from
        let path = self.parse_module_path()?;
        self.expect(&TokenKind::Import, "expected 'import' after module path")?;
        let mut names = Vec::new();
        loop {
            let name = self.expect_identifier("expected symbol name to import")?;
            let alias = if self.match_kind(&TokenKind::As) {
                Some(self.expect_identifier("expected alias after 'as'")?)
            } else {
                None
            };
            names.push((name, alias));
            if !self.match_kind(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_stmt_end()?;
        Ok(Stmt::new(
            StmtKind::Import(ImportItem::From { path, names }),
            span,
        ))
    }

    fn parse_export_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // export
        let inner = match self.peek_kind() {
            TokenKind::Async => {
                self.advance();
                if !matches!(self.peek_kind(), TokenKind::Fn) {
                    return Err(Diagnostic::new(
                        DiagnosticKind::SyntaxError,
                        "expected 'fn' after 'async'",
                        Some(span),
                    ));
                }
                self.parse_fn_decl(true, Visibility::Public, false, Vec::new())?
            }
            TokenKind::Fn => self.parse_fn_decl(false, Visibility::Public, false, Vec::new())?,
            TokenKind::Class => self.parse_class_decl(false, false, false, Vec::new())?,
            TokenKind::Enum => self.parse_enum_decl()?,
            TokenKind::Interface => self.parse_interface_decl()?,
            TokenKind::At | TokenKind::Abstract | TokenKind::Final | TokenKind::Frozen => {
                self.parse_decorated_or_modified_decl()?
            }
            TokenKind::Cont => self.parse_const_decl(Visibility::Public)?,
            TokenKind::Identifier(_) => self.parse_ident_led_stmt()?,
            _ => {
                return Err(Diagnostic::new(
                    DiagnosticKind::SyntaxError,
                    "'export' can only precede a function, class, interface, constant, or variable declaration",
                    Some(span),
                ));
            }
        };
        Ok(Stmt::new(StmtKind::Export(Box::new(inner)), span))
    }

    fn parse_return_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // return
        let mut values = Vec::new();
        if !self.at_stmt_end() {
            loop {
                values.push(self.parse_expr()?);
                if !self.match_kind(&TokenKind::Comma) {
                    break;
                }
            }
        }
        self.expect_stmt_end()?;
        Ok(Stmt::new(StmtKind::Return { values }, span))
    }

    fn parse_yield_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        let span = self.current_span();
        self.advance(); // yield
        let value = if self.at_stmt_end() {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect_stmt_end()?;
        Ok(Stmt::new(StmtKind::Yield { value }, span))
    }

    fn try_parse_destruct_assign(&mut self, is_const: bool) -> Result<Option<Stmt>, Diagnostic> {
        let span = self.current_span();
        let saved = self.pos;
        if let Ok(pat) = self.parse_destruct_atom() {
            if matches!(pat, DestructPattern::Tuple(_) | DestructPattern::List(_))
                && self.match_kind(&TokenKind::Assign)
            {
                let value = self.parse_expr()?;
                self.expect_stmt_end()?;
                return Ok(Some(Stmt::new(
                    StmtKind::DestructAssign {
                        pattern: pat,
                        is_const,
                        value,
                    },
                    span,
                )));
            }
        }
        self.pos = saved;
        Ok(None)
    }

    fn parse_destruct_pattern_or_comma(&mut self) -> Result<DestructPattern, Diagnostic> {
        let first = self.parse_destruct_atom()?;
        if !matches!(self.peek_kind(), TokenKind::Comma) {
            return Ok(first);
        }
        let mut elems = vec![first];
        while self.match_kind(&TokenKind::Comma) {
            if matches!(
                self.peek_kind(),
                TokenKind::Assign | TokenKind::In | TokenKind::RParen | TokenKind::RBracket
            ) {
                break;
            }
            elems.push(self.parse_destruct_atom()?);
        }
        Ok(DestructPattern::Tuple(elems))
    }

    fn parse_destruct_atom(&mut self) -> Result<DestructPattern, Diagnostic> {
        let span = self.current_span();
        match self.peek_kind().clone() {
            TokenKind::Star => {
                self.advance();
                let name =
                    self.expect_identifier("expected identifier after '*' in destructuring")?;
                if name == "_" {
                    Ok(DestructPattern::Rest(None))
                } else {
                    Ok(DestructPattern::Rest(Some(name)))
                }
            }
            TokenKind::LParen => {
                self.advance();
                let mut elems = Vec::new();
                if !matches!(self.peek_kind(), TokenKind::RParen) {
                    loop {
                        elems.push(self.parse_destruct_atom()?);
                        if !self.match_kind(&TokenKind::Comma) {
                            break;
                        }
                        if matches!(self.peek_kind(), TokenKind::RParen) {
                            break;
                        }
                    }
                }
                self.expect(&TokenKind::RParen, "expected ')' in tuple destructuring")?;
                Ok(DestructPattern::Tuple(elems))
            }
            TokenKind::LBracket => {
                self.advance();
                let mut elems = Vec::new();
                if !matches!(self.peek_kind(), TokenKind::RBracket) {
                    loop {
                        elems.push(self.parse_destruct_atom()?);
                        if !self.match_kind(&TokenKind::Comma) {
                            break;
                        }
                        if matches!(self.peek_kind(), TokenKind::RBracket) {
                            break;
                        }
                    }
                }
                self.expect(&TokenKind::RBracket, "expected ']' in list destructuring")?;
                Ok(DestructPattern::List(elems))
            }
            TokenKind::Identifier(name) => {
                self.advance();
                Ok(DestructPattern::Ident(name))
            }
            _ => Err(Diagnostic::new(
                DiagnosticKind::SyntaxError,
                "expected destructuring target",
                Some(span),
            )),
        }
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, Diagnostic> {
        self.expect(
            &TokenKind::Newline,
            "expected newline before indented block",
        )?;
        self.skip_newlines();
        self.expect(&TokenKind::Indent, "expected indented block")?;

        let mut stmts = Vec::new();
        self.skip_newlines();
        while !matches!(self.peek_kind(), TokenKind::Dedent | TokenKind::Eof) {
            stmts.push(self.parse_stmt()?);
            self.skip_newlines();
        }
        self.expect(&TokenKind::Dedent, "expected dedent after block")?;
        Ok(stmts)
    }

    fn parse_type_expr(&mut self) -> Result<TypeExpr, Diagnostic> {
        let _span = self.current_span();
        let base = if self.match_kind(&TokenKind::Void) {
            TypeExpr::Void
        } else if self.match_kind(&TokenKind::LParen) {
            let mut items = Vec::new();
            items.push(self.parse_type_expr()?);
            while self.match_kind(&TokenKind::Comma) {
                items.push(self.parse_type_expr()?);
            }
            self.expect(&TokenKind::RParen, "expected ')' after tuple type")?;
            TypeExpr::Tuple(items)
        } else {
            let name = self.expect_identifier("expected type name")?;
            match name.as_str() {
                "ig" => TypeExpr::Ig,
                "f" => TypeExpr::F,
                "b" => TypeExpr::B,
                "s" => TypeExpr::S,
                "c" => TypeExpr::C,
                "big" => TypeExpr::Big,
                "cx" => TypeExpr::Cx,
                "list" if self.match_kind(&TokenKind::LBracket) => {
                    let inner = self.parse_type_expr()?;
                    self.expect(&TokenKind::RBracket, "expected ']' after list element type")?;
                    TypeExpr::List(Box::new(inner))
                }
                "set" if self.match_kind(&TokenKind::LBracket) => {
                    let inner = self.parse_type_expr()?;
                    self.expect(&TokenKind::RBracket, "expected ']' after set element type")?;
                    TypeExpr::Set(Box::new(inner))
                }
                "map" if self.match_kind(&TokenKind::LBracket) => {
                    let key_ty = self.parse_type_expr()?;
                    self.expect(&TokenKind::Comma, "expected ',' in map[K, V] type")?;
                    let val_ty = self.parse_type_expr()?;
                    self.expect(&TokenKind::RBracket, "expected ']' after map value type")?;
                    TypeExpr::Map(Box::new(key_ty), Box::new(val_ty))
                }
                "Channel" if self.match_kind(&TokenKind::LBracket) => {
                    let inner = self.parse_type_expr()?;
                    self.expect(&TokenKind::RBracket, "expected ']' after Channel type")?;
                    TypeExpr::Channel(Box::new(inner))
                }
                other if self.match_kind(&TokenKind::LBracket) => {
                    let args = self.parse_type_arg_list()?;
                    TypeExpr::Generic {
                        name: other.to_string(),
                        args,
                    }
                }
                other => TypeExpr::Custom(other.to_string()),
            }
        };

        if self.match_kind(&TokenKind::Question) {
            Ok(TypeExpr::Optional(Box::new(base)))
        } else {
            Ok(base)
        }
    }

    fn parse_type_params(&mut self) -> Result<Vec<String>, Diagnostic> {
        if !self.match_kind(&TokenKind::LBracket) {
            return Ok(Vec::new());
        }
        let mut params = Vec::new();
        loop {
            params.push(self.expect_identifier("expected generic type parameter name")?);
            if !self.match_kind(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RBracket, "expected ']' after type parameters")?;
        Ok(params)
    }

    fn parse_type_arg_list(&mut self) -> Result<Vec<TypeExpr>, Diagnostic> {
        let mut args = Vec::new();
        loop {
            args.push(self.parse_type_expr()?);
            if !self.match_kind(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RBracket, "expected ']' after type arguments")?;
        Ok(args)
    }

    // ---- Pratt Expression Parser ----

    fn parse_expr(&mut self) -> Result<Expr, Diagnostic> {
        self.parse_expr_bp(0)
    }

    fn parse_expr_bp(&mut self, min_bp: u8) -> Result<Expr, Diagnostic> {
        self.enter_depth()?;
        let res = self.parse_expr_bp_inner(min_bp);
        self.depth -= 1;
        res
    }

    fn parse_expr_bp_inner(&mut self, min_bp: u8) -> Result<Expr, Diagnostic> {
        let mut lhs = self.parse_prefix()?;

        loop {
            // Postfix calls and indexing
            match self.peek_kind() {
                TokenKind::LParen => {
                    let call_span = lhs.span;
                    if let ExprKind::Ident(ref name) = lhs.kind {
                        if name == "range" {
                            lhs = self.parse_range_expr(call_span)?;
                            continue;
                        }
                    }
                    let args = self.parse_call_args()?;
                    lhs = Expr::new(
                        ExprKind::Call {
                            callee: Box::new(lhs),
                            args,
                        },
                        call_span,
                    );
                    continue;
                }
                TokenKind::Dot => {
                    let dot_span = lhs.span;
                    self.advance(); // .
                    let member = self.expect_member_name()?;
                    if matches!(self.peek_kind(), TokenKind::LParen) {
                        let args = self.parse_call_args()?;
                        lhs = Expr::new(
                            ExprKind::MethodCall {
                                target: Box::new(lhs),
                                method: member,
                                args,
                            },
                            dot_span,
                        );
                    } else {
                        lhs = Expr::new(
                            ExprKind::FieldAccess {
                                target: Box::new(lhs),
                                field: member,
                            },
                            dot_span,
                        );
                    }
                    continue;
                }
                TokenKind::LBracket => {
                    let idx_span = lhs.span;
                    if let Some(type_args) = self.try_parse_generic_call_type_args() {
                        lhs = Expr::new(
                            ExprKind::GenericInst {
                                target: Box::new(lhs),
                                type_args,
                            },
                            idx_span,
                        );
                        continue;
                    }
                    lhs = self.parse_index_or_slice(lhs, idx_span)?;
                    continue;
                }
                _ => {}
            }

            let Some((op, l_bp, r_bp)) = infix_binding_power(self.peek_kind()) else {
                break;
            };
            if l_bp < min_bp {
                break;
            }

            let op_span = self.current_span();
            self.advance();
            let rhs = self.parse_expr_bp(r_bp)?;
            lhs = Expr::new(
                ExprKind::Binary {
                    left: Box::new(lhs),
                    op,
                    right: Box::new(rhs),
                },
                op_span,
            );
        }

        Ok(lhs)
    }

    fn parse_prefix(&mut self) -> Result<Expr, Diagnostic> {
        let span = self.current_span();
        match self.peek_kind().clone() {
            TokenKind::Int(n) => {
                self.advance();
                Ok(Expr::new(ExprKind::Int(n), span))
            }
            TokenKind::BigInt(raw) => {
                self.advance();
                Ok(Expr::new(ExprKind::BigInt(raw), span))
            }
            TokenKind::Float(f) => {
                self.advance();
                Ok(Expr::new(ExprKind::Float(f), span))
            }
            TokenKind::Imag(im) => {
                self.advance();
                Ok(Expr::new(ExprKind::Imag(im), span))
            }
            TokenKind::Bool(b) => {
                self.advance();
                Ok(Expr::new(ExprKind::Bool(b), span))
            }
            TokenKind::Str(s) => {
                self.advance();
                Ok(Expr::new(ExprKind::Str(s), span))
            }
            TokenKind::Null => {
                self.advance();
                Ok(Expr::new(ExprKind::Null, span))
            }
            TokenKind::Identifier(name)
                if name == "Channel"
                    && matches!(self.peek_kind_at(1), Some(TokenKind::LBracket)) =>
            {
                self.advance(); // Channel
                self.advance(); // [
                let elem_ty = self.parse_type_expr()?;
                self.expect(&TokenKind::RBracket, "expected ']' after Channel type")?;
                self.expect(&TokenKind::LParen, "expected '()' after Channel[T]")?;
                self.expect(&TokenKind::RParen, "expected ')' after '('")?;
                Ok(Expr::new(ExprKind::ChannelInit(Some(elem_ty)), span))
            }
            TokenKind::Identifier(name) => {
                self.advance();
                Ok(Expr::new(ExprKind::Ident(name), span))
            }
            TokenKind::Super => {
                self.advance();
                Ok(Expr::new(ExprKind::Super, span))
            }
            TokenKind::Await => {
                self.advance();
                let inner = self.parse_expr_bp(13)?;
                Ok(Expr::new(ExprKind::Await(Box::new(inner)), span))
            }
            TokenKind::Spawn => {
                self.advance();
                let inner = self.parse_expr_bp(13)?;
                Ok(Expr::new(ExprKind::Spawn(Box::new(inner)), span))
            }
            TokenKind::Minus => {
                self.advance();
                let rhs = self.parse_expr_bp(13)?; // Tighter than *, tighter/equal to unary
                Ok(Expr::new(
                    ExprKind::Unary {
                        op: UnaryOp::Neg,
                        expr: Box::new(rhs),
                    },
                    span,
                ))
            }
            TokenKind::Not => {
                self.advance();
                let rhs = self.parse_expr_bp(5)?; // Above and/or, below comparisons
                Ok(Expr::new(
                    ExprKind::Unary {
                        op: UnaryOp::Not,
                        expr: Box::new(rhs),
                    },
                    span,
                ))
            }
            TokenKind::Take => self.parse_take_expr(),
            TokenKind::LParen => {
                if let Some(lambda) = self.try_parse_lambda(span)? {
                    return Ok(lambda);
                }
                self.advance();
                if self.match_kind(&TokenKind::RParen) {
                    return Ok(Expr::new(ExprKind::Tuple(Vec::new()), span));
                }
                let first = self.parse_expr()?;
                if self.match_kind(&TokenKind::Comma) {
                    let mut items = vec![first];
                    if !matches!(self.peek_kind(), TokenKind::RParen) {
                        loop {
                            items.push(self.parse_expr()?);
                            if !self.match_kind(&TokenKind::Comma) {
                                break;
                            }
                            if matches!(self.peek_kind(), TokenKind::RParen) {
                                break;
                            }
                        }
                    }
                    self.expect(&TokenKind::RParen, "expected ')' after tuple elements")?;
                    Ok(Expr::new(ExprKind::Tuple(items), span))
                } else {
                    self.expect(&TokenKind::RParen, "expected ')' after expression")?;
                    Ok(first)
                }
            }
            TokenKind::LBrace => {
                self.advance();
                if self.match_kind(&TokenKind::RBrace) {
                    return Ok(Expr::new(ExprKind::Map(Vec::new()), span));
                }
                let first = self.parse_expr()?;
                if self.match_kind(&TokenKind::Colon) {
                    let first_val = self.parse_expr()?;
                    let mut pairs = vec![(first, first_val)];
                    while self.match_kind(&TokenKind::Comma) {
                        if matches!(self.peek_kind(), TokenKind::RBrace) {
                            break;
                        }
                        let k = self.parse_expr()?;
                        self.expect(&TokenKind::Colon, "expected ':' between map key and value")?;
                        let v = self.parse_expr()?;
                        pairs.push((k, v));
                    }
                    self.expect(&TokenKind::RBrace, "expected '}' after map literal")?;
                    Ok(Expr::new(ExprKind::Map(pairs), span))
                } else {
                    let mut elems = vec![first];
                    while self.match_kind(&TokenKind::Comma) {
                        if matches!(self.peek_kind(), TokenKind::RBrace) {
                            break;
                        }
                        elems.push(self.parse_expr()?);
                    }
                    self.expect(&TokenKind::RBrace, "expected '}' after set literal")?;
                    Ok(Expr::new(ExprKind::Set(elems), span))
                }
            }
            TokenKind::LBracket => {
                self.advance();
                let mut items = Vec::new();
                if !matches!(self.peek_kind(), TokenKind::RBracket) {
                    loop {
                        items.push(self.parse_expr()?);
                        if !self.match_kind(&TokenKind::Comma) {
                            break;
                        }
                        if matches!(self.peek_kind(), TokenKind::RBracket) {
                            break;
                        }
                    }
                }
                self.expect(&TokenKind::RBracket, "expected ']' after list elements")?;
                Ok(Expr::new(ExprKind::List(items), span))
            }
            other => Err(Diagnostic::new(
                DiagnosticKind::SyntaxError,
                format!("unexpected token {:?} in expression", other),
                Some(span),
            )),
        }
    }

    fn try_parse_lambda(&mut self, span: Span) -> Result<Option<Expr>, Diagnostic> {
        let saved = self.pos;
        self.advance(); // (
        let mut params = Vec::new();
        if !matches!(self.peek_kind(), TokenKind::RParen) {
            loop {
                let p_span = self.current_span();
                let TokenKind::Identifier(p_name) = self.peek_kind().clone() else {
                    self.pos = saved;
                    return Ok(None);
                };
                self.advance();
                let type_ann = if self.match_kind(&TokenKind::Colon) {
                    match self.parse_type_expr() {
                        Ok(ty) => Some(ty),
                        Err(_) => {
                            self.pos = saved;
                            return Ok(None);
                        }
                    }
                } else {
                    None
                };
                params.push(Param {
                    name: p_name,
                    type_ann,
                    default: None,
                    span: p_span,
                });
                if !self.match_kind(&TokenKind::Comma) {
                    break;
                }
            }
        }
        if !self.match_kind(&TokenKind::RParen) || !self.match_kind(&TokenKind::Arrow) {
            self.pos = saved;
            return Ok(None);
        }
        let body = self.parse_expr()?;
        Ok(Some(Expr::new(
            ExprKind::Lambda {
                params,
                body: Box::new(body),
            },
            span,
        )))
    }

    fn parse_take_expr(&mut self) -> Result<Expr, Diagnostic> {
        let span = self.current_span();
        self.advance(); // take
        let expr = self.parse_expr_bp(8)?; // stop before `in` (bp 7)
        self.expect(&TokenKind::In, "expected 'in' in take comprehension")?;
        let iter = self.parse_expr()?;
        let mut extra_clauses = Vec::new();
        while self.match_kind(&TokenKind::For) {
            let v2 = self.expect_identifier("expected variable name after 'for' in nested take")?;
            self.expect(&TokenKind::In, "expected 'in' after nested take variable")?;
            let it2 = self.parse_expr()?;
            extra_clauses.push((v2, it2));
        }
        let filter = if self.match_kind(&TokenKind::If) {
            Some(Box::new(self.parse_expr()?))
        } else {
            None
        };
        let var = find_comprehension_var(&expr).ok_or_else(|| {
            Diagnostic::new(
                DiagnosticKind::SyntaxError,
                "take comprehension expression must reference an iteration variable",
                Some(span),
            )
        })?;
        Ok(Expr::new(
            ExprKind::Take {
                expr: Box::new(expr),
                var,
                iter: Box::new(iter),
                extra_clauses,
                filter,
            },
            span,
        ))
    }

    fn try_parse_generic_call_type_args(&mut self) -> Option<Vec<TypeExpr>> {
        let saved = self.pos;
        if !self.match_kind(&TokenKind::LBracket) {
            return None;
        }
        let mut args = Vec::new();
        loop {
            let Ok(ty) = self.parse_type_expr() else {
                self.pos = saved;
                return None;
            };
            args.push(ty);
            if !self.match_kind(&TokenKind::Comma) {
                break;
            }
        }
        if !self.match_kind(&TokenKind::RBracket) || !matches!(self.peek_kind(), TokenKind::LParen)
        {
            self.pos = saved;
            return None;
        }
        Some(args)
    }

    fn parse_index_or_slice(&mut self, target: Expr, span: Span) -> Result<Expr, Diagnostic> {
        self.expect(&TokenKind::LBracket, "expected '['")?;

        // `[to stop[:step]]` or `[:stop[:step]]` or `[::step]`
        if self.match_kind(&TokenKind::To) || self.match_kind(&TokenKind::Colon) {
            return self.parse_slice_tail(target, None, span);
        }

        let first = self.parse_expr()?;
        if self.match_kind(&TokenKind::To) || self.match_kind(&TokenKind::Colon) {
            return self.parse_slice_tail(target, Some(Box::new(first)), span);
        }

        self.expect(&TokenKind::RBracket, "expected ']' after index")?;
        Ok(Expr::new(
            ExprKind::Index {
                target: Box::new(target),
                index: Box::new(first),
            },
            span,
        ))
    }

    fn parse_slice_tail(
        &mut self,
        target: Expr,
        start: Option<Box<Expr>>,
        span: Span,
    ) -> Result<Expr, Diagnostic> {
        let stop = if matches!(self.peek_kind(), TokenKind::Colon | TokenKind::RBracket) {
            None
        } else {
            Some(Box::new(self.parse_expr()?))
        };
        let step = if self.match_kind(&TokenKind::Colon)
            && !matches!(self.peek_kind(), TokenKind::RBracket)
        {
            Some(Box::new(self.parse_expr()?))
        } else {
            None
        };
        self.expect(&TokenKind::RBracket, "expected ']' after slice")?;
        Ok(Expr::new(
            ExprKind::Slice {
                target: Box::new(target),
                start,
                stop,
                step,
            },
            span,
        ))
    }

    fn expect_member_name(&mut self) -> Result<String, Diagnostic> {
        let span = self.current_span();
        match self.peek_kind().clone() {
            TokenKind::Identifier(name) => {
                self.advance();
                Ok(name)
            }
            TokenKind::Is => {
                self.advance();
                Ok("is".to_string())
            }
            TokenKind::In => {
                self.advance();
                Ok("in".to_string())
            }
            _ => Err(Diagnostic::new(
                DiagnosticKind::SyntaxError,
                "expected method name after '.'",
                Some(span),
            )),
        }
    }

    fn parse_call_args(&mut self) -> Result<Vec<CallArg>, Diagnostic> {
        self.expect(&TokenKind::LParen, "expected '('")?;
        let mut args = Vec::new();
        let mut seen_named = false;

        if !matches!(self.peek_kind(), TokenKind::RParen) {
            loop {
                let arg_span = self.current_span();
                if matches!(self.peek_kind(), TokenKind::Identifier(_))
                    && matches!(self.peek_kind_at(1), Some(TokenKind::Assign))
                {
                    seen_named = true;
                    let name = self.expect_identifier("expected argument name")?;
                    self.advance(); // =
                    let value = self.parse_expr()?;
                    args.push(CallArg {
                        name: Some(name),
                        value,
                    });
                } else {
                    if seen_named {
                        return Err(Diagnostic::new(
                            DiagnosticKind::SyntaxError,
                            "positional arguments must precede named arguments",
                            Some(arg_span),
                        ));
                    }
                    let value = self.parse_expr()?;
                    args.push(CallArg { name: None, value });
                }

                if !self.match_kind(&TokenKind::Comma) {
                    break;
                }
                if matches!(self.peek_kind(), TokenKind::RParen) {
                    break;
                }
            }
        }

        self.expect(&TokenKind::RParen, "expected ')' after arguments")?;
        Ok(args)
    }

    fn parse_range_expr(&mut self, span: Span) -> Result<Expr, Diagnostic> {
        self.expect(&TokenKind::LParen, "expected '(' after 'range'")?;
        let first = self.parse_expr()?;

        let (start, stop, step) = if self.match_kind(&TokenKind::To) {
            let stop = self.parse_expr()?;
            let step = if self.match_kind(&TokenKind::Step) {
                Some(Box::new(self.parse_expr()?))
            } else {
                None
            };
            (Some(Box::new(first)), Box::new(stop), step)
        } else {
            (None, Box::new(first), None)
        };

        self.expect(&TokenKind::RParen, "expected ')' after range")?;
        Ok(Expr::new(ExprKind::Range { start, stop, step }, span))
    }

    // ---- Helpers ----

    fn enter_depth(&mut self) -> Result<(), Diagnostic> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            return Err(Diagnostic::new(
                DiagnosticKind::SyntaxError,
                "maximum nesting depth exceeded",
                Some(self.current_span()),
            ));
        }
        Ok(())
    }

    fn skip_newlines(&mut self) {
        while matches!(self.peek_kind(), TokenKind::Newline) {
            self.advance();
        }
    }

    fn at_stmt_end(&self) -> bool {
        matches!(
            self.peek_kind(),
            TokenKind::Newline | TokenKind::Dedent | TokenKind::Eof
        )
    }

    fn expect_stmt_end(&mut self) -> Result<(), Diagnostic> {
        if self.at_stmt_end() {
            while matches!(self.peek_kind(), TokenKind::Newline) {
                self.advance();
            }
            Ok(())
        } else {
            Err(Diagnostic::new(
                DiagnosticKind::SyntaxError,
                format!("expected end of statement, found {:?}", self.peek_kind()),
                Some(self.current_span()),
            ))
        }
    }

    fn expect_identifier(&mut self, msg: &str) -> Result<String, Diagnostic> {
        let span = self.current_span();
        match self.peek_kind().clone() {
            TokenKind::Identifier(name) => {
                self.advance();
                Ok(name)
            }
            _ => Err(Diagnostic::new(
                DiagnosticKind::SyntaxError,
                msg,
                Some(span),
            )),
        }
    }

    fn expect(&mut self, expected: &TokenKind, msg: &str) -> Result<(), Diagnostic> {
        if self.peek_kind() == expected {
            self.advance();
            Ok(())
        } else {
            Err(Diagnostic::new(
                DiagnosticKind::SyntaxError,
                format!("{} (found {:?})", msg, self.peek_kind()),
                Some(self.current_span()),
            ))
        }
    }

    fn match_kind(&mut self, expected: &TokenKind) -> bool {
        if self.peek_kind() == expected {
            self.advance();
            true
        } else {
            false
        }
    }

    fn peek_kind(&self) -> &TokenKind {
        self.tokens
            .get(self.pos)
            .map(|t| &t.kind)
            .unwrap_or(&TokenKind::Eof)
    }

    fn peek_kind_at(&self, offset: usize) -> Option<&TokenKind> {
        self.tokens.get(self.pos + offset).map(|t| &t.kind)
    }

    fn current_span(&self) -> Span {
        self.tokens
            .get(self.pos)
            .map(|t| t.span)
            .unwrap_or_default()
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek_kind(), TokenKind::Eof)
    }

    fn advance(&mut self) -> Option<&Token> {
        if self.pos < self.tokens.len() {
            let tok = &self.tokens[self.pos];
            self.pos += 1;
            Some(tok)
        } else {
            None
        }
    }
}

fn find_comprehension_var(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Ident(name) => Some(name.clone()),
        ExprKind::Unary { expr: inner, .. } => find_comprehension_var(inner),
        ExprKind::Binary { left, right, .. } => {
            find_comprehension_var(left).or_else(|| find_comprehension_var(right))
        }
        ExprKind::Tuple(items) | ExprKind::List(items) | ExprKind::Set(items) => {
            items.iter().find_map(find_comprehension_var)
        }
        ExprKind::Call { args, callee } => args
            .iter()
            .find_map(|a| find_comprehension_var(&a.value))
            .or_else(|| find_comprehension_var(callee)),
        ExprKind::MethodCall { target, args, .. } => find_comprehension_var(target)
            .or_else(|| args.iter().find_map(|a| find_comprehension_var(&a.value))),
        ExprKind::Index { target, index } => {
            find_comprehension_var(index).or_else(|| find_comprehension_var(target))
        }
        ExprKind::FieldAccess { target, .. } => find_comprehension_var(target),
        _ => None,
    }
}

fn token_to_aug_op(kind: &TokenKind) -> Option<AugOp> {
    match kind {
        TokenKind::PlusAssign => Some(AugOp::Add),
        TokenKind::MinusAssign => Some(AugOp::Sub),
        TokenKind::StarAssign => Some(AugOp::Mul),
        TokenKind::SlashAssign => Some(AugOp::Div),
        TokenKind::SlashSlashAssign => Some(AugOp::FloorDiv),
        TokenKind::PercentAssign => Some(AugOp::Mod),
        _ => None,
    }
}

fn infix_binding_power(kind: &TokenKind) -> Option<(BinaryOp, u8, u8)> {
    match kind {
        TokenKind::Or => Some((BinaryOp::Or, 1, 2)),
        TokenKind::And => Some((BinaryOp::And, 3, 4)),
        TokenKind::EqualEqual => Some((BinaryOp::Eq, 7, 8)),
        TokenKind::BangEqual => Some((BinaryOp::NotEq, 7, 8)),
        TokenKind::Less => Some((BinaryOp::Lt, 7, 8)),
        TokenKind::LessEqual => Some((BinaryOp::LtEq, 7, 8)),
        TokenKind::Greater => Some((BinaryOp::Gt, 7, 8)),
        TokenKind::GreaterEqual => Some((BinaryOp::GtEq, 7, 8)),
        TokenKind::In => Some((BinaryOp::In, 7, 8)),
        TokenKind::Is => Some((BinaryOp::Is, 7, 8)),
        TokenKind::Pipe => Some((BinaryOp::BitOr, 8, 9)),
        TokenKind::Caret => Some((BinaryOp::BitXor, 8, 9)),
        TokenKind::Ampersand => Some((BinaryOp::BitAnd, 8, 9)),
        TokenKind::Plus => Some((BinaryOp::Add, 9, 10)),
        TokenKind::Minus => Some((BinaryOp::Sub, 9, 10)),
        TokenKind::Star => Some((BinaryOp::Mul, 11, 12)),
        TokenKind::Slash => Some((BinaryOp::Div, 11, 12)),
        TokenKind::SlashSlash => Some((BinaryOp::FloorDiv, 11, 12)),
        TokenKind::Percent => Some((BinaryOp::Mod, 11, 12)),
        TokenKind::StarStar => Some((BinaryOp::Pow, 15, 14)), // right-associative
        _ => None,
    }
}
