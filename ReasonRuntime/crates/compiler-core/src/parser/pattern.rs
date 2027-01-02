use super::{is_name, Expr, Parser, Statement, Type};
use crate::{Diagnostic, Kind, Token};
use serde_json::{json, Value};
use std::collections::HashSet;

pub(crate) struct Arm<'a> {
    pub at: Token<'a>,
    pub pattern: Pattern<'a>,
    pub guard: Option<Expr<'a>>,
    pub body: Vec<Statement<'a>>,
}

pub(crate) enum Pattern<'a> {
    Wildcard,
    Default,
    Name(Token<'a>),
    Binding(Token<'a>),
    Literal(Type, Value),
    Range(Type, Value, Value, bool),
    Variant(Token<'a>, Token<'a>),
    None,
    Some(Box<Self>),
    Record(Token<'a>, Vec<(Token<'a>, Self)>),
    Or(Vec<Self>),
}

impl<'s> Parser<'_, 's> {
    pub(super) fn arms(
        &mut self,
        function: bool,
        depth: usize,
    ) -> Result<Vec<Arm<'s>>, Diagnostic> {
        if depth > 32 {
            return Err(self.current().error(
                "NATIVE-LIMIT",
                "control flow nesting exceeds native compiler limit",
            ));
        }
        self.expect("{")?;
        self.end_line()?;
        let mut arms = Vec::new();
        while !self.eat("}") {
            let at = self.current();
            let pattern = self.pattern(0, false)?;
            let guard = if self.eat("when") {
                Some(self.expression(1, &mut 64)?)
            } else {
                None
            };
            self.expect("=>")?;
            let body = if self.current().value == "{" {
                self.block(function, depth)?
            } else {
                let stmt = self.simple(function)?;
                self.end_line()?;
                vec![stmt]
            };
            arms.push(Arm {
                at,
                pattern,
                guard,
                body,
            });
        }
        self.end_line()?;
        Ok(arms)
    }

    fn pattern(&mut self, depth: usize, bind: bool) -> Result<Pattern<'s>, Diagnostic> {
        if depth >= 24 {
            return Err(self.current().error(
                "NATIVE-LIMIT",
                "pattern nesting exceeds native compiler limit",
            ));
        }
        let first = self.pattern_atom(depth, bind)?;
        if !self.eat("|") {
            return Ok(first);
        }
        let mut alternatives = vec![first];
        loop {
            alternatives.push(self.pattern_atom(depth, bind)?);
            if !self.eat("|") {
                break;
            }
        }
        Ok(Pattern::Or(alternatives))
    }

    fn pattern_atom(&mut self, depth: usize, bind: bool) -> Result<Pattern<'s>, Diagnostic> {
        let t = self.current();
        if self.eat("default") {
            return Ok(Pattern::Default);
        }
        if self.eat("_") {
            return Ok(Pattern::Wildcard);
        }
        if self.eat("none") {
            return Ok(Pattern::None);
        }
        if self.eat("some") {
            self.expect("(")?;
            let binding = self.current();
            if matches!(binding.value, "true" | "false" | "null" | "none")
                && self.tokens.get(self.at + 1).is_some_and(|t| t.value == ")")
            {
                return Err(binding.error(
                    "TYP-0001",
                    format!(
                        "OV-6 OptionalPatternNode.binding is a reserved keyword: {}",
                        binding.value
                    ),
                ));
            }
            let inner = if self.eat("_") {
                Pattern::Binding(self.tokens[self.at - 1])
            } else {
                self.pattern(depth + 1, true)?
            };
            self.expect(")")?;
            return Ok(Pattern::Some(Box::new(inner)));
        }
        if self.eat("true") || self.eat("false") {
            return Ok(Pattern::Literal(Type::Bool, json!(t.value == "true")));
        }
        if self.eat("null") {
            return Ok(Pattern::Literal(Type::Null, Value::Null));
        }
        if t.value.starts_with(['"', '\'']) && !t.value.contains('\\') {
            self.at += 1;
            return Ok(Pattern::Literal(
                Type::String,
                json!(&t.value[1..t.value.len() - 1]),
            ));
        }
        if t.token_type == Kind::Number || t.value == "-" {
            let (ty, lo) = self.pattern_number()?;
            if !self.eat(".") {
                return Ok(Pattern::Literal(ty, lo));
            }
            self.expect(".")?;
            let inclusive = !self.eat("<");
            let (other, hi) = self.pattern_number()?;
            if ty != other {
                return Err(t.error(
                    "PAR-0001",
                    "RP-001 range endpoints must have identical numeric types",
                ));
            }
            let descending = if ty == Type::Int {
                lo.as_i64() > hi.as_i64()
            } else {
                lo.as_f64() > hi.as_f64()
            };
            if descending || (!inclusive && lo == hi) {
                return Err(t.error("PAR-0001", "RP-003 InvalidRange"));
            }
            return Ok(Pattern::Range(ty, lo, hi, inclusive));
        }
        if !is_name(t) {
            return Err(t.error(
                "PAR-0001",
                "pattern must be an identifier, literal, or wildcard",
            ));
        }
        let name = self.name()?;
        if self.eat(".") {
            return Ok(Pattern::Variant(name, self.name()?));
        }
        if self.eat("{") {
            let mut fields = Vec::new();
            let mut seen = HashSet::new();
            self.skip_lines();
            while !self.eat("}") {
                let field = self.field_name()?;
                if !seen.insert(field.value) {
                    return Err(field.error("PAR-0001", "SP-001 duplicate struct field"));
                }
                let pattern = if self.eat(":") {
                    self.pattern(depth + 1, true)?
                } else {
                    Pattern::Binding(field)
                };
                fields.push((field, pattern));
                self.skip_lines();
                if self.current().value != "}" {
                    self.expect(",")?;
                    self.skip_lines();
                }
            }
            return Ok(Pattern::Record(name, fields));
        }
        Ok(if bind {
            Pattern::Binding(name)
        } else {
            Pattern::Name(name)
        })
    }

    fn pattern_number(&mut self) -> Result<(Type, Value), Diagnostic> {
        let negative = self.eat("-");
        let token = self.current();
        let invalid = || {
            token.error(
                "PAR-0001",
                "RP-002 only int and float range patterns are supported",
            )
        };
        if token.token_type != Kind::Number {
            return Err(invalid());
        }
        self.at += 1;
        let mut value = if negative {
            format!("-{}", token.value)
        } else {
            token.value.to_owned()
        };
        if self.current().value == "."
            && self
                .tokens
                .get(self.at + 1)
                .is_some_and(|t| t.token_type == Kind::Number)
        {
            value.push('.');
            value.push_str(self.tokens[self.at + 1].value);
            self.at += 2;
            let v = value
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .ok_or_else(invalid)?;
            Ok((Type::Float, json!(v)))
        } else {
            Ok((
                Type::Int,
                json!(value.parse::<i64>().map_err(|_| invalid())?),
            ))
        }
    }
}

impl<'a> Pattern<'a> {
    pub(crate) fn family(&self) -> std::mem::Discriminant<Self> {
        match self {
            Self::Some(_) => std::mem::discriminant(&Self::None),
            Self::Default => std::mem::discriminant(&Self::Wildcard),
            _ => std::mem::discriminant(self),
        }
    }
    pub(crate) fn bindings(&self, names: &mut HashSet<&'a str>) {
        match self {
            Self::Binding(t) => {
                names.insert(t.value);
            }
            Self::Some(p) => p.bindings(names),
            Self::Record(_, fields) => {
                for (_, p) in fields {
                    p.bindings(names);
                }
            }
            Self::Or(items) => {
                for p in items {
                    p.bindings(names);
                }
            }
            _ => (),
        }
    }
}
