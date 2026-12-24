use super::{Query, resolve};

// Bound input before recursion or expansion. One call parses one chip.
const MAX_BYTES: usize = 512;
const MAX_TERMS: usize = 16;
const MAX_DEPTH: usize = 8;

/// Positions in the input are byte offsets. Avoid copying submitted text
/// into errors that might appear in diagnostics.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ParseError {
    #[error("expected an Explore filter at byte {0}")]
    ExpectedFilter(usize),
    #[error("unknown Explore filter at byte {0}")]
    UnknownFilter(usize),
    #[error("expected ')' at byte {0}")]
    MissingClose(usize),
    #[error("unexpected input at byte {0}")]
    Unexpected(usize),
    #[error(
        "Explore query exceeds {MAX_BYTES} bytes, {MAX_TERMS} terms or {MAX_DEPTH} nested groups"
    )]
    Limit,
}

/// Parse one complete expression. AND binds more tightly than OR.
/// A valid prefix of an unfinished query might omit a constraint.
///
/// # Errors
/// Returns [ParseError] for invalid syntax, unknown names or excessive size.
/// Never drops an invalid part of a query.
pub fn parse(text: &str) -> Result<Query, ParseError> {
    if text.len() > MAX_BYTES {
        return Err(ParseError::Limit);
    }
    let mut parser = Parser {
        text,
        pos: 0,
        terms: 0,
    };
    let query = parser.or(0)?;
    if parser.pos != text.len() {
        return Err(ParseError::Unexpected(parser.pos));
    }
    Ok(query)
}

struct Parser<'a> {
    text: &'a str,
    pos: usize,
    terms: usize,
}

impl Parser<'_> {
    fn eat(&mut self, c: char) -> bool {
        let rest = self.text[self.pos..].trim_start_matches([' ', '\t']);
        self.pos = self.text.len() - rest.len();
        if rest.starts_with(c) {
            self.pos += c.len_utf8();
            true
        } else {
            false
        }
    }

    fn or(&mut self, depth: usize) -> Result<Query, ParseError> {
        let mut values = vec![self.and(depth)?];
        while self.eat('|') {
            values.push(self.and(depth)?);
        }
        Ok(if values.len() == 1 {
            values.remove(0)
        } else {
            Query::Any(values)
        })
    }

    fn and(&mut self, depth: usize) -> Result<Query, ParseError> {
        let mut values = vec![self.atom(depth)?];
        while self.eat('&') {
            values.push(self.atom(depth)?);
        }
        Ok(if values.len() == 1 {
            values.remove(0)
        } else {
            Query::All(values)
        })
    }

    fn atom(&mut self, depth: usize) -> Result<Query, ParseError> {
        if self.eat('(') {
            if depth == MAX_DEPTH {
                return Err(ParseError::Limit);
            }
            let group = self.or(depth + 1)?;
            if !self.eat(')') {
                return Err(ParseError::MissingClose(self.pos));
            }
            return Ok(group);
        }

        let start = self.pos;
        while let Some(b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b' ' | b'\t') =
            self.text.as_bytes().get(self.pos)
        {
            self.pos += 1;
        }
        if start == self.pos {
            return Err(ParseError::ExpectedFilter(start));
        }
        self.terms += 1;
        if self.terms > MAX_TERMS {
            return Err(ParseError::Limit);
        }
        let filter =
            resolve(&self.text[start..self.pos]).ok_or(ParseError::UnknownFilter(start))?;
        Ok(Query::Term(filter))
    }
}
