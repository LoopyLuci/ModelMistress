//! A tiny expression language for code nodes, edge conditions, and `{{ }}` templates.
//!
//! It is deliberately not a programming language. There is no I/O, no loop, and no way to name a
//! function the evaluator does not already know. Evaluation is deterministic: the same expression and
//! the same state always produce the same JSON value. A runaway expression dies at a fixed step cap.

use serde_json::{Map, Number, Value};

use super::types::WorkflowState;

const MAX_STEPS: u32 = 10_000;
const MAX_DEPTH: u32 = 64;

/// What an expression can see. `state` is the run's reducers map. `input` is the run's input.
/// `item` is set while a parallel branch is executing.
pub(crate) struct EvalEnv<'a> {
    pub state: &'a WorkflowState,
    pub input: &'a Value,
    pub item: Option<&'a Value>,
}

#[derive(Debug)]
enum Ast {
    Lit(Value),
    Path(Vec<Seg>),
    Unary(UnaryOp, Box<Ast>),
    Binary(BinOp, Box<Ast>, Box<Ast>),
    Call(String, Vec<Ast>),
}

#[derive(Debug)]
enum Seg {
    Field(String),
    Index(Box<Ast>),
}

#[derive(Debug, Clone, Copy)]
enum UnaryOp {
    Not,
    Neg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    depth: u32,
}

/// Evaluate `src` against `env`.
pub(crate) fn eval_expr(src: &str, env: &EvalEnv<'_>) -> Result<Value, String> {
    let ast = parse(src)?;
    let mut steps = 0u32;
    eval(&ast, env, &mut steps)
}

/// Reject an expression that does not parse. Validation uses this so a bad code node fails before a run.
pub(crate) fn check_syntax(src: &str) -> Result<(), String> {
    parse(src).map(|_| ())
}

/// Replace every `{{ expression }}` in `text`. A string that is only one interpolation keeps the
/// value's JSON type when the caller asks for a raw value; this function always returns text.
pub(crate) fn render_template(text: &str, env: &EvalEnv<'_>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after
            .find("}}")
            .ok_or_else(|| "a template is missing its closing }}".to_string())?;
        let value = eval_expr(after[..end].trim(), env)?;
        out.push_str(&stringify(&value));
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Walk a JSON value and render every string. A string that is exactly one `{{ }}` is replaced by
/// the expression's real JSON value, so `"{{ item.n }}"` can stay a number.
pub(crate) fn render_value(value: &Value, env: &EvalEnv<'_>) -> Result<Value, String> {
    match value {
        Value::String(s) => {
            if let Some(inner) = sole_interpolation(s) {
                eval_expr(inner, env)
            } else {
                Ok(Value::String(render_template(s, env)?))
            }
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(render_value(item, env)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                out.insert(k.clone(), render_value(v, env)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

fn sole_interpolation(s: &str) -> Option<&str> {
    let t = s.trim();
    let inner = t.strip_prefix("{{")?.strip_suffix("}}")?.trim();
    if inner.contains("{{") || inner.contains("}}") {
        None
    } else {
        Some(inner)
    }
}

pub(crate) fn stringify(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(s) => !s.is_empty() && s != "0" && !s.eq_ignore_ascii_case("false"),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn parse(src: &str) -> Result<Ast, String> {
    let mut p = Parser {
        s: src.as_bytes(),
        i: 0,
        depth: 0,
    };
    let ast = p.parse_or()?;
    p.skip();
    if p.i != p.s.len() {
        return Err(format!("unexpected text at the end of `{src}`"));
    }
    Ok(ast)
}

impl<'a> Parser<'a> {
    fn parse_or(&mut self) -> Result<Ast, String> {
        let mut left = self.parse_and()?;
        while self.eat_op("||") {
            left = Ast::Binary(BinOp::Or, Box::new(left), Box::new(self.parse_and()?));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Ast, String> {
        let mut left = self.parse_cmp()?;
        while self.eat_op("&&") {
            left = Ast::Binary(BinOp::And, Box::new(left), Box::new(self.parse_cmp()?));
        }
        Ok(left)
    }

    fn parse_cmp(&mut self) -> Result<Ast, String> {
        let mut left = self.parse_add()?;
        loop {
            let op = if self.eat_op("==") {
                BinOp::Eq
            } else if self.eat_op("!=") {
                BinOp::Ne
            } else if self.eat_op("<=") {
                BinOp::Le
            } else if self.eat_op(">=") {
                BinOp::Ge
            } else if self.eat_op("<") {
                BinOp::Lt
            } else if self.eat_op(">") {
                BinOp::Gt
            } else {
                break;
            };
            left = Ast::Binary(op, Box::new(left), Box::new(self.parse_add()?));
        }
        Ok(left)
    }

    fn parse_add(&mut self) -> Result<Ast, String> {
        let mut left = self.parse_mul()?;
        loop {
            let op = if self.eat_op("+") {
                BinOp::Add
            } else if self.eat_op("-") {
                BinOp::Sub
            } else {
                break;
            };
            left = Ast::Binary(op, Box::new(left), Box::new(self.parse_mul()?));
        }
        Ok(left)
    }

    fn parse_mul(&mut self) -> Result<Ast, String> {
        let mut left = self.parse_unary()?;
        loop {
            let op = if self.eat_op("*") {
                BinOp::Mul
            } else if self.eat_op("/") {
                BinOp::Div
            } else {
                break;
            };
            left = Ast::Binary(op, Box::new(left), Box::new(self.parse_unary()?));
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Ast, String> {
        self.enter()?;
        let ast = if self.eat_op("!") {
            Ast::Unary(UnaryOp::Not, Box::new(self.parse_unary()?))
        } else if self.eat_op("-") {
            Ast::Unary(UnaryOp::Neg, Box::new(self.parse_unary()?))
        } else {
            self.parse_primary()?
        };
        self.depth -= 1;
        Ok(ast)
    }

    fn parse_primary(&mut self) -> Result<Ast, String> {
        self.skip();
        if self.eat_byte(b'(') {
            let inner = self.parse_or()?;
            self.expect_byte(b')')?;
            return self.with_suffix(inner);
        }
        if self.peek().is_some_and(|c| c == b'"') {
            let text = self.parse_string()?;
            return self.with_suffix(Ast::Lit(Value::String(text)));
        }
        if self.peek().is_some_and(|c| c.is_ascii_digit()) {
            let number = self.parse_number()?;
            return self.with_suffix(Ast::Lit(number));
        }
        if self.keyword("true") {
            return self.with_suffix(Ast::Lit(Value::Bool(true)));
        }
        if self.keyword("false") {
            return self.with_suffix(Ast::Lit(Value::Bool(false)));
        }
        if self.keyword("null") {
            return self.with_suffix(Ast::Lit(Value::Null));
        }
        let name = self.parse_ident()?;
        if self.eat_byte(b'(') {
            let mut args = Vec::new();
            self.skip();
            if !self.eat_byte(b')') {
                loop {
                    args.push(self.parse_or()?);
                    if self.eat_byte(b')') {
                        break;
                    }
                    self.expect_byte(b',')?;
                }
            }
            return self.with_suffix(Ast::Call(name, args));
        }
        self.with_suffix(Ast::Path(vec![Seg::Field(name)]))
    }

    fn with_suffix(&mut self, mut ast: Ast) -> Result<Ast, String> {
        loop {
            if self.eat_byte(b'.') {
                let field = self.parse_ident()?;
                ast = match ast {
                    Ast::Path(mut segs) => {
                        segs.push(Seg::Field(field));
                        Ast::Path(segs)
                    }
                    other => Ast::Path(vec![Seg::Index(Box::new(other)), Seg::Field(field)]),
                };
            } else if self.eat_byte(b'[') {
                let index = self.parse_or()?;
                self.expect_byte(b']')?;
                ast = match ast {
                    Ast::Path(mut segs) => {
                        segs.push(Seg::Index(Box::new(index)));
                        Ast::Path(segs)
                    }
                    other => Ast::Path(vec![Seg::Index(Box::new(other)), Seg::Index(Box::new(index))]),
                };
            } else {
                break;
            }
        }
        Ok(ast)
    }

    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("this expression is nested too deeply".into());
        }
        Ok(())
    }

    fn parse_ident(&mut self) -> Result<String, String> {
        self.skip();
        let start = self.i;
        let Some(c) = self.peek() else {
            return Err("expected a name".into());
        };
        if !(c.is_ascii_alphabetic() || c == b'_') {
            return Err("expected a name".into());
        }
        self.i += 1;
        while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_') {
            self.i += 1;
        }
        String::from_utf8(self.s[start..self.i].to_vec()).map_err(|_| "a name is not utf-8".to_string())
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while let Some(c) = self.peek() {
            self.i += 1;
            match c {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = self.peek().ok_or_else(|| "a string escape is cut off".to_string())?;
                    self.i += 1;
                    match esc {
                        b'n' => out.push('\n'),
                        b't' => out.push('\t'),
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        other => out.push(other as char),
                    }
                }
                other => out.push(other as char),
            }
        }
        Err("a string is missing its closing quote".into())
    }

    fn parse_number(&mut self) -> Result<Value, String> {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        let mut float = false;
        if self.peek() == Some(b'.') {
            float = true;
            self.i += 1;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        let text = std::str::from_utf8(&self.s[start..self.i]).unwrap_or("0");
        if float {
            let n: f64 = text.parse().map_err(|_| format!("`{text}` is not a number"))?;
            Ok(Value::Number(
                Number::from_f64(n).ok_or_else(|| format!("`{text}` is not a finite number"))?,
            ))
        } else {
            let n: i64 = text.parse().map_err(|_| format!("`{text}` is not a number"))?;
            Ok(Value::Number(n.into()))
        }
    }

    fn keyword(&mut self, word: &str) -> bool {
        self.skip();
        let bytes = word.as_bytes();
        if self.s[self.i..].starts_with(bytes) {
            let after = self.i + bytes.len();
            let cont = self
                .s
                .get(after)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_');
            if !cont {
                self.i = after;
                return true;
            }
        }
        false
    }

    fn eat_op(&mut self, op: impl AsRef<str>) -> bool {
        self.skip();
        let bytes = op.as_ref().as_bytes();
        if self.s[self.i..].starts_with(bytes) {
            self.i += bytes.len();
            true
        } else {
            false
        }
    }

    fn eat_byte(&mut self, b: u8) -> bool {
        self.skip();
        if self.peek() == Some(b) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn expect_byte(&mut self, b: u8) -> Result<(), String> {
        if self.eat_byte(b) {
            Ok(())
        } else {
            Err(format!("expected '{}'", b as char))
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn skip(&mut self) {
        while self.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            self.i += 1;
        }
    }
}

fn eval(ast: &Ast, env: &EvalEnv<'_>, steps: &mut u32) -> Result<Value, String> {
    *steps += 1;
    if *steps > MAX_STEPS {
        return Err("this expression did too much work".into());
    }
    match ast {
        Ast::Lit(v) => Ok(v.clone()),
        Ast::Path(segs) => eval_path(segs, env, steps),
        Ast::Unary(op, inner) => {
            let v = eval(inner, env, steps)?;
            match op {
                UnaryOp::Not => Ok(Value::Bool(!truthy(&v))),
                UnaryOp::Neg => Ok(Value::Number(number_value(-as_f64(&v)))),
            }
        }
        Ast::Binary(op, left, right) => eval_binary(*op, left, right, env, steps),
        Ast::Call(name, args) => {
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(eval(arg, env, steps)?);
            }
            eval_call(name, &values)
        }
    }
}

fn eval_binary(op: BinOp, left: &Ast, right: &Ast, env: &EvalEnv<'_>, steps: &mut u32) -> Result<Value, String> {
    if op == BinOp::Or {
        let l = eval(left, env, steps)?;
        if truthy(&l) {
            return Ok(Value::Bool(true));
        }
        return Ok(Value::Bool(truthy(&eval(right, env, steps)?)));
    }
    if op == BinOp::And {
        let l = eval(left, env, steps)?;
        if !truthy(&l) {
            return Ok(Value::Bool(false));
        }
        return Ok(Value::Bool(truthy(&eval(right, env, steps)?)));
    }
    let l = eval(left, env, steps)?;
    let r = eval(right, env, steps)?;
    Ok(match op {
        BinOp::Eq => Value::Bool(json_eq(&l, &r)),
        BinOp::Ne => Value::Bool(!json_eq(&l, &r)),
        BinOp::Lt => Value::Bool(as_f64(&l) < as_f64(&r)),
        BinOp::Gt => Value::Bool(as_f64(&l) > as_f64(&r)),
        BinOp::Le => Value::Bool(as_f64(&l) <= as_f64(&r)),
        BinOp::Ge => Value::Bool(as_f64(&l) >= as_f64(&r)),
        BinOp::Add => add_values(&l, &r)?,
        BinOp::Sub => Value::Number(number_value(as_f64(&l) - as_f64(&r))),
        BinOp::Mul => Value::Number(number_value(as_f64(&l) * as_f64(&r))),
        BinOp::Div => {
            let d = as_f64(&r);
            if d == 0.0 {
                return Err("division by zero".into());
            }
            Value::Number(number_value(as_f64(&l) / d))
        }
        BinOp::Or | BinOp::And => unreachable!("handled above"),
    })
}

fn add_values(l: &Value, r: &Value) -> Result<Value, String> {
    if l.is_string() || r.is_string() {
        return Ok(Value::String(format!("{}{}", stringify(l), stringify(r))));
    }
    if let (Some(a), Some(b)) = (l.as_i64(), r.as_i64()) {
        if let Some(sum) = a.checked_add(b) {
            return Ok(Value::Number(sum.into()));
        }
    }
    Ok(Value::Number(number_value(as_f64(l) + as_f64(r))))
}

fn json_eq(l: &Value, r: &Value) -> bool {
    if let (Some(a), Some(b)) = (l.as_f64(), r.as_f64()) {
        return a == b;
    }
    l == r
}

fn eval_path(segs: &[Seg], env: &EvalEnv<'_>, steps: &mut u32) -> Result<Value, String> {
    if segs.is_empty() {
        return Ok(Value::Null);
    }
    let mut cur = match &segs[0] {
        Seg::Field(name) => match name.as_str() {
            "state" => Value::Object(env.state.values.clone()),
            "input" => env.input.clone(),
            "item" => env.item.cloned().unwrap_or(Value::Null),
            other => env.state.values.get(other).cloned().unwrap_or(Value::Null),
        },
        Seg::Index(expr) => {
            let _ = expr;
            return Err("an index cannot start an expression".into());
        }
    };
    for seg in segs.iter().skip(1) {
        cur = match seg {
            Seg::Field(field) => match cur {
                Value::Object(map) => map.get(field).cloned().unwrap_or(Value::Null),
                _ => Value::Null,
            },
            Seg::Index(expr) => {
                let index = eval(expr, env, steps)?;
                index_value(&cur, &index)
            }
        };
    }
    Ok(cur)
}

fn index_value(cur: &Value, index: &Value) -> Value {
    match cur {
        Value::Array(items) => {
            let Some(i) = index.as_i64() else {
                return Value::Null;
            };
            let i = if i < 0 { items.len() as i64 + i } else { i };
            usize::try_from(i)
                .ok()
                .and_then(|i| items.get(i))
                .cloned()
                .unwrap_or(Value::Null)
        }
        Value::Object(map) => map.get(&stringify(index)).cloned().unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

fn eval_call(name: &str, args: &[Value]) -> Result<Value, String> {
    let need = |n: usize| -> Result<(), String> {
        if args.len() == n {
            Ok(())
        } else {
            Err(format!("{name} expects {n} argument(s)"))
        }
    };
    match name {
        "len" => {
            need(1)?;
            let n = match &args[0] {
                Value::String(s) => s.chars().count(),
                Value::Array(a) => a.len(),
                Value::Object(o) => o.len(),
                Value::Null => 0,
                _ => 1,
            };
            Ok(json_i64(n as i64))
        }
        "lower" => {
            need(1)?;
            Ok(Value::String(stringify(&args[0]).to_lowercase()))
        }
        "upper" => {
            need(1)?;
            Ok(Value::String(stringify(&args[0]).to_uppercase()))
        }
        "contains" => {
            need(2)?;
            Ok(Value::Bool(stringify(&args[0]).contains(&stringify(&args[1]))))
        }
        "starts_with" => {
            need(2)?;
            Ok(Value::Bool(stringify(&args[0]).starts_with(&stringify(&args[1]))))
        }
        "get" => {
            need(2)?;
            Ok(index_value(&args[0], &args[1]))
        }
        "concat" => Ok(Value::String(args.iter().map(stringify).collect())),
        "num" => {
            need(1)?;
            Ok(Value::Number(number_value(as_f64(&args[0]))))
        }
        "str" => {
            need(1)?;
            Ok(Value::String(stringify(&args[0])))
        }
        "min" => {
            need(2)?;
            Ok(Value::Number(number_value(as_f64(&args[0]).min(as_f64(&args[1])))))
        }
        "max" => {
            need(2)?;
            Ok(Value::Number(number_value(as_f64(&args[0]).max(as_f64(&args[1])))))
        }
        "abs" => {
            need(1)?;
            Ok(Value::Number(number_value(as_f64(&args[0]).abs())))
        }
        "round" => {
            need(1)?;
            Ok(json_i64(as_f64(&args[0]).round() as i64))
        }
        "not" => {
            need(1)?;
            Ok(Value::Bool(!truthy(&args[0])))
        }
        "keys" => {
            need(1)?;
            match &args[0] {
                Value::Object(map) => Ok(Value::Array(map.keys().cloned().map(Value::String).collect())),
                _ => Ok(Value::Array(vec![])),
            }
        }
        "first" => {
            need(1)?;
            Ok(match &args[0] {
                Value::Array(a) => a.first().cloned().unwrap_or(Value::Null),
                Value::String(s) => s
                    .chars()
                    .next()
                    .map(|c| Value::String(c.to_string()))
                    .unwrap_or(Value::Null),
                _ => Value::Null,
            })
        }
        "last" => {
            need(1)?;
            Ok(match &args[0] {
                Value::Array(a) => a.last().cloned().unwrap_or(Value::Null),
                Value::String(s) => s
                    .chars()
                    .last()
                    .map(|c| Value::String(c.to_string()))
                    .unwrap_or(Value::Null),
                _ => Value::Null,
            })
        }
        "parse_json" => {
            need(1)?;
            let text = stringify(&args[0]);
            serde_json::from_str(&text).map_err(|e| format!("parse_json: {e}"))
        }
        "repeat" => {
            need(2)?;
            let n = as_f64(&args[1]).round() as i64;
            if !(0..=10_000).contains(&n) {
                return Err("repeat's count must be from 0 to 10000".into());
            }
            Ok(Value::String(stringify(&args[0]).repeat(n as usize)))
        }
        other => Err(format!("unknown function `{other}`")),
    }
}

fn as_f64(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::Bool(true) => 1.0,
        Value::String(s) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn number_value(n: f64) -> Number {
    if n.is_finite() && n.fract() == 0.0 && (i64::MIN as f64..=i64::MAX as f64).contains(&n) {
        Number::from(n as i64)
    } else {
        Number::from_f64(n).unwrap_or_else(|| Number::from(0))
    }
}

fn json_i64(n: i64) -> Value {
    Value::Number(n.into())
}
