use crate::Diagnostic;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Kind {
    Keyword,
    Identifier,
    Number,
    Operator,
    Delimiter,
    NewLine,
    EOF,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Token<'a> {
    #[serde(skip)]
    pub(crate) source_index: Option<usize>,
    pub token_type: Kind,
    pub value: &'a str,
    /// Half-open offsets in the UTF-8 source.
    pub start: usize,
    pub end: usize,
    /// One-based surface coordinates, and the zero-based LSP character offset.
    pub line: usize,
    pub column: usize,
    pub utf16_column: usize,
}

impl Token<'_> {
    pub(crate) fn error(&self, code: &'static str, message: impl Into<String>) -> Diagnostic {
        Diagnostic {
            source_index: self.source_index,
            ..Diagnostic::new(code, message, self.line, self.column)
        }
    }
}

fn word_kind(word: &str) -> Kind {
    match word {
        "action" | "as" | "attribute" | "bool" | "calculation" | "concept" | "component"
        | "constraint" | "const" | "elif" | "else" | "enum" | "event" | "false" | "fn" | "for"
        | "goal" | "if" | "in" | "import" | "let" | "loop" | "map" | "match" | "model"
        | "module" | "object" | "none" | "optional" | "pub" | "reach" | "reason_object"
        | "from" | "resources" | "mode" | "strict" | "preserve" | "require" | "requires"
        | "result" | "return" | "set" | "some" | "struct" | "system" | "transition" | "true"
        | "world" | "while" | "break" | "continue" => Kind::Keyword,
        _ if word.chars().all(char::is_numeric) => Kind::Number,
        _ => Kind::Identifier,
    }
}

pub fn tokenize(source: &str) -> Result<Vec<Token<'_>>, Diagnostic> {
    let mut tokens = Vec::new();
    let mut chars = source.char_indices().peekable();
    let (mut line, mut column, mut utf16_column) = (1, 1, 0);
    while let Some((start, c)) = chars.next() {
        let rest = &source[start..];
        let kind = match c {
            ' ' | '\t' | '\r' => None,
            '\n' => Some(Kind::NewLine),
            '/' if rest.starts_with("//") => {
                while chars.next_if(|&(_, ch)| ch != '\n').is_some() {}
                None
            }
            '"' | '\'' => {
                loop {
                    match chars.next() {
                        Some((_, ch)) if ch == c => break,
                        Some((_, '\\')) => {
                            chars.next();
                        }
                        None | Some((_, '\n')) => {
                            return Err(Diagnostic::new(
                                "LEX-0002",
                                format!("unterminated string at {line}:{column}"),
                                line,
                                column,
                            ))
                        }
                        _ => (),
                    }
                }
                // The existing surface lexer preserves quotes and tags strings as identifiers.
                Some(Kind::Identifier)
            }
            _ if matches!(
                rest.get(..2),
                Some("->" | "=>" | "::" | ">=" | "<=" | "==" | "!=" | "&&" | "||")
            ) =>
            {
                chars.next();
                Some(Kind::Operator)
            }
            _ if "{}()[]:,.;\\".contains(c) => Some(Kind::Delimiter),
            _ if "=+-*/%><!|".contains(c) => Some(Kind::Operator),
            _ if c.is_alphanumeric() || c == '_' => {
                while chars
                    .next_if(|&(_, ch)| ch.is_alphanumeric() || ch == '_')
                    .is_some()
                {}
                Some(word_kind(
                    &source[start..chars.peek().map_or(source.len(), |p| p.0)],
                ))
            }
            _ => {
                return Err(Diagnostic::new(
                    "LEX-0001",
                    format!("unsupported character {c:?} at {line}:{column}"),
                    line,
                    column,
                ))
            }
        };
        let end = chars.peek().map_or(source.len(), |p| p.0);
        let value = &source[start..end];
        if let Some(token_type) = kind {
            tokens.push(Token {
                source_index: None,
                token_type,
                value,
                start,
                end,
                line,
                column,
                utf16_column,
            });
        }
        if c == '\n' {
            line += 1;
            column = 1;
            utf16_column = 0;
        } else {
            column += value.chars().count();
            utf16_column += value.encode_utf16().count();
        }
    }
    tokens.push(Token {
        source_index: None,
        token_type: Kind::EOF,
        value: "",
        start: source.len(),
        end: source.len(),
        line,
        column,
        utf16_column,
    });
    Ok(tokens)
}
