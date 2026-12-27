//! Reads a query from left to right without ever going back, so that the time follows its length.

use super::{Comparison, JsonPath, Operand, Query, Segment, Selector, Test};
use serde_json::{Number, Value};

/// Filters, parentheses and functions inside one another.
const MAX_NESTING: usize = 32;
/// Integers that every JSON reader keeps exact (RFC 9535 §2.1).
const MAX_INTEGER: u64 = (1 << 53) - 1;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Invalid;

type Parsed<T> = Result<T, Invalid>;

impl JsonPath {
    pub(crate) fn parse(text: &str) -> Parsed<Self> {
        let mut parser = Parser { rest: text, nesting: 0 };
        let query = parser.query()?;
        if query.from_current || !parser.rest.is_empty() {
            return Err(Invalid);
        }
        Ok(Self(query))
    }
}

struct Parser<'t> {
    rest: &'t str,
    nesting: usize,
}

/// Part of a test, before what follows tells how it is used.
enum Term {
    Query(Query),
    Value(Operand),
    Test(Test),
}

impl Term {
    fn value(self) -> Parsed<Operand> {
        match self {
            Self::Value(operand) => Ok(operand),
            Self::Query(query) if query.is_singular() => Ok(Operand::Node(query)),
            _ => Err(Invalid),
        }
    }

    fn query(self) -> Parsed<Query> {
        match self {
            Self::Query(query) => Ok(query),
            _ => Err(Invalid),
        }
    }
}

impl Query {
    fn is_singular(&self) -> bool {
        self.segments.iter().all(|segment| {
            !segment.descendant && matches!(segment.selectors[..], [Selector::Name(_) | Selector::Index(_)])
        })
    }
}

impl<'t> Parser<'t> {
    fn take(&mut self, token: &str) -> bool {
        match self.rest.strip_prefix(token) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    fn expect(&mut self, token: &str) -> Parsed<()> {
        self.take(token).then_some(()).ok_or(Invalid)
    }

    fn take_while(&mut self, accepted: impl Fn(char) -> bool) -> &'t str {
        let end = self.rest.find(|c| !accepted(c)).unwrap_or(self.rest.len());
        let (taken, rest) = self.rest.split_at(end);
        self.rest = rest;
        taken
    }

    fn character(&mut self) -> Parsed<char> {
        let mut characters = self.rest.chars();
        let character = characters.next().ok_or(Invalid)?;
        self.rest = characters.as_str();
        Ok(character)
    }

    fn spaces(&mut self) {
        self.take_while(|c| matches!(c, ' ' | '\t' | '\n' | '\r'));
    }

    fn nested<T>(&mut self, read: impl FnOnce(&mut Self) -> Parsed<T>) -> Parsed<T> {
        if self.nesting == MAX_NESTING {
            return Err(Invalid);
        }
        self.nesting += 1;
        let value = read(self)?;
        self.nesting -= 1;
        Ok(value)
    }

    fn query(&mut self) -> Parsed<Query> {
        let from_current = self.take("@");
        if !from_current {
            self.expect("$")?;
        }
        let mut segments = Vec::new();
        loop {
            let end = self.rest;
            self.spaces();
            let descendant = self.take("..");
            let selectors = if self.rest.starts_with('[') {
                self.brackets()?
            } else if descendant || self.take(".") {
                vec![self.member()?]
            } else {
                self.rest = end;
                return Ok(Query { from_current, segments });
            };
            segments.push(Segment { descendant, selectors });
        }
    }

    fn member(&mut self) -> Parsed<Selector> {
        if self.take("*") {
            return Ok(Selector::Wildcard);
        }
        let starts = |c: char| c.is_ascii_alphabetic() || c == '_' || !c.is_ascii();
        if !self.rest.starts_with(starts) {
            return Err(Invalid);
        }
        let name = self.take_while(|c| starts(c) || c.is_ascii_digit());
        Ok(Selector::Name(name.to_owned()))
    }

    fn brackets(&mut self) -> Parsed<Vec<Selector>> {
        self.expect("[")?;
        let mut selectors = Vec::new();
        loop {
            self.spaces();
            selectors.push(self.selector()?);
            self.spaces();
            if !self.take(",") {
                self.expect("]")?;
                return Ok(selectors);
            }
        }
    }

    fn selector(&mut self) -> Parsed<Selector> {
        if self.take("*") {
            return Ok(Selector::Wildcard);
        }
        if self.take("?") {
            self.spaces();
            return Ok(Selector::Filter(self.nested(Self::any)?));
        }
        if self.rest.starts_with(['\'', '"']) {
            return Ok(Selector::Name(self.text()?));
        }
        let start = self.integer()?;
        self.spaces();
        if !self.take(":") {
            return start.map(Selector::Index).ok_or(Invalid);
        }
        self.spaces();
        let end = self.integer()?;
        self.spaces();
        let mut step = None;
        if self.take(":") {
            self.spaces();
            step = self.integer()?;
        }
        Ok(Selector::Slice {
            start,
            end,
            step: step.unwrap_or(1),
        })
    }

    fn any(&mut self) -> Parsed<Test> {
        self.list("||", Self::all, Test::Any)
    }

    fn all(&mut self) -> Parsed<Test> {
        self.list("&&", Self::test, Test::All)
    }

    fn list(
        &mut self,
        separator: &str,
        read: impl Fn(&mut Self) -> Parsed<Test>,
        group: impl Fn(Vec<Test>) -> Test,
    ) -> Parsed<Test> {
        let first = read(self)?;
        self.spaces();
        if !self.rest.starts_with(separator) {
            return Ok(first);
        }
        let mut tests = vec![first];
        while self.take(separator) {
            self.spaces();
            tests.push(read(self)?);
            self.spaces();
        }
        Ok(group(tests))
    }

    fn test(&mut self) -> Parsed<Test> {
        let negated = self.take("!");
        self.spaces();
        let test = if self.take("(") {
            self.spaces();
            let test = self.nested(Self::any)?;
            self.expect(")")?;
            test
        } else {
            let term = self.term()?;
            self.spaces();
            // A comparison is only negated between parentheses.
            let comparison = if negated { None } else { self.comparison() };
            match (comparison, term) {
                (Some(comparison), term) => {
                    self.spaces();
                    Test::Compare(term.value()?, comparison, self.term()?.value()?)
                }
                (None, Term::Query(query)) => Test::Exists(query),
                (None, Term::Test(test)) => test,
                (None, Term::Value(_)) => return Err(Invalid),
            }
        };
        Ok(if negated { Test::Not(Box::new(test)) } else { test })
    }

    fn comparison(&mut self) -> Option<Comparison> {
        [
            ("==", Comparison::Equal),
            ("!=", Comparison::NotEqual),
            ("<=", Comparison::LessOrEqual),
            (">=", Comparison::GreaterOrEqual),
            ("<", Comparison::Less),
            (">", Comparison::Greater),
        ]
        .into_iter()
        .find_map(|(token, comparison)| self.take(token).then_some(comparison))
    }

    fn term(&mut self) -> Parsed<Term> {
        let literal = match self.rest.chars().next().ok_or(Invalid)? {
            '$' | '@' => return Ok(Term::Query(self.query()?)),
            '\'' | '"' => Value::String(self.text()?),
            '-' | '0'..='9' => self.number()?,
            _ => match self.take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                "null" => Value::Null,
                name => return self.nested(|parser| parser.function(name)),
            },
        };
        Ok(Term::Value(Operand::Literal(literal)))
    }

    fn function(&mut self, name: &str) -> Parsed<Term> {
        self.expect("(")?;
        let first = self.argument()?;
        let term = match name {
            "length" => Term::Value(Operand::Length(Box::new(first.value()?))),
            "count" => Term::Value(Operand::Count(first.query()?)),
            "value" => Term::Value(Operand::Node(first.query()?)),
            "match" | "search" => {
                self.expect(",")?;
                Term::Test(Test::Pattern {
                    whole: name == "match",
                    text: first.value()?,
                    pattern: self.argument()?.value()?,
                })
            }
            _ => return Err(Invalid),
        };
        self.expect(")")?;
        Ok(term)
    }

    fn argument(&mut self) -> Parsed<Term> {
        self.spaces();
        let term = self.term()?;
        self.spaces();
        Ok(term)
    }

    fn integer(&mut self) -> Parsed<Option<i64>> {
        if !self.rest.starts_with(|c: char| c == '-' || c.is_ascii_digit()) {
            return Ok(None);
        }
        let text = self.integer_text()?;
        let integer: i64 = text.parse().map_err(|_| Invalid)?;
        if text == "-0" || integer.unsigned_abs() > MAX_INTEGER {
            return Err(Invalid);
        }
        Ok(Some(integer))
    }

    fn integer_text(&mut self) -> Parsed<&'t str> {
        let start = self.rest;
        self.take("-");
        if self.digits()?.len() > 1 && start.trim_start_matches('-').starts_with('0') {
            return Err(Invalid);
        }
        Ok(&start[..start.len() - self.rest.len()])
    }

    fn digits(&mut self) -> Parsed<&'t str> {
        let digits = self.take_while(|c| c.is_ascii_digit());
        if digits.is_empty() {
            return Err(Invalid);
        }
        Ok(digits)
    }

    fn number(&mut self) -> Parsed<Value> {
        let start = self.rest;
        self.integer_text()?;
        if self.take(".") {
            self.digits()?;
        }
        if self.take("e") || self.take("E") {
            let _signed = self.take("-") || self.take("+");
            self.digits()?;
        }
        let text = &start[..start.len() - self.rest.len()];
        text.parse::<Number>().map(Value::Number).map_err(|_| Invalid)
    }

    fn text(&mut self) -> Parsed<String> {
        let quote = self.character()?;
        let mut text = String::new();
        loop {
            text.push_str(self.take_while(|c| c >= ' ' && c != '\\' && c != quote));
            match self.character()? {
                '\\' => text.push(self.escaped(quote)?),
                c if c == quote => return Ok(text),
                _ => return Err(Invalid),
            }
        }
    }

    fn escaped(&mut self, quote: char) -> Parsed<char> {
        Ok(match self.character()? {
            'b' => '\u{8}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            c @ ('/' | '\\') => c,
            c if c == quote => c,
            'u' => {
                let mut units = vec![self.unit()?];
                if (0xD800..0xDC00).contains(&units[0]) {
                    self.expect("\\u")?;
                    units.push(self.unit()?);
                }
                match char::decode_utf16(units).next() {
                    Some(Ok(c)) => c,
                    _ => return Err(Invalid),
                }
            }
            _ => return Err(Invalid),
        })
    }

    fn unit(&mut self) -> Parsed<u16> {
        let (digits, rest) = self.rest.split_at_checked(4).ok_or(Invalid)?;
        if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(Invalid);
        }
        self.rest = rest;
        u16::from_str_radix(digits, 16).map_err(|_| Invalid)
    }
}
