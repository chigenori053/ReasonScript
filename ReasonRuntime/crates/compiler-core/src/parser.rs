//! Parse a source unit before resolving names across its package.
//! Unsupported declarations must not silently disappear from emitted IR.
mod pattern;
use crate::{Diagnostic, Kind, Token};
pub(crate) use pattern::{Arm, Pattern};

use std::rc::Rc;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Type {
    Int,
    Bool,
    Float,
    String,
    Unknown,
    Null,
    Tensor,
    TensorReceipt,
    GraphSummary,
    // Scalar dtype is determined by the VM. It cannot be a Tensor handle.
    Scalar,
    Builder(Rc<std::cell::OnceCell<Type>>),
    Optional(Rc<Type>),
    Array(Rc<Type>),
    Tuple(Rc<[Type]>),
    Set(Rc<Type>),
    Map(Rc<Type>, Rc<Type>),
    Named(Rc<str>),
}

pub(crate) struct Record<'a> {
    pub name: Token<'a>,
    pub fields: Vec<(Token<'a>, Type)>,
}

pub(crate) struct Import<'a> {
    pub at: Token<'a>,
    pub path: String,
    pub alias: Option<&'a str>,
}
pub(crate) struct Unit<'a> {
    pub package: Option<Token<'a>>,
    pub modules: Vec<Module<'a>>,
}
#[derive(PartialEq, Eq, Clone, Copy)]
pub(crate) enum SymbolKind {
    Function,
    Calculation,
    Record,
    Enum,
}
pub(crate) struct Module<'a> {
    pub name: Token<'a>,
    pub imports: Vec<Import<'a>>,
    pub symbols: Vec<(Token<'a>, bool, SymbolKind)>,
    pub enums: std::collections::HashMap<&'a str, Vec<&'a str>>,
    pub records: Vec<Record<'a>>,
    pub functions: Vec<Declaration<'a>>,
    pub calculations: Vec<Declaration<'a>>,
}

pub(crate) struct Declaration<'a> {
    pub public: bool,
    pub parameters: Vec<(Token<'a>, Type)>,
    pub returns: Option<Type>,
    pub name: Token<'a>,
    pub body: Vec<Statement<'a>>,
}

pub(crate) enum Loop<'a> {
    While(Expr<'a>),
    Forever,
    For(Token<'a>, Expr<'a>),
}

pub(crate) enum Statement<'a> {
    Assign {
        name: Token<'a>,
        declare: bool,
        annotation: Option<Type>,
        value: Expr<'a>,
    },
    Eval(Expr<'a>),
    Update(Token<'a>, Expr<'a>, Expr<'a>),
    Exit(Token<'a>, Expr<'a>),
    If(
        Token<'a>,
        Vec<(Expr<'a>, Vec<Statement<'a>>)>,
        Option<Vec<Statement<'a>>>,
    ),
    Repeat(Token<'a>, Loop<'a>, Vec<Statement<'a>>),
    Match(Token<'a>, Expr<'a>, Vec<Arm<'a>>),
    Transfer(Token<'a>),
}

pub(crate) enum Expr<'a> {
    Qualified(Vec<Token<'a>>, Token<'a>),
    Atom(Token<'a>),
    Collection(Token<'a>, Vec<Expr<'a>>),
    Struct(Token<'a>, Vec<(Token<'a>, Expr<'a>)>),
    Member(Box<Expr<'a>>, Token<'a>),
    BuiltinCall(Token<'a>, Token<'a>, Vec<Expr<'a>>, (usize, usize)),
    Float(f64),
    String(&'a str),
    Call(Vec<Token<'a>>, Token<'a>, Vec<Expr<'a>>, (usize, usize)),
    Unary(Token<'a>, Box<Expr<'a>>),
    Binary(Token<'a>, Box<Expr<'a>>, Box<Expr<'a>>),
}

impl Expr<'_> {
    // The reference frontend parses the first if condition after consuming
    // its arms. Its call sites inherit the last statement's location.
    fn set_call_span(&mut self, location: (usize, usize)) {
        match self {
            Self::Call(_, _, args, span) | Self::BuiltinCall(_, _, args, span) => {
                *span = location;
                for arg in args {
                    arg.set_call_span(location);
                }
            }
            Self::Collection(_, items) => {
                for item in items {
                    item.set_call_span(location);
                }
            }
            Self::Struct(_, fields) => {
                for (_, v) in fields {
                    v.set_call_span(location);
                }
            }
            Self::Member(item, _) | Self::Unary(_, item) => item.set_call_span(location),
            Self::Binary(_, a, b) => {
                a.set_call_span(location);
                b.set_call_span(location);
            }
            _ => {}
        }
    }
}

struct Parser<'t, 's> {
    statement: (usize, usize),
    tokens: &'t [Token<'s>],
    at: usize,
    span: (usize, usize),
}

pub(crate) fn parse<'s>(tokens: &[Token<'s>]) -> Result<Unit<'s>, Diagnostic> {
    let mut parser = Parser {
        tokens,
        at: 0,
        span: (0, 0),
        statement: (0, 0),
    };
    parser.skip_lines();
    let package = if parser.eat("package") {
        let name = parser.name()?;
        if parser.current().value != "\n" {
            return Err(name.error("PAR-0004", "PV-1 invalid package declaration"));
        }
        parser.end_line()?;
        Some(name)
    } else {
        None
    };
    let mut modules = Vec::new();
    while parser.current().token_type != Kind::EOF {
        modules.push(parse_module(&mut parser)?);
    }
    if modules.is_empty() {
        return Err(parser.unsupported("expected a module or model"));
    }
    Ok(Unit { package, modules })
}
fn parse_module<'s>(parser: &mut Parser<'_, 's>) -> Result<Module<'s>, Diagnostic> {
    parser.eat("pub");
    if !parser.eat("module") && !parser.eat("model") {
        return Err(parser.unsupported("expected a module or model"));
    }
    let module = parser.namespace_name()?;
    let mut imports = Vec::new();
    let mut symbols = Vec::new();

    parser.expect("{")?;
    parser.end_line()?;
    let mut enums = std::collections::HashMap::new();
    let mut records = Vec::new();
    let mut functions = Vec::new();
    let mut calculations = Vec::new();
    while parser.current().value != "}" {
        if parser.eat("import") {
            let at = parser.namespace_name()?;
            let mut path = at.value.to_owned();
            while parser.eat(".") {
                path.push('.');
                path.push_str(parser.namespace_name()?.value);
            }
            let alias = if parser.eat("as") {
                Some(parser.namespace_name()?.value)
            } else {
                None
            };
            parser.end_line()?;
            imports.push(Import { at, path, alias });
            continue;
        }
        let public = parser.eat("pub") || parser.eat("export");
        let function = parser.eat("fn");
        let record = !function && parser.eat("struct");
        let enumeration = !function && !record && parser.eat("enum");
        if !function && !record && !enumeration {
            parser.expect("calculation")?;
        }
        let name = parser.name()?;
        let kind = if function {
            SymbolKind::Function
        } else if record {
            SymbolKind::Record
        } else if enumeration {
            SymbolKind::Enum
        } else {
            SymbolKind::Calculation
        };
        symbols.push((name, public, kind));
        if enumeration {
            parser.expect("{")?;
            parser.end_line()?;
            let mut variants = Vec::new();
            let mut seen = std::collections::HashSet::new();
            while !parser.eat("}") {
                let variant = parser.name()?;
                if !seen.insert(variant.value) {
                    return Err(variant.error(
                        "TYP-0001",
                        format!("TV-7 duplicate enum value: {}", variant.value),
                    ));
                }
                variants.push(variant.value);
                parser.end_line()?;
            }
            parser.end_line()?;
            enums.insert(name.value, variants);
            continue;
        }
        if record {
            let fields = parser.fields(|p| p.annotation())?;
            parser.end_line()?;
            records.push(Record { name, fields });
            continue;
        }
        let mut parameters = Vec::new();
        if function {
            parser.expect("(")?;
            parser.skip_lines();
            if !parser.eat(")") {
                let mut seen = std::collections::HashSet::new();
                loop {
                    let param = parser.current();
                    if !parser.eat("goal") {
                        parser.name()?;
                    }
                    if !seen.insert(param.value) {
                        return Err(param.error(
                            "PAR-0001",
                            format!("FN-006 duplicate parameter: {}", param.value),
                        ));
                    }
                    parser.expect(":")?;
                    parameters.push((param, parser.annotation()?));
                    parser.skip_lines();
                    if parser.eat(")") {
                        break;
                    }
                    parser.expect(",")?;
                    parser.skip_lines();
                    if parser.current().value == ")" {
                        return Err(parser
                            .current()
                            .error("PAR-0001", "FN-002 parameter type required: "));
                    }
                }
            }
        }
        let returns = if parser.eat("->") || (function && parser.eat(":")) {
            Some(parser.annotation()?)
        } else if function {
            return Err(parser.unsupported("expected a typed return"));
        } else {
            None
        };
        let body = Declaration {
            name,
            public,
            parameters,
            returns,
            body: parser.block(function, 0)?,
        };
        if function {
            functions.push(body);
        } else {
            calculations.push(body);
        }
    }
    parser.expect("}")?;
    parser.skip_lines();
    Ok(Module {
        name: module,
        imports,
        symbols,
        records,
        enums,
        functions,
        calculations,
    })
}

impl<'s> Parser<'_, 's> {
    fn current(&self) -> Token<'s> {
        self.tokens[self.at]
    }

    fn unsupported(&self, what: &str) -> Diagnostic {
        self.current().error("NATIVE-UNSUPPORTED", what)
    }

    fn eat(&mut self, value: &str) -> bool {
        if self.current().value == value {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, value: &str) -> Result<(), Diagnostic> {
        if self.eat(value) {
            Ok(())
        } else {
            Err(self.unsupported(&format!("expected {value}")))
        }
    }

    fn skip_lines(&mut self) {
        while self.eat("\n") {}
    }

    fn end_line(&mut self) -> Result<(), Diagnostic> {
        self.expect("\n")?;
        self.skip_lines();
        Ok(())
    }

    fn namespace_name(&mut self) -> Result<Token<'s>, Diagnostic> {
        let t = self.current();
        if self.eat("model") {
            Ok(t)
        } else {
            self.name()
        }
    }
    fn name(&mut self) -> Result<Token<'s>, Diagnostic> {
        let token = self.current();
        if !is_name(token) {
            return Err(self.unsupported("expected an ASCII identifier"));
        }
        self.at += 1;
        Ok(token)
    }

    fn block(&mut self, function: bool, depth: usize) -> Result<Vec<Statement<'s>>, Diagnostic> {
        if depth > 32 {
            return Err(self.current().error(
                "NATIVE-LIMIT",
                "control flow nesting exceeds native compiler limit",
            ));
        }
        self.expect("{")?;
        let compact = depth == 0 && function && self.current().token_type != Kind::NewLine;
        if !compact {
            self.end_line()?;
        }
        let mut body = Vec::new();
        while self.current().value != "}" {
            let token = self.current();
            self.statement = (token.line, token.column);
            let statement = if self.eat("if") {
                let mut branches = Vec::new();
                loop {
                    let condition = self.expression(1, &mut 64)?;
                    let arm = self.block(function, depth + 1)?;
                    branches.push((condition, arm));
                    if !self.eat("elif") {
                        break;
                    }
                }
                let otherwise = if self.eat("else") {
                    Some(self.block(function, depth + 1)?)
                } else {
                    None
                };
                branches[0].0.set_call_span(self.statement);
                body.push(Statement::If(token, branches, otherwise));
                continue;
            } else if matches!(token.value, "while" | "loop" | "for") {
                self.at += 1;
                let kind = match token.value {
                    "while" => Loop::While(self.expression(1, &mut 64)?),
                    "for" => {
                        let iterator = self.name()?;
                        self.expect("in")?;
                        Loop::For(iterator, self.expression(1, &mut 64)?)
                    }
                    _ => Loop::Forever,
                };
                body.push(Statement::Repeat(
                    token,
                    kind,
                    self.block(function, depth + 1)?,
                ));
                continue;
            } else if self.eat("match") {
                let subject = self.expression(1, &mut 64)?;
                body.push(Statement::Match(
                    token,
                    subject,
                    self.arms(function, depth + 1)?,
                ));
                continue;
            } else {
                self.simple(function)?
            };
            body.push(statement);
            if compact {
                break;
            }
            self.end_line()?;
        }
        self.expect("}")?;
        if depth > 0 && matches!(self.current().value, "elif" | "else") {
            return Ok(body);
        }
        self.end_line()?;
        Ok(body)
    }

    fn simple(&mut self, function: bool) -> Result<Statement<'s>, Diagnostic> {
        let token = self.current();
        Ok(if self.eat("break") || self.eat("continue") {
            Statement::Transfer(token)
        } else if function && self.eat("return") || !function && self.eat("result") {
            if !function {
                self.expect("=")?;
                if self.current().token_type == Kind::NewLine {
                    return Err(self
                        .current()
                        .error("PAR-0001", "unsupported calculation statement: result ="));
                }
            }
            Statement::Exit(token, self.expression(1, &mut 64)?)
        } else {
            if self.builtin_call_start() {
                let expr = self.expression(1, &mut 64)?;
                if !matches!(expr, Expr::BuiltinCall(..)) {
                    return Err(token.error(
                        "PAR-0001",
                        "ST-060 ExpressionStatementNode root must be CallExpressionNode",
                    ));
                }
                return Ok(Statement::Eval(expr));
            }
            let declare = self.eat("let");
            let name = self.current();
            if !(function && self.eat("result")) {
                self.name()?;
            }
            if !declare && matches!(self.current().value, "[" | ".") {
                let target = self.postfix(Expr::Atom(name), &mut 63)?;
                self.expect("=")?;
                return Ok(Statement::Update(
                    name,
                    target,
                    self.expression(1, &mut 64)?,
                ));
            }
            let annotation = if declare && self.eat(":") {
                Some(self.annotation()?)
            } else {
                None
            };
            self.expect("=")?;
            Statement::Assign {
                name,
                declare,
                annotation,
                value: self.expression(1, &mut 64)?,
            }
        })
    }
    fn annotation(&mut self) -> Result<Type, Diagnostic> {
        self.type_at(0)
    }

    fn type_at(&mut self, depth: usize) -> Result<Type, Diagnostic> {
        let token = self.current();
        if depth >= 24 {
            return Err(token.error("NATIVE-LIMIT", "type nesting exceeds native compiler limit"));
        }
        if self.eat("optional") {
            self.expect("<")?;
            let ty = self.type_at(depth + 1)?;
            self.expect(">")?;
            return Ok(Type::Optional(ty.into()));
        }
        if self.eat("[") {
            let ty = self.type_at(depth + 1)?;
            self.expect("]")?;
            return Ok(Type::Array(ty.into()));
        }
        if self.eat("(") {
            let mut fields = vec![self.type_at(depth + 1)?];
            while self.eat(",") {
                fields.push(self.type_at(depth + 1)?);
            }
            self.expect(")")?;
            return Ok(Type::Tuple(fields.into()));
        }
        if self.eat("map") || self.eat("set") {
            self.expect("<")?;
            let first = self.type_at(depth + 1)?;
            let ty = if token.value == "map" {
                self.expect(",")?;
                Type::Map(first.into(), self.type_at(depth + 1)?.into())
            } else {
                Type::Set(first.into())
            };
            self.expect(">")?;
            return Ok(ty);
        }
        let ty = match token.value {
            "Tensor" => Type::Tensor,
            "null" | "Null" => Type::Null,
            "GraphSummary" => Type::GraphSummary,
            "int" | "Int" => Type::Int,
            "bool" | "Bool" => Type::Bool,
            "float" | "Float" => Type::Float,
            "string" | "String" => Type::String,
            name if is_name(token) => Type::Named(name.into()),
            _ => return Err(self.unsupported("expected type")),
        };
        self.at += 1;
        Ok(ty)
    }

    fn field_name(&mut self) -> Result<Token<'s>, Diagnostic> {
        let field = self.current();
        if !is_field(field) {
            return Err(self.unsupported("expected field name"));
        }
        self.at += 1;
        Ok(field)
    }

    fn fields<T>(
        &mut self,
        mut value: impl FnMut(&mut Self) -> Result<T, Diagnostic>,
    ) -> Result<Vec<(Token<'s>, T)>, Diagnostic> {
        self.expect("{")?;
        let multiline = self.eat("\n");
        self.skip_lines();
        let mut fields = Vec::new();
        while !self.eat("}") {
            let field = self.field_name()?;
            self.expect(":")?;
            fields.push((field, value(self)?));
            if multiline {
                self.end_line()?;
            } else if self.current().value != "}" {
                self.expect(",")?;
            }
        }
        Ok(fields)
    }

    fn postfix(
        &mut self,
        mut base: Expr<'s>,
        remaining: &mut usize,
    ) -> Result<Expr<'s>, Diagnostic> {
        while matches!(self.current().value, "[" | ".") {
            let op = self.current();
            *remaining = remaining.checked_sub(1).ok_or_else(|| {
                op.error("NATIVE-LIMIT", "expression exceeds native compiler limit")
            })?;
            if self.eat("[") {
                let index = self.expression(1, remaining)?;
                self.expect("]")?;
                base = Expr::Binary(op, Box::new(base), Box::new(index));
            } else {
                self.expect(".")?;
                let member = self.current();
                if !is_field(member) && member.token_type != Kind::Number {
                    return Err(self.unsupported("expected field or tuple index"));
                }
                self.at += 1;
                base = Expr::Member(Box::new(base), member);
            }
        }
        Ok(base)
    }

    fn builtin_call_start(&self) -> bool {
        self.tokens.get(self.at + 1).is_some_and(|t| t.value == ".")
            && self.tokens.get(self.at + 3).is_some_and(|t| t.value == "(")
            && (matches!(
                self.current().value,
                "map" | "set" | "array" | "tensor" | "optimizer" | "graph" | "relation"
            ) || ((is_name(self.current()) || self.current().value == "result")
                && matches!(self.tokens[self.at + 2].value, "append" | "finish")))
    }

    fn reference(&mut self, remaining: &mut usize) -> Result<Expr<'s>, Diagnostic> {
        let builtin = self.builtin_call_start();
        let first = if builtin || matches!(self.current().value, "goal" | "result") {
            let token = self.current();
            self.at += 1;
            token
        } else {
            self.namespace_name()?
        };
        // A brace following a condition or iterable starts its block.
        if self.current().value == "{" {
            let mut look = self.tokens[self.at + 1..]
                .iter()
                .skip_while(|t| t.token_type == Kind::NewLine);
            if look.next().is_some_and(|t| is_field(*t))
                && look.next().is_some_and(|t| t.value == ":")
            {
                return Ok(Expr::Struct(
                    first,
                    self.fields(|p| p.expression(1, remaining))?,
                ));
            }
        }
        let mut module = Vec::new();
        let mut name = first;
        if builtin {
            self.expect(".")?;
            name = self.name()?;
        } else {
            while self.eat("::") {
                module.push(name);
                name = self.namespace_name()?;
            }
            if self.current().value != "(" {
                if module.is_empty() {
                    return Ok(Expr::Atom(first));
                }
                return Ok(Expr::Qualified(module, name));
            }
        }
        self.expect("(")?;
        let mut args = Vec::new();
        self.skip_lines();
        if !self.eat(")") {
            loop {
                args.push(self.expression(1, remaining)?);
                self.skip_lines();
                if self.eat(")") {
                    break;
                }
                self.expect(",")?;
                self.skip_lines();
                if self.current().value == ")" {
                    return Err(self
                        .current()
                        .error("PAR-0001", "EX-V004 trailing comma is not supported"));
                }
            }
        }
        if builtin || (module.is_empty() && name.value == "int") {
            Ok(Expr::BuiltinCall(first, name, args, self.span))
        } else {
            Ok(Expr::Call(module, name, args, self.span))
        }
    }

    // Bound both recursion and left-associated tree size before constructing the IR.
    fn expression(&mut self, min: u8, remaining: &mut usize) -> Result<Expr<'s>, Diagnostic> {
        let token = self.current();
        if *remaining == 64 {
            self.span = (token.line, token.column);
        }
        if *remaining == 0 {
            return Err(token.error("NATIVE-LIMIT", "expression exceeds native compiler limit"));
        }
        *remaining -= 1;
        let mut lhs = if self.eat("some") {
            self.expect("(")?;
            let item = self.expression(1, remaining)?;
            self.expect(")")?;
            Expr::Unary(token, Box::new(item))
        } else if self.eat("none") || self.eat("null") {
            Expr::Atom(token)
        } else if self.eat("(") {
            let inner = self.expression(1, remaining)?;
            if self.eat(",") {
                let mut elements = vec![inner];
                loop {
                    if self.current().value == ")" {
                        return Err(self
                            .current()
                            .error("PAR-0001", "tuple trailing comma is not supported"));
                    }
                    elements.push(self.expression(1, remaining)?);
                    if self.eat(")") {
                        break;
                    }
                    self.expect(",")?;
                }
                Expr::Collection(token, elements)
            } else {
                self.expect(")")?;
                inner
            }
        } else if self.eat("-") || self.eat("!") {
            Expr::Unary(token, Box::new(self.expression(7, remaining)?))
        } else if self.eat("[") {
            let mut elements = Vec::new();
            self.skip_lines();
            if !self.eat("]") {
                loop {
                    elements.push(self.expression(1, remaining)?);
                    self.skip_lines();
                    if self.eat("]") {
                        break;
                    }
                    self.expect(",")?;
                    self.skip_lines();
                    if self.current().value == "]" {
                        return Err(self
                            .current()
                            .error("PAR-0001", "array trailing comma is not supported"));
                    }
                }
            }
            Expr::Collection(token, elements)
        } else if self.builtin_call_start() {
            self.reference(remaining)?
        } else if self.eat("map") || self.eat("set") {
            self.expect("{")?;
            self.end_line()?;
            let mut elements = Vec::new();
            while !self.eat("}") {
                elements.push(self.expression(1, remaining)?);
                if token.value == "map" {
                    self.expect(":")?;
                    elements.push(self.expression(1, remaining)?);
                }
                self.end_line()?;
            }
            Expr::Collection(token, elements)
        } else if is_name(token) || matches!(token.value, "model" | "result" | "goal") {
            self.reference(remaining)?
        } else if token.value.starts_with(['"', '\'']) && !token.value.contains('\\') {
            self.at += 1;
            Expr::String(&token.value[1..token.value.len() - 1])
        } else if token.token_type == Kind::Number && token.value.is_ascii() {
            self.at += 1;
            if self.eat(".") {
                let fraction = self.current();
                if fraction.token_type != Kind::Number {
                    return Err(self.unsupported("expected decimal fraction"));
                }
                self.at += 1;
                let value = format!("{}.{}", token.value, fraction.value)
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| token.error("NATIVE-UNSUPPORTED", "expected finite float"))?;
                Expr::Float(value)
            } else {
                Expr::Atom(token)
            }
        } else if matches!(token.value, "true" | "false") {
            self.at += 1;
            Expr::Atom(token)
        } else if token.token_type == Kind::NewLine || token.token_type == Kind::EOF {
            return Err(token.error("PAR-0001", "D-001 binary operator is missing operand"));
        } else {
            return Err(self.unsupported("expected a scalar expression"));
        };
        lhs = self.postfix(lhs, remaining)?;
        loop {
            let op = self.current();
            let precedence = match op.value {
                "||" => 1,
                "&&" => 2,
                "==" | "!=" | "<" | ">" | "<=" | ">=" => 4,
                "+" | "-" => 5,
                "*" | "/" | "%" => 6,
                _ => break,
            };
            if precedence < min {
                break;
            }
            self.at += 1;
            let rhs = self.expression(precedence + 1, remaining)?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }
}

fn is_field(t: Token<'_>) -> bool {
    t.value == "object" || is_name(t)
}

fn is_name(t: Token<'_>) -> bool {
    t.token_type == Kind::Identifier
        && t.value.is_ascii()
        && t.value
            .starts_with(|c: char| c == '_' || c.is_ascii_alphabetic())
}
