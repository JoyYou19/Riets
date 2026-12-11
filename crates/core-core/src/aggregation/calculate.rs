

use ahash::{HashMap, HashMapExt};
use core_protocol::{
    command_response_definitions::{Measure, MeasureValue},
    errors::CorelamoError,
};
use indexmap::IndexMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Comparison {
    Greater,
    GreaterOrEqual,
    Less,
    LessOrEqual,
    Equal,
    NotEqual,
}

/// One step of a compiled formula, in postfix order.
#[derive(Clone, Copy, Debug)]
pub(crate) enum CalcStep {
    /// push a measure's value, or an earlier calc's
    Slot(usize),
    Number(f64),
    Negate,
    Add,
    Subtract,
    Multiply,
    /// `/` and `divide(a, b)`: null when b is 0
    Divide,
    /// 1 when true, 0 when false
    Compare(Comparison),
    Abs,
    /// round(x) or round(x, digits)
    Round { with_digits: bool },
    Min,
    Max,
    /// the first non-null of the last `n` values
    Coalesce(usize),
    /// if(condition, then, otherwise): the condition is true when it isn't 0
    If,
}

pub(crate) struct PlannedCalc {
    pub(crate) name: String,
    pub(crate) steps: Vec<CalcStep>,
}

// ── tokens ──

#[derive(Clone, Copy, Debug)]
enum Token<'text> {
    Number(f64),
    Name(&'text str),
    Plus,
    Minus,
    Star,
    Slash,
    Open,
    Close,
    Comma,
    Compare(Comparison),
}

fn tokenize(text: &str) -> Result<Vec<Token<'_>>, String> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut position = 0;
    while position < bytes.len() {
        let byte = bytes[position];
        let start = position;
        position += 1;
        let token = match byte {
            b' ' | b'\t' | b'\n' | b'\r' => continue,
            b'+' => Token::Plus,
            b'-' => Token::Minus,
            b'*' => Token::Star,
            b'/' => Token::Slash,
            b'(' => Token::Open,
            b')' => Token::Close,
            b',' => Token::Comma,
            b'>' | b'<' | b'=' | b'!' => {
                let followed_by_equals = bytes.get(position) == Some(&b'=');
                if followed_by_equals {
                    position += 1;
                }
                Token::Compare(match (byte, followed_by_equals) {
                    (b'>', false) => Comparison::Greater,
                    (b'>', true) => Comparison::GreaterOrEqual,
                    (b'<', false) => Comparison::Less,
                    (b'<', true) => Comparison::LessOrEqual,
                    (b'=', true) => Comparison::Equal,
                    (b'!', true) => Comparison::NotEqual,
                    _ => {
                        return Err(format!(
                            "'{}' at position {start}: use ==, !=, <, <=, > or >=",
                            byte as char
                        ));
                    }
                })
            }
            b'0'..=b'9' | b'.' => {
                while bytes
                    .get(position)
                    .is_some_and(|next| next.is_ascii_digit() || *next == b'.')
                {
                    position += 1;
                }
                let number_text = &text[start..position];
                Token::Number(
                    number_text
                        .parse()
                        .map_err(|_not_a_number| format!("'{number_text}' is not a number"))?,
                )
            }
            byte if byte.is_ascii_alphabetic() || byte == b'_' => {
                while bytes
                    .get(position)
                    .is_some_and(|next| next.is_ascii_alphanumeric() || *next == b'_')
                {
                    position += 1;
                }
                Token::Name(&text[start..position])
            }
            _ => {
                let character = text[start..].chars().next().unwrap_or('?');
                return Err(format!("unexpected '{character}' at position {start}"));
            }
        };
        tokens.push(token);
    }
    Ok(tokens)
}

// ── parsing ──

enum Expression {
    Number(f64),
    Name(String),
    Negate(Box<Expression>),
    /// the operator's step, then its left and right side
    Binary(CalcStep, Box<Expression>, Box<Expression>),
    Call(Function, Vec<Expression>),
}

#[derive(Clone, Copy)]
enum Function {
    Divide,
    Abs,
    Round,
    Min,
    Max,
    Coalesce,
    If,
}

const UNARY_MINUS_POWER: u8 = 4;

/// How strongly an operator binds, and its step. None: not an operator.
fn infix_operator(token: Token<'_>) -> Option<(u8, CalcStep)> {
    match token {
        Token::Compare(comparison) => Some((1, CalcStep::Compare(comparison))),
        Token::Plus => Some((2, CalcStep::Add)),
        Token::Minus => Some((2, CalcStep::Subtract)),
        Token::Star => Some((3, CalcStep::Multiply)),
        Token::Slash => Some((3, CalcStep::Divide)),
        _ => None,
    }
}

struct Parser<'text> {
    tokens: Vec<Token<'text>>,
    position: usize,
}

impl<'text> Parser<'text> {
    fn peek(&self) -> Option<Token<'text>> {
        self.tokens.get(self.position).copied()
    }

    fn next(&mut self) -> Option<Token<'text>> {
        let token = self.peek();
        self.position += 1;
        token
    }

    /// An operand, then every operator that binds more strongly than `minimum_power`.
    fn expression(&mut self, minimum_power: u8) -> Result<Expression, String> {
        let mut left = self.operand()?;
        while let Some((power, step)) = self.peek().and_then(infix_operator) {
            if power <= minimum_power {
                break;
            }
            self.position += 1;
            let right = self.expression(power)?;
            left = Expression::Binary(step, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn operand(&mut self) -> Result<Expression, String> {
        match self.next() {
            Some(Token::Number(number)) => Ok(Expression::Number(number)),
            Some(Token::Minus) => Ok(Expression::Negate(Box::new(
                self.expression(UNARY_MINUS_POWER)?,
            ))),
            Some(Token::Open) => {
                let inner = self.expression(0)?;
                match self.next() {
                    Some(Token::Close) => Ok(inner),
                    _ => Err("a ')' is missing".to_owned()),
                }
            }
            Some(Token::Name(name)) if matches!(self.peek(), Some(Token::Open)) => {
                self.position += 1;
                self.call(name)
            }
            Some(Token::Name(name)) => Ok(Expression::Name(name.to_owned())),
            Some(other) => Err(format!("unexpected {other:?}")),
            None => Err("the formula ends too early".to_owned()),
        }
    }

    /// A function call; the name and '(' are already read.
    fn call(&mut self, name: &str) -> Result<Expression, String> {
        let function = match name {
            "divide" => Function::Divide,
            "abs" => Function::Abs,
            "round" => Function::Round,
            "min" => Function::Min,
            "max" => Function::Max,
            "coalesce" => Function::Coalesce,
            "if" => Function::If,
            _ => {
                return Err(format!(
                    "unknown function '{name}'; use divide, abs, round, min, max, coalesce or if"
                ));
            }
        };
        let mut arguments = Vec::new();
        if matches!(self.peek(), Some(Token::Close)) {
            self.position += 1;
        } else {
            loop {
                arguments.push(self.expression(0)?);
                match self.next() {
                    Some(Token::Comma) => {}
                    Some(Token::Close) => break,
                    _ => return Err(format!("{name}(…): expected ',' or ')'")),
                }
            }
        }
        let argument_count_fits = match function {
            Function::Divide | Function::Min | Function::Max => arguments.len() == 2,
            Function::Abs => arguments.len() == 1,
            Function::Round => matches!(arguments.len(), 1 | 2),
            Function::Coalesce => !arguments.is_empty(),
            Function::If => arguments.len() == 3,
        };
        if !argument_count_fits {
            return Err(format!("{name}() can't take {} arguments", arguments.len()));
        }
        Ok(Expression::Call(function, arguments))
    }
}

fn parse(formula: &str) -> Result<Expression, String> {
    let mut parser = Parser {
        tokens: tokenize(formula)?,
        position: 0,
    };
    let expression = parser.expression(0)?;
    if let Some(extra) = parser.peek() {
        return Err(format!("unexpected {extra:?} after the end of the formula"));
    }
    Ok(expression)
}

fn collect_names<'expression>(expression: &'expression Expression, names: &mut Vec<&'expression str>) {
    match expression {
        Expression::Number(_) => {}
        Expression::Name(name) => names.push(name),
        Expression::Negate(inner) => collect_names(inner, names),
        Expression::Binary(_, left, right) => {
            collect_names(left, names);
            collect_names(right, names);
        }
        Expression::Call(_, arguments) => {
            for argument in arguments {
                collect_names(argument, names);
            }
        }
    }
}

// ── compiling ──

fn compile(expression: &Expression, slot_of_name: &HashMap<&str, usize>, steps: &mut Vec<CalcStep>) {
    match expression {
        Expression::Number(number) => steps.push(CalcStep::Number(*number)),
        // every name was checked to exist before compiling
        Expression::Name(name) => steps.push(CalcStep::Slot(slot_of_name[name.as_str()])),
        Expression::Negate(inner) => {
            compile(inner, slot_of_name, steps);
            steps.push(CalcStep::Negate);
        }
        Expression::Binary(step, left, right) => {
            compile(left, slot_of_name, steps);
            compile(right, slot_of_name, steps);
            steps.push(*step);
        }
        Expression::Call(function, arguments) => {
            for argument in arguments {
                compile(argument, slot_of_name, steps);
            }
            steps.push(match function {
                Function::Divide => CalcStep::Divide,
                Function::Abs => CalcStep::Abs,
                Function::Round => CalcStep::Round { with_digits: arguments.len() == 2 },
                Function::Min => CalcStep::Min,
                Function::Max => CalcStep::Max,
                Function::Coalesce => CalcStep::Coalesce(arguments.len()),
                Function::If => CalcStep::If,
            });
        }
    }
}

/// Puts `name` after every calc it uses. Err on a cycle.
fn visit<'name>(
    name: &'name str,
    parsed: &IndexMap<&'name str, Expression>,
    finished: &mut HashMap<&'name str, bool>,
    order: &mut Vec<&'name str>,
) -> Result<(), String> {
    match finished.get(name) {
        Some(true) => return Ok(()),
        Some(false) => return Err(format!("calc '{name}' uses itself, through other calcs")),
        None => {}
    }
    finished.insert(name, false);
    let mut used_names = Vec::new();
    collect_names(&parsed[name], &mut used_names);
    for used_name in used_names {
        if let Some((&used_calc, _)) = parsed.get_key_value(used_name) {
            visit(used_calc, parsed, finished, order)?;
        }
    }
    finished.insert(name, true);
    order.push(name);
    Ok(())
}

/// Every calc of the request, parsed, checked and compiled, in the order they must be evaluated.
pub(crate) fn compile_calcs(
    calc: &IndexMap<String, String>,
    measures: &IndexMap<String, Measure>,
) -> Result<Vec<PlannedCalc>, CorelamoError> {
    let bad = |message: String| CorelamoError::InvalidData(message);
    let mut parsed: IndexMap<&str, Expression> = IndexMap::with_capacity(calc.len());
    for (name, formula) in calc {
        if measures.contains_key(name) {
            return Err(bad(format!("calc '{name}': a measure already has that name")));
        }
        let expression = parse(formula).map_err(|reason| bad(format!("calc '{name}': {reason}")))?;
        let mut used_names = Vec::new();
        collect_names(&expression, &mut used_names);
        if let Some(unknown) = used_names
            .iter()
            .find(|used| !measures.contains_key(**used) && !calc.contains_key(**used))
        {
            return Err(bad(format!(
                "calc '{name}': there is no measure or calc named '{unknown}'"
            )));
        }
        parsed.insert(name.as_str(), expression);
    }

    let mut order: Vec<&str> = Vec::with_capacity(parsed.len());
    let mut finished: HashMap<&str, bool> = HashMap::new();
    for &name in parsed.keys() {
        visit(name, &parsed, &mut finished, &mut order).map_err(bad)?;
    }

    // a calc's slot: after every measure, in evaluation order
    let mut slot_of_name: HashMap<&str, usize> = measures
        .keys()
        .enumerate()
        .map(|(position, name)| (name.as_str(), position))
        .collect();
    let mut planned_calcs = Vec::with_capacity(order.len());
    for name in order {
        let mut steps = Vec::new();
        compile(&parsed[name], &slot_of_name, &mut steps);
        slot_of_name.insert(name, measures.len() + planned_calcs.len());
        planned_calcs.push(PlannedCalc { name: name.to_owned(), steps });
    }
    Ok(planned_calcs)
}

// ── evaluating ──

const fn number_of(value: MeasureValue) -> Option<f64> {
    match value {
        MeasureValue::Count(count) => Some(count as f64),
        MeasureValue::Number(number) => Some(number),
        MeasureValue::Empty => None,
    }
}

fn evaluate(steps: &[CalcStep], slots: &[Option<f64>], stack: &mut Vec<Option<f64>>) -> Option<f64> {
    stack.clear();
    for step in steps {
        let value = match *step {
            CalcStep::Slot(position) => slots[position],
            CalcStep::Number(number) => Some(number),
            CalcStep::Negate => stack.pop().flatten().map(|number| -number),
            CalcStep::Abs => stack.pop().flatten().map(f64::abs),
            CalcStep::Round { with_digits } => {
                let digits = if with_digits { stack.pop().flatten() } else { Some(0.0) };
                let number = stack.pop().flatten();
                number.zip(digits).map(|(number, digits)| {
                    let scale = 10f64.powi(digits as i32);
                    (number * scale).round() / scale
                })
            }
            CalcStep::Coalesce(count) => {
                let start = stack.len() - count;
                let first_value = stack[start..].iter().copied().flatten().next();
                stack.truncate(start);
                first_value
            }
            CalcStep::If => {
                let otherwise = stack.pop().flatten();
                let then = stack.pop().flatten();
                let condition = stack.pop().flatten();
                condition.and_then(|condition| if condition != 0.0 { then } else { otherwise })
            }
            binary_step => {
                let right = stack.pop().flatten();
                let left = stack.pop().flatten();
                left.zip(right).and_then(|(left, right)| match binary_step {
                    CalcStep::Add => Some(left + right),
                    CalcStep::Subtract => Some(left - right),
                    CalcStep::Multiply => Some(left * right),
                    CalcStep::Divide => (right != 0.0).then(|| left / right),
                    CalcStep::Min => Some(left.min(right)),
                    CalcStep::Max => Some(left.max(right)),
                    CalcStep::Compare(comparison) => Some(f64::from(u8::from(match comparison {
                        Comparison::Greater => left > right,
                        Comparison::GreaterOrEqual => left >= right,
                        Comparison::Less => left < right,
                        Comparison::LessOrEqual => left <= right,
                        Comparison::Equal => left == right,
                        Comparison::NotEqual => left != right,
                    }))),
                    _ => None,
                })
            }
        };
        stack.push(value);
    }
    stack.pop().flatten()
}

/// Adds each calc's value after the measures' values in `values`, in plan order.
/// `slots` and `stack` are reused for every group, so nothing is allocated per group.
pub(crate) fn add_calcs(
    calcs: &[PlannedCalc],
    values: &mut Vec<MeasureValue>,
    slots: &mut Vec<Option<f64>>,
    stack: &mut Vec<Option<f64>>,
) {
    if calcs.is_empty() {
        return;
    }
    slots.clear();
    slots.extend(values.iter().map(|value| number_of(*value)));
    for planned_calc in calcs {
        // inf and NaN (e.g. an overflow) come back as null, like everywhere else
        let result = evaluate(&planned_calc.steps, slots, stack).filter(|number| number.is_finite());
        slots.push(result);
        values.push(result.map_or(MeasureValue::Empty, MeasureValue::Number));
    }
}