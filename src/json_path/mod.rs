//! JSONPath queries (RFC 9535), read in one pass and evaluated within a fixed number of steps.
//!
//! The nodes are visited one after the other and never collected, so that a query needs no memory
//! of its own. Every node, comparison and character read counts as a step.

mod parser;
mod pattern;
#[cfg(test)]
mod tests;

use pattern::Pattern;
use serde_json::{Number, Value};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashMap;

/// Enough for a filter on every node of a large response, in a fraction of a second.
pub(crate) const MAX_STEPS: usize = 2_000_000;
/// In bytes. Reading a regular expression takes far more memory than its text.
const MAX_PATTERN: usize = 4 * 1024;

/// The query needs more steps than it is given.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TooCostly;

type Outcome<T> = Result<T, TooCostly>;

#[derive(Debug)]
pub(crate) struct JsonPath(Query);

#[derive(Debug)]
struct Query {
    from_current: bool,
    segments: Vec<Segment>,
}

#[derive(Debug)]
struct Segment {
    descendant: bool,
    selectors: Vec<Selector>,
}

#[derive(Debug)]
enum Selector {
    Name(String),
    Wildcard,
    Index(i64),
    Slice {
        start: Option<i64>,
        end: Option<i64>,
        step: i64,
    },
    Filter(Test),
}

#[derive(Debug)]
enum Test {
    Any(Vec<Test>),
    All(Vec<Test>),
    Not(Box<Test>),
    Exists(Query),
    Compare(Operand, Comparison, Operand),
    /// The `match` function, for the whole text, or `search`.
    Pattern {
        whole: bool,
        text: Operand,
        pattern: Operand,
    },
}

#[derive(Debug)]
enum Operand {
    Literal(Value),
    /// The value of the only node of a query. No value when it selects none, or several.
    Node(Query),
    Length(Box<Operand>),
    Count(Query),
}

#[derive(Clone, Copy, Debug)]
enum Comparison {
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

/// Called with each selected node. `true` ends the query there.
type Visit<'v, 'a> = &'v mut dyn FnMut(&mut Run<'a>, &'a Value) -> Outcome<bool>;

impl JsonPath {
    /// Whether one of the nodes selected in `document` passes `test`.
    pub(crate) fn any<'a>(
        &'a self,
        document: &'a Value,
        steps: usize,
        test: impl Fn(&mut Run<'a>, &'a Value) -> Outcome<bool>,
    ) -> Outcome<bool> {
        let mut run = Run {
            root: document,
            steps,
            patterns: HashMap::new(),
        };
        run.select(&self.0, document, &mut |run, node| test(run, node))
    }
}

/// One evaluation, with the steps it has left.
pub(crate) struct Run<'a> {
    root: &'a Value,
    steps: usize,
    /// Those already read, `None` when they are not valid.
    patterns: HashMap<String, Option<Pattern>>,
}

impl<'a> Run<'a> {
    fn spend(&mut self, steps: usize) -> Outcome<()> {
        self.steps = self.steps.checked_sub(steps).ok_or(TooCostly)?;
        Ok(())
    }

    /// Reading text is fast, but a long one must not count as much as a short one.
    pub(crate) fn read(&mut self, bytes: usize) -> Outcome<()> {
        self.spend(1 + bytes / 64)
    }

    fn select(&mut self, query: &'a Query, current: &'a Value, visit: Visit<'_, 'a>) -> Outcome<bool> {
        let start = if query.from_current { current } else { self.root };
        self.walk(&query.segments, start, visit)
    }

    fn walk(&mut self, segments: &'a [Segment], node: &'a Value, visit: Visit<'_, 'a>) -> Outcome<bool> {
        let Some((segment, rest)) = segments.split_first() else {
            return visit(self, node);
        };
        for selector in &segment.selectors {
            self.spend(1)?;
            if self.apply(selector, node, rest, visit)? {
                return Ok(true);
            }
        }
        if segment.descendant {
            for child in children(node) {
                self.spend(1)?;
                if self.walk(segments, child, visit)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn apply(
        &mut self,
        selector: &'a Selector,
        node: &'a Value,
        rest: &'a [Segment],
        visit: Visit<'_, 'a>,
    ) -> Outcome<bool> {
        match selector {
            Selector::Name(name) => match node.as_object().and_then(|fields| fields.get(name)) {
                Some(child) => self.walk(rest, child, visit),
                None => Ok(false),
            },
            Selector::Index(index) => match node
                .as_array()
                .and_then(|items| items.get(position(*index, items.len())?))
            {
                Some(child) => self.walk(rest, child, visit),
                None => Ok(false),
            },
            Selector::Wildcard => {
                for child in children(node) {
                    self.spend(1)?;
                    if self.walk(rest, child, visit)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Selector::Slice { start, end, step } => {
                let Some(items) = node.as_array() else {
                    return Ok(false);
                };
                for index in slice(*start, *end, *step, items.len()) {
                    self.spend(1)?;
                    if self.walk(rest, &items[index], visit)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Selector::Filter(test) => {
                for child in children(node) {
                    self.spend(1)?;
                    if self.holds(test, child)? && self.walk(rest, child, visit)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
        }
    }

    fn holds(&mut self, test: &'a Test, current: &'a Value) -> Outcome<bool> {
        self.spend(1)?;
        match test {
            Test::Any(tests) => {
                for test in tests {
                    if self.holds(test, current)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Test::All(tests) => {
                for test in tests {
                    if !self.holds(test, current)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Test::Not(test) => Ok(!self.holds(test, current)?),
            Test::Exists(query) => self.select(query, current, &mut |_, _| Ok(true)),
            Test::Compare(left, comparison, right) => {
                let left = self.value(left, current)?;
                let right = self.value(right, current)?;
                self.compare(left.as_deref(), *comparison, right.as_deref())
            }
            Test::Pattern { whole, text, pattern } => {
                let text = self.value(text, current)?;
                let pattern = self.value(pattern, current)?;
                match (text.as_deref(), pattern.as_deref()) {
                    (Some(Value::String(text)), Some(Value::String(pattern))) => self.matches(*whole, text, pattern),
                    _ => Ok(false),
                }
            }
        }
    }

    fn value(&mut self, operand: &'a Operand, current: &'a Value) -> Outcome<Option<Cow<'a, Value>>> {
        self.spend(1)?;
        Ok(match operand {
            Operand::Literal(value) => Some(Cow::Borrowed(value)),
            Operand::Node(query) => {
                let mut only = None;
                let several = self.select(query, current, &mut |_, node| Ok(only.replace(node).is_some()))?;
                only.filter(|_| !several).map(Cow::Borrowed)
            }
            Operand::Count(query) => {
                let mut count = 0_usize;
                self.select(query, current, &mut |_, _| {
                    count += 1;
                    Ok(false)
                })?;
                Some(Cow::Owned(count.into()))
            }
            Operand::Length(operand) => {
                let length = match self.value(operand, current)?.as_deref() {
                    Some(Value::String(text)) => {
                        self.read(text.len())?;
                        text.chars().count()
                    }
                    Some(Value::Array(items)) => items.len(),
                    Some(Value::Object(fields)) => fields.len(),
                    _ => return Ok(None),
                };
                Some(Cow::Owned(length.into()))
            }
        })
    }

    fn compare(&mut self, left: Option<&Value>, comparison: Comparison, right: Option<&Value>) -> Outcome<bool> {
        let (less, or_equal) = match comparison {
            Comparison::Equal => (None, true),
            Comparison::NotEqual => return Ok(!self.compare(left, Comparison::Equal, right)?),
            Comparison::Less => (Some((left, right)), false),
            Comparison::LessOrEqual => (Some((left, right)), true),
            Comparison::Greater => (Some((right, left)), false),
            Comparison::GreaterOrEqual => (Some((right, left)), true),
        };
        if let Some((Some(low), Some(high))) = less {
            if self.order(low, high)?.is_some_and(Ordering::is_lt) {
                return Ok(true);
            }
        }
        match (left, right) {
            _ if !or_equal => Ok(false),
            (Some(left), Some(right)) => self.equal(left, right),
            (left, right) => Ok(left.is_none() && right.is_none()),
        }
    }

    /// Only two numbers, or two texts, have an order.
    pub(crate) fn order(&mut self, left: &Value, right: &Value) -> Outcome<Option<Ordering>> {
        Ok(match (left, right) {
            (Value::Number(left), Value::Number(right)) => compare_numbers(left, right),
            (Value::String(left), Value::String(right)) => {
                self.read(left.len().min(right.len()))?;
                Some(left.cmp(right))
            }
            _ => None,
        })
    }

    pub(crate) fn equal(&mut self, left: &Value, right: &Value) -> Outcome<bool> {
        self.spend(1)?;
        match (left, right) {
            (Value::Number(left), Value::Number(right)) => {
                Ok(compare_numbers(left, right).is_some_and(Ordering::is_eq))
            }
            (Value::String(left), Value::String(right)) => {
                self.read(left.len().min(right.len()))?;
                Ok(left == right)
            }
            (Value::Array(left), Value::Array(right)) => {
                if left.len() != right.len() {
                    return Ok(false);
                }
                for (left, right) in left.iter().zip(right) {
                    if !self.equal(left, right)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            (Value::Object(left), Value::Object(right)) => {
                if left.len() != right.len() {
                    return Ok(false);
                }
                for (name, left) in left {
                    self.read(name.len())?;
                    match right.get(name) {
                        Some(right) if self.equal(left, right)? => {}
                        _ => return Ok(false),
                    }
                }
                Ok(true)
            }
            _ => Ok(left == right),
        }
    }

    /// A pattern that is not valid matches nothing, as the RFC asks.
    fn matches(&mut self, whole: bool, text: &str, pattern: &str) -> Outcome<bool> {
        self.read(text.len())?;
        if pattern.len() > MAX_PATTERN {
            return Err(TooCostly);
        }
        let source = if whole {
            format!("(?R)^({pattern})$")
        } else {
            format!("(?R)({pattern})")
        };
        if !self.patterns.contains_key(&source) {
            self.spend(1_000 + 20 * source.len())?;
            let pattern = Pattern::new(&source)?;
            self.spend(20 * pattern.as_ref().map_or(0, Pattern::states))?;
            self.patterns.insert(source.clone(), pattern);
        }
        match self.patterns.get_mut(&source) {
            Some(Some(pattern)) => pattern.is_match(text.as_bytes(), &mut self.steps),
            _ => Ok(false),
        }
    }
}

fn children(node: &Value) -> impl Iterator<Item = &Value> {
    let (items, fields) = match node {
        Value::Array(items) => (Some(items.iter()), None),
        Value::Object(fields) => (None, Some(fields.values())),
        _ => (None, None),
    };
    items.into_iter().flatten().chain(fields.into_iter().flatten())
}

/// A negative index counts from the end.
fn position(index: i64, length: usize) -> Option<usize> {
    if index < 0 {
        length.checked_sub(usize::try_from(index.unsigned_abs()).ok()?)
    } else {
        usize::try_from(index).ok()
    }
}

/// RFC 9535 §2.3.4.2.2. The bounds stay within the array, so that every index is in it.
fn slice(start: Option<i64>, end: Option<i64>, step: i64, length: usize) -> impl Iterator<Item = usize> {
    let length = i64::try_from(length).unwrap_or(i64::MAX);
    let from_start = |index: i64| if index < 0 { length + index } else { index };
    let (first, last) = if step < 0 {
        (
            start.map_or(length - 1, from_start).clamp(-1, length - 1),
            end.map_or(-1, |end| from_start(end).clamp(-1, length - 1)),
        )
    } else {
        (
            start.map_or(0, from_start).clamp(0, length),
            end.map_or(length, from_start).clamp(0, length),
        )
    };
    std::iter::successors(Some(first), move |index| index.checked_add(step))
        .take_while(move |index| {
            if step < 0 {
                *index > last
            } else {
                step > 0 && *index < last
            }
        })
        .filter_map(|index| usize::try_from(index).ok())
}

fn compare_numbers(left: &Number, right: &Number) -> Option<Ordering> {
    let integer = |number: &Number| {
        number
            .as_i64()
            .map(i128::from)
            .or_else(|| number.as_u64().map(i128::from))
    };
    let mixed = |integer: i128, float: f64| {
        // Keep the integer exact, even beyond the precision of f64.
        integer
            .cmp(&(float as i128))
            .then_with(|| 0.0_f64.partial_cmp(&float.fract()).unwrap_or(Ordering::Equal))
    };
    match (integer(left), integer(right)) {
        (Some(left), Some(right)) => Some(left.cmp(&right)),
        (Some(left), None) => Some(mixed(left, right.as_f64()?)),
        (None, Some(right)) => Some(mixed(right, left.as_f64()?).reverse()),
        (None, None) => left.as_f64()?.partial_cmp(&right.as_f64()?),
    }
}
