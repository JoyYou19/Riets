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
#[derive(Clone, Copy, Debug, PartialEq)]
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
    Round {
        with_digits: bool,
    },
    Min,
    Max,
    /// the first non-null of the last `n` values
    Coalesce(usize),
    /// if(condition, then, otherwise): the condition is true when it isn't 0
    If,
}

/// How a calculation fills its slot in every group.
#[derive(Debug, PartialEq)]
pub(crate) enum CalculationRule {
    /// per group, from the group's measures and earlier calculations
    Formula(Vec<CalcStep>),
    /// from other groups: the total, the parent, or the groups before it in its series
    Window {
        function: WindowFunction,
        input_slot: usize,
        /// None for total() and parent(), and without group_by
        along_level: Option<usize>,
    },
}

/// A calculation of the request (named), or a helper one it uses: a window call or a window's input.
pub(crate) struct Calculation {
    /// None: a helper, not in the response
    pub(crate) name: Option<String>,
    pub(crate) rule: CalculationRule,
}

/// The total is always the first result group.
pub(crate) const TOTAL_GROUP: usize = 0;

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
    Text(&'text str),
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
            b'\'' => {
                let Some(text_length) = text[position..].find('\'') else {
                    return Err(format!(
                        "the text starting at position {start} has no closing '"
                    ));
                };
                let quoted_text = &text[position..position + text_length];
                position += text_length + 1;
                Token::Text(quoted_text)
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
    Window {
        function: WindowFunction,
        input: Box<Expression>,
        level: Option<String>,
    },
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

/// A window function's name; `WindowFunction` adds what its arguments say (the moving_avg size).
#[derive(Clone, Copy)]
enum WindowName {
    Total,
    Parent,
    RunningTotal,
    MovingAverage,
    Previous,
    Rank,
    DenseRank,
}

#[derive(Clone, Copy)]
enum Callable {
    Formula(Function),
    Window(WindowName),
}

const FUNCTIONS: [(&str, Callable); 14] = [
    ("divide", Callable::Formula(Function::Divide)),
    ("abs", Callable::Formula(Function::Abs)),
    ("round", Callable::Formula(Function::Round)),
    ("min", Callable::Formula(Function::Min)),
    ("max", Callable::Formula(Function::Max)),
    ("coalesce", Callable::Formula(Function::Coalesce)),
    ("if", Callable::Formula(Function::If)),
    ("total", Callable::Window(WindowName::Total)),
    ("parent", Callable::Window(WindowName::Parent)),
    ("running_total", Callable::Window(WindowName::RunningTotal)),
    ("moving_avg", Callable::Window(WindowName::MovingAverage)),
    ("previous", Callable::Window(WindowName::Previous)),
    ("rank", Callable::Window(WindowName::Rank)),
    ("dense_rank", Callable::Window(WindowName::DenseRank)),
];

fn callable(name: &str) -> Result<Callable, String> {
    FUNCTIONS
        .iter()
        .find(|(function_name, _)| *function_name == name)
        .map(|(_, callable)| *callable)
        .ok_or_else(|| {
            let function_names: Vec<&str> = FUNCTIONS.iter().map(|(function_name, _)| *function_name).collect();
            format!("unknown function '{name}'; use {}", function_names.join(", "))
        })
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowFunction {
    /// the value of the total
    Total,
    /// the value of the parent group (one level less; the total for the first level)
    Parent,
    RunningTotal,
    /// this group and the `size - 1` groups before it in its series
    MovingAverage {
        size: usize,
    },
    Previous,
    /// biggest is 1, ties skip: 1, 1, 3
    Rank,
    /// biggest is 1, ties don't skip: 1, 1, 2
    DenseRank,
}

/// One argument of a call: a formula, or a level name in quotes.
enum Argument {
    Formula(Expression),
    Level(String),
}
const UNARY_MINUS_POWER: u8 = 4;

/// How strongly an operator binds, and its step. None: not an operator.
const fn infix_operator(token: Token<'_>) -> Option<(u8, CalcStep)> {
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
            Some(Token::Text(level_name)) => Err(format!(
                "'{level_name}' in quotes is only allowed as the last argument of a window, e.g. running_total(revenue, '{level_name}')"
            )),
            Some(other) => Err(format!("unexpected {other:?}")),
            None => Err("the formula ends too early".to_owned()),
        }
    }

    /// A function call; the name and '(' are already read.
    fn call(&mut self, name: &str) -> Result<Expression, String> {
        let mut arguments = Vec::new();
        if matches!(self.peek(), Some(Token::Close)) {
            self.position += 1;
        } else {
            loop {
                if let Some(Token::Text(level_name)) = self.peek() {
                    self.position += 1;
                    arguments.push(Argument::Level(level_name.to_owned()));
                } else {
                    arguments.push(Argument::Formula(self.expression(0)?));
                }
                match self.next() {
                    Some(Token::Comma) => {}
                    Some(Token::Close) => break,
                    _ => return Err(format!("{name}(…): expected ',' or ')'")),
                }
            }
        }
        match callable(name)? {
            Callable::Formula(function) => formula_call(name, function, arguments),
            Callable::Window(window_name) => window_call(name, window_name, arguments),
        }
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

fn collect_names<'expression>(
    expression: &'expression Expression,
    names: &mut Vec<&'expression str>,
) {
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
        Expression::Window { input, .. } => collect_names(input, names),
    }
}

struct CalculationCompiler<'request> {
    /// measures first, then each calculation once it is compiled
    slot_of_name: HashMap<&'request str, usize>,
    level_names: &'request [String],
    measure_count: usize,
    calculations: Vec<Calculation>,
}

impl<'request> CalculationCompiler<'request> {
    /// The slot of a calculation with this rule: an existing one (so it is worked out once), or a new helper.
    fn helper_slot(&mut self, rule: CalculationRule) -> usize {
        let position = match self.calculations.iter().position(|calculation| calculation.rule == rule) {
            Some(existing_position) => existing_position,
            None => {
                self.calculations.push(Calculation { name: None, rule });
                self.calculations.len() - 1
            }
        };
        self.measure_count + position
    }

    /// The group_by level a window runs along: the named one, or the last one.
    fn along_level(
        &self,
        function: WindowFunction,
        level_name: Option<&str>,
    ) -> Result<Option<usize>, String> {
        if matches!(function, WindowFunction::Total | WindowFunction::Parent) {
            return Ok(None);
        }
        let Some(level_name) = level_name else {
            return Ok(self.level_names.len().checked_sub(1)); // the last level
        };
        if let Some(position) = self.level_names.iter().position(|name| name == level_name) {
            return Ok(Some(position));
        }
        if self.level_names.is_empty() {
            return Err(format!("'{level_name}': this request has no group_by"));
        }
        let quoted_level_names: Vec<String> = self
            .level_names
            .iter()
            .map(|name| format!("'{name}'"))
            .collect();
        Err(format!(
            "there is no group_by level '{level_name}'; use {}",
            quoted_level_names.join(", ")
        ))
    }

    fn compile(
        &mut self,
        expression: &Expression,
        steps: &mut Vec<CalcStep>,
    ) -> Result<(), String> {
        match expression {
            Expression::Number(number) => steps.push(CalcStep::Number(*number)),
            // every name was checked to exist before compiling
            Expression::Name(name) => steps.push(CalcStep::Slot(self.slot_of_name[name.as_str()])),
            Expression::Negate(inner) => {
                self.compile(inner, steps)?;
                steps.push(CalcStep::Negate);
            }
            Expression::Binary(step, left, right) => {
                self.compile(left, steps)?;
                self.compile(right, steps)?;
                steps.push(*step);
            }
            Expression::Call(function, arguments) => {
                for argument in arguments {
                    self.compile(argument, steps)?;
                }
                steps.push(match function {
                    Function::Divide => CalcStep::Divide,
                    Function::Abs => CalcStep::Abs,
                    Function::Round => CalcStep::Round {
                        with_digits: arguments.len() == 2,
                    },
                    Function::Min => CalcStep::Min,
                    Function::Max => CalcStep::Max,
                    Function::Coalesce => CalcStep::Coalesce(arguments.len()),
                    Function::If => CalcStep::If,
                });
            }
            Expression::Window {
                function,
                input,
                level,
            } => {
                // a plain name is used as it is; anything else becomes a helper calculation
                let input_slot = match input.as_ref() {
                    Expression::Name(name) => self.slot_of_name[name.as_str()],
                    _ => {
                        let mut input_steps = Vec::new();
                        self.compile(input, &mut input_steps)?;
                        self.helper_slot(CalculationRule::Formula(input_steps))
                    }
                };
                let along_level = self.along_level(*function, level.as_deref())?;
                let window_slot = self.helper_slot(CalculationRule::Window {
                    function: *function,
                    input_slot,
                    along_level,
                });
                steps.push(CalcStep::Slot(window_slot));
            }
        }
        Ok(())
    }
}
/// Which result groups a window reads from, by their position in the result groups. Built once per request.
pub(crate) struct GroupRelations {
    /// per group: its parent group; empty when no calculation uses parent()
    pub(crate) parent_of_group: Vec<Option<usize>>,
    /// per group_by level that a window runs along: its series, each in the level's order
    /// (a series: the groups with the same depth and the same labels on every other level)
    pub(crate) series_per_level: Vec<Vec<Vec<usize>>>,
}

/// Per group_by level: does a running_total, moving_avg, previous, rank or dense_rank run along it.
pub(crate) fn levels_with_series(calculations: &[Calculation], level_count: usize) -> Vec<bool> {
    let mut has_series = vec![false; level_count];
    for calculation in calculations {
        if let CalculationRule::Window { along_level: Some(level), .. } = calculation.rule {
            has_series[level] = true;
        }
    }
    has_series
}

pub(crate) fn uses_parent(calculations: &[Calculation]) -> bool {
    calculations.iter().any(|calculation| {
        matches!(calculation.rule, CalculationRule::Window { function: WindowFunction::Parent, .. })
    })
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
    level_names: &[String],
) -> Result<Vec<Calculation>, CorelamoError> {
    let bad = |message: String| CorelamoError::InvalidData(message);
    let mut parsed: IndexMap<&str, Expression> = IndexMap::with_capacity(calc.len());
    for (name, formula) in calc {
        if measures.contains_key(name) {
            return Err(bad(format!(
                "calc '{name}': a measure already has that name"
            )));
        }
        let expression =
            parse(formula).map_err(|reason| bad(format!("calc '{name}': {reason}")))?;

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
    let mut compiler = CalculationCompiler {
        slot_of_name: measures
            .keys()
            .enumerate()
            .map(|(position, name)| (name.as_str(), position))
            .collect(),
        level_names,
        measure_count: measures.len(),
        calculations: Vec::new(),
    };
    for name in order {
        let mut steps = Vec::new();
        compiler
            .compile(&parsed[name], &mut steps)
            .map_err(|reason| bad(format!("calc '{name}': {reason}")))?;
        let slot = compiler.measure_count + compiler.calculations.len();
        compiler.calculations.push(Calculation {
            name: Some(name.to_owned()),
            rule: CalculationRule::Formula(steps),
        });
        compiler.slot_of_name.insert(name, slot);
    }
    Ok(compiler.calculations)
}

// ── evaluating ──

pub(crate) const fn number_of(value: MeasureValue) -> Option<f64> {
    match value {
        MeasureValue::Count(count) => Some(count as f64),
        MeasureValue::Number(number) => Some(number),
        MeasureValue::Empty => None,
    }
}

fn evaluate(
    steps: &[CalcStep],
    slots: &[Option<f64>],
    stack: &mut Vec<Option<f64>>,
) -> Option<f64> {
    stack.clear();
    for step in steps {
        let value = match *step {
            CalcStep::Slot(position) => slots[position],
            CalcStep::Number(number) => Some(number),
            CalcStep::Negate => stack.pop().flatten().map(|number| -number),
            CalcStep::Abs => stack.pop().flatten().map(f64::abs),
            CalcStep::Round { with_digits } => {
                let digits = if with_digits {
                    stack.pop().flatten()
                } else {
                    Some(0.0)
                };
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
/// Every result group's slots, one group after another: its measures, then its calculations.
pub(crate) struct SlotValues {
    values: Vec<Option<f64>>,
    slots_per_group: usize,
    group_count: usize,
}

impl SlotValues {
    pub(crate) fn new(group_count: usize, slots_per_group: usize) -> Self {
        Self {
            values: vec![None; group_count * slots_per_group],
            slots_per_group,
            group_count,
        }
    }

    pub(crate) fn get(&self, group: usize, slot: usize) -> Option<f64> {
        self.values[group * self.slots_per_group + slot]
    }

    /// inf and NaN (e.g. an overflow) are kept as null, like everywhere else
    pub(crate) fn set(&mut self, group: usize, slot: usize, value: Option<f64>) {
        self.values[group * self.slots_per_group + slot] = value.filter(|number| number.is_finite());
    }

    fn slots_before(&self, group: usize, slot: usize) -> &[Option<f64>] {
        let group_start = group * self.slots_per_group;
        &self.values[group_start..group_start + slot]
    }
}

/// Fills every calculation's slot in every group; the measures' slots are already filled.
/// The calculations come in evaluation order, so each only reads slots before its own.
pub(crate) fn calculate_all(
    calculations: &[Calculation],
    measure_count: usize,
    slot_values: &mut SlotValues,
    relations: &GroupRelations,
) {
    let mut stack = Vec::new();
    for (position, calculation) in calculations.iter().enumerate() {
        let slot = measure_count + position;
        match calculation.rule {
            CalculationRule::Formula(ref steps) => {
                for group in 0..slot_values.group_count {
                    let result = evaluate(steps, slot_values.slots_before(group, slot), &mut stack);
                    slot_values.set(group, slot, result);
                }
            }
            CalculationRule::Window { function, input_slot, along_level } => {
                fill_window(function, input_slot, along_level, slot, slot_values, relations);
            }
        }
    }
}

/// One window's value in every group; groups the window has nothing to say about stay null.
fn fill_window(
    function: WindowFunction,
    input_slot: usize,
    along_level: Option<usize>,
    slot: usize,
    slot_values: &mut SlotValues,
    relations: &GroupRelations,
) {
    match function {
        WindowFunction::Total => {
            let total_value = slot_values.get(TOTAL_GROUP, input_slot);
            for group in 0..slot_values.group_count {
                slot_values.set(group, slot, total_value);
            }
        }
        WindowFunction::Parent => {
            for (group, parent_group) in relations.parent_of_group.iter().enumerate() {
                let parent_value = parent_group.and_then(|parent_group| slot_values.get(parent_group, input_slot));
                slot_values.set(group, slot, parent_value);
            }
        }
        WindowFunction::RunningTotal
        | WindowFunction::MovingAverage { .. }
        | WindowFunction::Previous
        | WindowFunction::Rank
        | WindowFunction::DenseRank => {
            let Some(series_of_level) = along_level.and_then(|level| relations.series_per_level.get(level)) else {
                return;
            };
            let mut ranked_groups: Vec<(usize, f64)> = Vec::new();
            for series in series_of_level {
                match function {
                    WindowFunction::RunningTotal => {
                        let mut running_sum: Option<f64> = None;
                        for &group in series {
                            if let Some(value) = slot_values.get(group, input_slot) {
                                running_sum = Some(running_sum.unwrap_or(0.0) + value);
                            }
                            // an empty group carries the sum so far
                            slot_values.set(group, slot, running_sum);
                        }
                    }
                    WindowFunction::MovingAverage { size } => {
                        // a sliding sum: add the group coming in, take away the one leaving
                        let mut window_sum = 0.0;
                        let mut window_value_count = 0_usize;
                        for (position, &group) in series.iter().enumerate() {
                            if let Some(value) = slot_values.get(group, input_slot) {
                                window_sum += value;
                                window_value_count += 1;
                            }
                            if let Some(leaving_value) = position
                                .checked_sub(size)
                                .and_then(|leaving_position| slot_values.get(series[leaving_position], input_slot))
                            {
                                window_sum -= leaving_value;
                                window_value_count -= 1;
                            }
                            // empty groups are left out of the average
                            let average = (window_value_count > 0).then(|| window_sum / window_value_count as f64);
                            slot_values.set(group, slot, average);
                        }
                    }
                    WindowFunction::Previous => {
                        for (position, &group) in series.iter().enumerate() {
                            let previous_value = position
                                .checked_sub(1)
                                .and_then(|previous_position| slot_values.get(series[previous_position], input_slot));
                            slot_values.set(group, slot, previous_value);
                        }
                    }
                    WindowFunction::Rank | WindowFunction::DenseRank => {
                        // groups without a value get no rank
                        ranked_groups.clear();
                        ranked_groups.extend(
                            series
                                .iter()
                                .filter_map(|&group| slot_values.get(group, input_slot).map(|value| (group, value))),
                        );
                        ranked_groups.sort_by(|left, right| right.1.total_cmp(&left.1)); // biggest first
                        let mut skipping_rank = 0;
                        let mut dense_rank = 0;
                        let mut value_before: Option<f64> = None;
                        for (position, &(group, value)) in ranked_groups.iter().enumerate() {
                            if value_before != Some(value) {
                                skipping_rank = position + 1;
                                dense_rank += 1;
                                value_before = Some(value);
                            }
                            let rank = if function == WindowFunction::Rank { skipping_rank } else { dense_rank };
                            slot_values.set(group, slot, Some(rank as f64));
                        }
                    }
                    WindowFunction::Total | WindowFunction::Parent => {}
                }
            }
        }
    }
}
fn formula_call(name: &str, function: Function, arguments: Vec<Argument>) -> Result<Expression, String> {
    let mut formulas = Vec::with_capacity(arguments.len());
    for argument in arguments {
        match argument {
            Argument::Formula(formula) => formulas.push(formula),
            Argument::Level(level_name) => {
                return Err(format!(
                    "{name}() doesn't take a level name ('{level_name}')"
                ));
            }
        }
    }
    let argument_count_fits = match function {
        Function::Divide | Function::Min | Function::Max => formulas.len() == 2,
        Function::Abs => formulas.len() == 1,
        Function::Round => matches!(formulas.len(), 1 | 2),
        Function::Coalesce => !formulas.is_empty(),
        Function::If => formulas.len() == 3,
    };
    if !argument_count_fits {
        return Err(format!("{name}() can't take {} arguments", formulas.len()));
    }
    Ok(Expression::Call(function, formulas))
}
/// total(x), parent(x), running_total(x [, 'level']), moving_avg(x, n [, 'level']),
/// previous(x [, 'level']), rank(x [, 'level']), dense_rank(x [, 'level'])
fn window_call(name: &str, window_name: WindowName, mut arguments: Vec<Argument>) -> Result<Expression, String> {
    // the level, if there is one, is the last argument
    let level = match arguments.last() {
        Some(Argument::Level(_)) => match arguments.pop() {
            Some(Argument::Level(level_name)) => Some(level_name),
            _ => None,
        },
        _ => None,
    };
    let mut formulas = Vec::with_capacity(arguments.len());
    for argument in arguments {
        match argument {
            Argument::Formula(formula) => formulas.push(formula),
            Argument::Level(level_name) => {
                return Err(format!(
                    "{name}(): the level name ('{level_name}') must be the last argument"
                ));
            }
        }
    }
    let mut formulas = formulas.into_iter();
    let Some(input) = formulas.next() else {
        return Err(format!("{name}() needs a value, e.g. {name}(revenue)"));
    };
    let function = match window_name {
        WindowName::Total => WindowFunction::Total,
        WindowName::Parent => WindowFunction::Parent,
        WindowName::RunningTotal => WindowFunction::RunningTotal,
        WindowName::Previous => WindowFunction::Previous,
        WindowName::Rank => WindowFunction::Rank,
        WindowName::DenseRank => WindowFunction::DenseRank,
        // the second value is the number of groups in the window
        WindowName::MovingAverage => {
            let size = match formulas.next() {
                Some(Expression::Number(number)) if number >= 1.0 && number.fract() == 0.0 => {
                    number as usize
                }
                _ => {
                    return Err(
                        "moving_avg(x, n): n must be a whole number of groups, 1 or more".to_owned(),
                    );
                }
            };
            WindowFunction::MovingAverage { size }
        }
    };
    if formulas.next().is_some() {
        return Err(format!("{name}() got too many values"));
    }
    if level.is_some() && matches!(function, WindowFunction::Total | WindowFunction::Parent) {
        return Err(format!("{name}() doesn't take a level name"));
    }
    Ok(Expression::Window {
        function,
        input: Box::new(input),
        level,
    })
}
