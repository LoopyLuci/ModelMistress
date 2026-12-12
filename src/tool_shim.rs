//! Tool calls for any model. A model with a tool template answers with structured calls; many others write the call as
//! text: a JSON object, a `<tool_call>` block, a fenced block, `<function=name>` tags or `name(arg=1)`. This module reads
//! all of those into one shape, repairs what small models get wrong (quotes, trailing commas, numbers written as
//! strings, near-miss tool names) and writes the short prompt that teaches a model with no tool template how to ask.
//!
//! Pure functions only: nothing here runs a tool or talks to a model, so every rule is tested without either.

use serde_json::{json, Map, Value};

/// A tool as the shim needs it: a name, a line of help and a JSON schema for its arguments.
#[derive(Clone, Debug, PartialEq)]
pub struct Def {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// One call read out of a model's text.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub name: String,
    pub arguments: Value,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parsed {
    pub calls: Vec<Call>,
    /// The reply with the call blocks cut out (what the model said besides asking).
    pub text: String,
    /// What was repaired, for the run log.
    pub notes: Vec<String>,
}

// ---- a forgiving value reader ------------------------------------------------------------------------------------

struct Reader<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> Reader<'a> {
    fn new(s: &'a str, at: usize) -> Self {
        Reader { s: s.as_bytes(), i: at }
    }

    fn ws(&mut self) {
        while self.i < self.s.len() && (self.s[self.i] as char).is_whitespace() {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.ws();
        if self.s.get(self.i) == Some(&c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn word(&mut self) -> String {
        let st = self.i;
        while self.i < self.s.len() && (self.s[self.i].is_ascii_alphanumeric() || b"_-.".contains(&self.s[self.i])) {
            self.i += 1;
        }
        String::from_utf8_lossy(&self.s[st..self.i]).into_owned()
    }

    fn string(&mut self) -> Option<String> {
        let q = *self.s.get(self.i)?;
        if q != b'"' && q != b'\'' {
            return None;
        }
        self.i += 1;
        let mut out = Vec::new();
        while self.i < self.s.len() {
            let c = self.s[self.i];
            self.i += 1;
            if c == q {
                return Some(String::from_utf8_lossy(&out).into_owned());
            }
            if c == b'\\' && self.i < self.s.len() {
                let e = self.s[self.i];
                self.i += 1;
                match e {
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'r' => out.push(b'\r'),
                    b'u' if self.i + 4 <= self.s.len() => {
                        let hex = String::from_utf8_lossy(&self.s[self.i..self.i + 4]).into_owned();
                        if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                            let mut b = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut b).as_bytes());
                            self.i += 4;
                        }
                    }
                    other => out.push(other),
                }
            } else {
                out.push(c);
            }
        }
        None
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > 24 {
            return None;
        }
        self.ws();
        match *self.s.get(self.i)? {
            b'{' => {
                self.i += 1;
                let mut m = Map::new();
                loop {
                    if self.eat(b'}') {
                        return Some(Value::Object(m));
                    }
                    self.ws();
                    let key = match self.s.get(self.i)? {
                        b'"' | b'\'' => self.string()?,
                        _ => {
                            let w = self.word();
                            if w.is_empty() {
                                return None;
                            }
                            w
                        }
                    };
                    if !self.eat(b':') && !self.eat(b'=') {
                        return None;
                    }
                    let v = self.value(depth + 1)?;
                    m.insert(key, v);
                    if !self.eat(b',') && self.s.get(self.i) != Some(&b'}') {
                        self.ws();
                        if self.s.get(self.i) != Some(&b'}') {
                            return None;
                        }
                    }
                }
            }
            b'[' => {
                self.i += 1;
                let mut a = vec![];
                loop {
                    if self.eat(b']') {
                        return Some(Value::Array(a));
                    }
                    a.push(self.value(depth + 1)?);
                    if !self.eat(b',') {
                        self.ws();
                        if self.s.get(self.i) != Some(&b']') {
                            return None;
                        }
                    }
                }
            }
            b'"' | b'\'' => self.string().map(Value::String),
            _ => {
                let w = self.word();
                match w.as_str() {
                    "true" | "True" => Some(json!(true)),
                    "false" | "False" => Some(json!(false)),
                    "null" | "None" | "nil" => Some(Value::Null),
                    "" => None,
                    n => {
                        if let Ok(i) = n.parse::<i64>() {
                            Some(json!(i))
                        } else {
                            n.parse::<f64>().ok().filter(|f| f.is_finite()).map(|f| json!(f))
                        }
                    }
                }
            }
        }
    }
}

/// Reads one value (JSON, or the Python-ish dialect small models write) from the start of `s`.
pub fn lenient(s: &str) -> Option<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(s.trim()) {
        return Some(v);
    }
    let mut r = Reader::new(s, 0);
    let v = r.value(0)?;
    r.ws();
    (r.i >= r.s.len()).then_some(v)
}

// ---- names -------------------------------------------------------------------------------------------------------

fn norm(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// The tool a written name means: exact, then without case and separators (`FS-Read` for `fs_read`), then a prefix or a
/// `functions.` / `tools.` qualifier. `None` when nothing fits or two tools fit equally.
pub fn resolve_name<'a>(name: &str, defs: &'a [Def]) -> Option<&'a Def> {
    let name = name.trim();
    if let Some(d) = defs.iter().find(|d| d.name == name) {
        return Some(d);
    }
    let bare = name.rsplit(['.', '/', ':']).next().unwrap_or(name);
    let n = norm(bare);
    if n.is_empty() {
        return None;
    }
    let hits: Vec<&Def> = defs.iter().filter(|d| norm(&d.name) == n).collect();
    if hits.len() == 1 {
        return Some(hits[0]);
    }
    if n.len() >= 4 {
        let hits: Vec<&Def> = defs.iter().filter(|d| norm(&d.name).starts_with(&n)).collect();
        if hits.len() == 1 {
            return Some(hits[0]);
        }
    }
    None
}

// ---- reading calls out of values -----------------------------------------------------------------------------------

const NAME_KEYS: &[&str] = &[
    "name",
    "tool",
    "tool_name",
    "function_name",
    "function",
    "action",
    "command",
];
const ARG_KEYS: &[&str] = &[
    "arguments",
    "parameters",
    "params",
    "args",
    "input",
    "tool_input",
    "action_input",
    "inputs",
];

fn args_of(v: &Value) -> Value {
    match v {
        Value::String(s) => lenient(s).filter(Value::is_object).unwrap_or_else(|| json!({})),
        Value::Object(_) => v.clone(),
        _ => json!({}),
    }
}

/// A call-shaped value: `{"name":..,"arguments":..}`, OpenAI's `{"type":"function","function":{..}}`, a
/// `{"tool_calls":[..]}` wrapper or `{"fs_read": {..}}`.
fn calls_in(v: &Value, defs: &[Def], out: &mut Vec<Call>) {
    match v {
        Value::Array(a) => {
            for x in a {
                calls_in(x, defs, out);
            }
        }
        Value::Object(m) => {
            for k in ["tool_calls", "calls", "tools"] {
                if let Some(inner) = m.get(k).filter(|x| x.is_array()) {
                    calls_in(inner, defs, out);
                    return;
                }
            }
            if let Some(f) = m.get("function").filter(|f| f.is_object()) {
                calls_in(f, defs, out);
                return;
            }
            for k in NAME_KEYS {
                if let Some(Value::String(n)) = m.get(*k) {
                    if let Some(d) = resolve_name(n, defs) {
                        let args = ARG_KEYS.iter().find_map(|a| m.get(*a)).map(args_of).unwrap_or_else(|| {
                            // arguments written beside the name: {"name": "fs_read", "path": "a"}
                            let rest: Map<String, Value> = m
                                .iter()
                                .filter(|(k2, _)| !NAME_KEYS.contains(&k2.as_str()) && k2.as_str() != "type")
                                .map(|(k2, v2)| (k2.clone(), v2.clone()))
                                .collect();
                            Value::Object(rest)
                        });
                        out.push(Call {
                            name: d.name.clone(),
                            arguments: args,
                        });
                        return;
                    }
                }
            }
            if m.len() == 1 {
                let (k, v1) = m.iter().next().unwrap();
                if let Some(d) = resolve_name(k, defs) {
                    out.push(Call {
                        name: d.name.clone(),
                        arguments: args_of(v1),
                    });
                }
            }
        }
        _ => {}
    }
}

/// `<function=name><parameter=k>v</parameter></function>` (the Qwen coder dialect).
fn function_tags(text: &str, defs: &[Def], calls: &mut Vec<Call>, spans: &mut Vec<(usize, usize)>) {
    let mut at = 0;
    while let Some(p) = text[at..].find("<function=") {
        let st = at + p;
        let after = st + "<function=".len();
        let Some(close) = text[after..].find('>') else { break };
        let name = text[after..after + close].trim().trim_matches('"');
        let body_st = after + close + 1;
        let (body, end) = match text[body_st..].find("</function>") {
            Some(e) => (&text[body_st..body_st + e], body_st + e + "</function>".len()),
            None => (&text[body_st..], text.len()),
        };
        if let Some(d) = resolve_name(name, defs) {
            let mut args = Map::new();
            let mut b = body;
            while let Some(ps) = b.find("<parameter=") {
                let rest = &b[ps + "<parameter=".len()..];
                let Some(gt) = rest.find('>') else { break };
                let key = rest[..gt].trim().trim_matches('"').to_string();
                let val_st = gt + 1;
                let (val, used) = match rest[val_st..].find("</parameter>") {
                    Some(e) => (&rest[val_st..val_st + e], val_st + e + "</parameter>".len()),
                    None => (&rest[val_st..], rest.len()),
                };
                let val = val.trim_matches('\n');
                args.insert(
                    key,
                    lenient(val).filter(|v| !v.is_string()).unwrap_or_else(|| json!(val)),
                );
                b = &rest[used..];
            }
            calls.push(Call {
                name: d.name.clone(),
                arguments: Value::Object(args),
            });
            spans.push((st, end));
        }
        at = end.max(st + 1);
    }
}

/// `name(a=1, b="x")` for a name that is a known tool; also `name({"a": 1})`.
fn pythonic(text: &str, defs: &[Def], calls: &mut Vec<Call>, spans: &mut Vec<(usize, usize)>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_')
            || (i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            i += 1;
            continue;
        }
        let st = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || b"_.".contains(&bytes[i])) {
            i += 1;
        }
        if bytes.get(i) != Some(&b'(') {
            continue;
        }
        let Some(d) = resolve_name(&text[st..i], defs).filter(|_| {
            defs.iter()
                .any(|d| norm(&d.name) == norm(text[st..i].rsplit('.').next().unwrap_or("")))
        }) else {
            continue;
        };
        let mut r = Reader::new(text, i + 1);
        let mut args = Map::new();
        let mut ok = true;
        let mut pos = 0;
        loop {
            if r.eat(b')') {
                break;
            }
            r.ws();
            let save = r.i;
            let w = r.word();
            let keyed = !w.is_empty() && r.eat(b'=') && r.s.get(r.i) != Some(&b'=');
            if keyed {
                match r.value(0) {
                    Some(v) => {
                        args.insert(w, v);
                    }
                    None => {
                        ok = false;
                        break;
                    }
                }
            } else {
                r.i = save;
                match r.value(0) {
                    Some(Value::Object(m)) if pos == 0 && args.is_empty() => args = m,
                    Some(v) => {
                        let key = first_required(d, pos);
                        args.insert(key, v);
                    }
                    None => {
                        ok = false;
                        break;
                    }
                }
                pos += 1;
            }
            if !r.eat(b',') {
                r.ws();
                if r.s.get(r.i) != Some(&b')') {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            calls.push(Call {
                name: d.name.clone(),
                arguments: Value::Object(args),
            });
            spans.push((st, r.i));
            i = r.i;
        }
    }
}

/// The name of the n-th property of a tool (required ones first), for a positional argument.
fn first_required(d: &Def, n: usize) -> String {
    let mut names: Vec<String> = d.parameters["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    if let Some(p) = d.parameters["properties"].as_object() {
        for k in p.keys() {
            if !names.contains(k) {
                names.push(k.clone());
            }
        }
    }
    names.get(n).cloned().unwrap_or_else(|| format!("arg{n}"))
}

/// Reads the tool calls out of a model's reply. Only calls to a tool in `defs` count; anything else is left as text.
pub fn parse(text: &str, defs: &[Def]) -> Parsed {
    let mut calls: Vec<Call> = vec![];
    let mut spans: Vec<(usize, usize)> = vec![];
    let mut notes = vec![];
    if defs.is_empty() || text.trim().is_empty() {
        return Parsed {
            text: text.trim().to_string(),
            ..Default::default()
        };
    }
    // reasoning is not a call, even when it quotes one
    let mut think: Vec<(usize, usize)> = vec![];
    let mut at = 0;
    while let Some(s) = text[at..].find("<think>") {
        let st = at + s;
        let end = text[st..].find("</think>").map(|e| st + e + 8).unwrap_or(text.len());
        think.push((st, end));
        at = end;
    }
    let in_think = |p: usize| think.iter().any(|(a, b)| p >= *a && p < *b);

    function_tags(text, defs, &mut calls, &mut spans);
    // JSON values anywhere in the text (inside tags, fences or bare)
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if (c == b'{' || c == b'[') && !in_think(i) && !spans.iter().any(|(a, b)| i >= *a && i < *b) {
            let mut r = Reader::new(text, i);
            if let Some(v) = r.value(0) {
                let mut found = vec![];
                calls_in(&v, defs, &mut found);
                if !found.is_empty() {
                    calls.extend(found);
                    spans.push((i, r.i));
                    i = r.i;
                    continue;
                }
            }
        }
        i += 1;
    }
    if calls.is_empty() {
        pythonic(text, defs, &mut calls, &mut spans);
    }
    if calls.is_empty() {
        return Parsed {
            text: text.trim().to_string(),
            ..Default::default()
        };
    }
    // cut the call blocks and the tags around them out of the text
    spans.sort();
    let mut out = String::new();
    let mut last = 0;
    for (a, b) in &spans {
        if *a >= last {
            out.push_str(&text[last..*a]);
            last = *b;
        }
    }
    out.push_str(&text[last..]);
    for tag in [
        "<tool_call>",
        "</tool_call>",
        "<|python_tag|>",
        "<|eom_id|>",
        "<tool_calls>",
        "</tool_calls>",
        "<function_call>",
        "</function_call>",
    ] {
        out = out.replace(tag, "");
    }
    let out = strip_empty_fences(&out);
    for c in &mut calls {
        let d = defs.iter().find(|d| d.name == c.name).expect("resolved");
        notes.extend(
            coerce(&mut c.arguments, &d.parameters)
                .into_iter()
                .map(|n| format!("{}: {n}", c.name)),
        );
    }
    Parsed {
        calls,
        text: out.trim().to_string(),
        notes,
    }
}

fn strip_empty_fences(s: &str) -> String {
    let mut out = s.to_string();
    for open in ["```json", "```JSON", "```tool_call", "```python", "```"] {
        while let Some(a) = out.find(open) {
            let after = a + open.len();
            let Some(b) = out[after..].find("```") else { break };
            if out[after..after + b].trim().is_empty() {
                out.replace_range(a..after + b + 3, "");
            } else {
                break;
            }
        }
    }
    out
}

// ---- repairing arguments --------------------------------------------------------------------------------------------

fn type_of(schema: &Value) -> Option<&str> {
    match &schema["type"] {
        Value::String(s) => Some(s.as_str()),
        Value::Array(a) => a.iter().filter_map(Value::as_str).find(|t| *t != "null"),
        _ => None,
    }
}

/// Makes arguments fit the schema where the intent is plain: `"5"` for an integer, `"true"` for a boolean, a number for
/// a string, a JSON string for an array or object. Returns what it changed.
pub fn coerce(args: &mut Value, schema: &Value) -> Vec<String> {
    let mut notes = vec![];
    if !args.is_object() {
        *args = json!({});
    }
    let Some(props) = schema["properties"].as_object() else {
        return notes;
    };
    let m = args.as_object_mut().expect("object");
    // a key spelled differently (FilePath for file_path) is the property it means
    let keys: Vec<String> = m.keys().cloned().collect();
    for k in keys {
        if props.contains_key(&k) {
            continue;
        }
        let hits: Vec<&String> = props.keys().filter(|p| norm(p) == norm(&k)).collect();
        if hits.len() == 1 && !m.contains_key(hits[0]) {
            let v = m.remove(&k).expect("key");
            notes.push(format!("{k} read as {}", hits[0]));
            m.insert(hits[0].clone(), v);
        }
    }
    for (k, sch) in props {
        let Some(v) = m.get_mut(k) else { continue };
        let before = v.clone();
        match (type_of(sch), &before) {
            (Some("integer"), Value::String(s)) => {
                if let Ok(n) = s.trim().parse::<i64>() {
                    *v = json!(n);
                } else if let Ok(f) = s.trim().parse::<f64>() {
                    if f.fract() == 0.0 {
                        *v = json!(f as i64);
                    }
                }
            }
            (Some("integer"), Value::Number(n))
                if n.as_f64()
                    .map(|f| f.fract() == 0.0 && n.as_i64().is_none())
                    .unwrap_or(false) =>
            {
                *v = json!(n.as_f64().unwrap_or(0.0) as i64);
            }
            (Some("number"), Value::String(s)) => {
                if let Ok(f) = s.trim().parse::<f64>() {
                    *v = json!(f);
                }
            }
            (Some("boolean"), Value::String(s)) => match s.trim().to_lowercase().as_str() {
                "true" | "yes" | "1" => *v = json!(true),
                "false" | "no" | "0" => *v = json!(false),
                _ => {}
            },
            (Some("boolean"), Value::Number(n)) => *v = json!(n.as_i64().unwrap_or(0) != 0),
            (Some("string"), Value::Number(_)) | (Some("string"), Value::Bool(_)) => *v = json!(before.to_string()),
            (Some("array"), Value::String(s)) => {
                if let Some(a) = lenient(s).filter(Value::is_array) {
                    *v = a;
                } else {
                    *v = json!([s]);
                }
            }
            (Some("array"), x) if !x.is_array() && !x.is_null() => *v = json!([x.clone()]),
            (Some("object"), Value::String(s)) => {
                if let Some(o) = lenient(s).filter(Value::is_object) {
                    *v = o;
                }
            }
            _ => {}
        }
        if *v != before {
            notes.push(format!("{k} was {} and is {}", short(&before), short(v)));
        }
    }
    notes
}

fn short(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 40 {
        format!("{}...", s.chars().take(40).collect::<String>())
    } else {
        s
    }
}

/// The required arguments a call lacks, and the keys it has that the tool does not take.
pub fn problems(args: &Value, schema: &Value) -> Vec<String> {
    let mut out = vec![];
    let props = schema["properties"].as_object();
    for r in schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if args.get(r).map(Value::is_null).unwrap_or(true) {
            out.push(format!("missing required argument `{r}`"));
        }
    }
    if let (Some(p), Some(m)) = (props, args.as_object()) {
        for k in m.keys() {
            if !p.contains_key(k) {
                out.push(format!(
                    "unknown argument `{k}` (known: {})",
                    p.keys().cloned().collect::<Vec<_>>().join(", ")
                ));
            }
        }
        for (k, sch) in p {
            if let (Some(en), Some(v)) = (sch["enum"].as_array(), m.get(k)) {
                if !en.contains(v) {
                    out.push(format!("`{k}` must be one of {}", Value::Array(en.clone())));
                }
            }
        }
    }
    out
}

// ---- teaching a model with no tool template ----------------------------------------------------------------------------

fn sig_type(p: &Value) -> String {
    let t = type_of(p).unwrap_or("any").to_string();
    match p["enum"].as_array() {
        Some(e) => format!(
            "one of {}",
            e.iter().map(|x| x.to_string()).collect::<Vec<_>>().join("|")
        ),
        None => t,
    }
}

/// One line per tool: `name(path: string, start_line?: integer) - what it does`.
pub fn signature(d: &Def) -> String {
    let req: Vec<&str> = d.parameters["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut parts = vec![];
    if let Some(p) = d.parameters["properties"].as_object() {
        for (k, v) in p {
            let opt = if req.contains(&k.as_str()) { "" } else { "?" };
            parts.push(format!("{k}{opt}: {}", sig_type(v)));
        }
    }
    let desc: String = d.description.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("- {}({}) - {}", d.name, parts.join(", "), desc)
}

/// The text that teaches a model to ask for a tool. Short on purpose: a small model reads all of it on every turn.
pub fn prompt(defs: &[Def]) -> String {
    if defs.is_empty() {
        return String::new();
    }
    let mut s = String::from(
        "You can use tools. To use one, reply with ONLY a block like this, and nothing else:\n\
         <tool_call>{\"name\": \"TOOL\", \"arguments\": {\"ARG\": \"VALUE\"}}</tool_call>\n\
         Write one block per call. You will get each result back as a message; then answer or call another tool. \
         Call a tool only when it is needed; when you can answer directly, just answer. Never invent a result. \
         Use only the names and arguments below.\nTools:\n",
    );
    for d in defs {
        s.push_str(&signature(d));
        s.push('\n');
    }
    s
}

/// What to tell the model when its call could not be used, so its next try is right.
pub fn correction(name: &str, why: &str, defs: &[Def]) -> String {
    match defs.iter().find(|d| d.name == name) {
        Some(d) => format!(
            "The call to {name} could not run: {why}. Usage: {}",
            signature(d).trim_start_matches("- ")
        ),
        None => format!(
            "There is no tool named {name}. The tools are: {}.",
            defs.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// True when an upstream error says the model or its template cannot take a `tools` list.
pub fn tools_unsupported(err: &str) -> bool {
    let e = err.to_lowercase();
    (e.contains("tool") || e.contains("function call"))
        && (e.contains("not support")
            || e.contains("unsupported")
            || e.contains("does not")
            || e.contains("jinja")
            || e.contains("template")
            || e.contains("invalid"))
}

/// The tool list of an OpenAI chat request (`tools: [{type: "function", function: {name, description, parameters}}]`).
pub fn defs_from_request(tools: &Value) -> Vec<Def> {
    tools
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|t| {
                    let f = t.get("function")?;
                    Some(Def {
                        name: f.get("name")?.as_str()?.to_string(),
                        description: f.get("description").and_then(Value::as_str).unwrap_or("").to_string(),
                        parameters: f
                            .get("parameters")
                            .cloned()
                            .unwrap_or_else(|| json!({"type": "object"})),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Turns calls a model wrote as text into structured `tool_calls` in a finished (not streamed) chat answer, the way a
/// model with a tool template answers. Only a choice that has text and no `tool_calls` of its own is touched, and only
/// calls to a tool in the request count. Returns how many calls were made.
pub fn lift_text_calls(resp: &mut Value, request_tools: &Value) -> usize {
    let defs = defs_from_request(request_tools);
    if defs.is_empty() {
        return 0;
    }
    let mut made = 0;
    let Some(choices) = resp.get_mut("choices").and_then(Value::as_array_mut) else {
        return 0;
    };
    for choice in choices {
        let Some(msg) = choice.get_mut("message") else { continue };
        if msg
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        {
            continue;
        }
        let Some(text) = msg.get("content").and_then(Value::as_str).map(str::to_string) else {
            continue;
        };
        let parsed = parse(&text, &defs);
        if parsed.calls.is_empty() {
            continue;
        }
        let calls: Vec<Value> = parsed
            .calls
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let mut args = c.arguments.clone();
                if let Some(d) = defs.iter().find(|d| d.name == c.name) {
                    coerce(&mut args, &d.parameters);
                }
                json!({
                    "id": format!("call_{}", made + i),
                    "type": "function",
                    "function": {"name": c.name, "arguments": args.to_string()}
                })
            })
            .collect();
        made += calls.len();
        msg["tool_calls"] = Value::Array(calls);
        msg["content"] = if parsed.text.is_empty() {
            Value::Null
        } else {
            Value::String(parsed.text)
        };
        choice["finish_reason"] = json!("tool_calls");
    }
    made
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req_tools() -> Value {
        json!([{"type":"function","function":{"name":"calc","description":"Add.","parameters":{"type":"object","properties":{"a":{"type":"integer"},"b":{"type":"integer"}},"required":["a","b"]}}}])
    }

    fn answer(content: &str) -> Value {
        json!({"choices":[{"index":0,"message":{"role":"assistant","content":content},"finish_reason":"stop"}]})
    }

    #[test]
    fn a_call_written_as_text_becomes_a_structured_tool_call() {
        let mut r = answer("<tool_call>{\"name\": \"calc\", \"arguments\": {\"a\": \"2\", \"b\": 3}}</tool_call>");
        assert_eq!(lift_text_calls(&mut r, &req_tools()), 1);
        let c = &r["choices"][0];
        assert_eq!(c["finish_reason"], "tool_calls");
        assert!(c["message"]["content"].is_null());
        let f = &c["message"]["tool_calls"][0]["function"];
        assert_eq!(f["name"], "calc");
        let args: Value = serde_json::from_str(f["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(args, json!({"a": 2, "b": 3}), "the string \"2\" is made an integer");
    }

    #[test]
    fn plain_answers_calls_to_unknown_tools_and_real_tool_calls_are_left_alone() {
        let mut plain = answer("The sum is 5.");
        assert_eq!(lift_text_calls(&mut plain, &req_tools()), 0);
        assert_eq!(plain, answer("The sum is 5."));
        let mut other = answer("<tool_call>{\"name\": \"rm_rf\", \"arguments\": {}}</tool_call>");
        let before = other.clone();
        assert_eq!(lift_text_calls(&mut other, &req_tools()), 0);
        assert_eq!(other, before);
        let mut real = answer("<tool_call>{\"name\": \"calc\", \"arguments\": {\"a\": 1, \"b\": 1}}</tool_call>");
        real["choices"][0]["message"]["tool_calls"] =
            json!([{"id": "x", "type": "function", "function": {"name": "calc", "arguments": "{}"}}]);
        let before = real.clone();
        assert_eq!(lift_text_calls(&mut real, &req_tools()), 0);
        assert_eq!(real, before, "a model's own tool_calls win");
        assert_eq!(
            lift_text_calls(&mut answer("x"), &json!([])),
            0,
            "no tools in the request"
        );
    }

    fn defs() -> Vec<Def> {
        vec![
            Def {
                name: "fs_read".into(),
                description: "Read a file.".into(),
                parameters: json!({"type":"object","properties":{"path":{"type":"string"},"start_line":{"type":"integer"}},"required":["path"]}),
            },
            Def {
                name: "calc".into(),
                description: "Do arithmetic.".into(),
                parameters: json!({"type":"object","properties":{"expression":{"type":"string"}},"required":["expression"]}),
            },
            Def {
                name: "web_fetch".into(),
                description: "Fetch a page.".into(),
                parameters: json!({"type":"object","properties":{"url":{"type":"string"},"raw":{"type":"boolean"}},"required":["url"]}),
            },
        ]
    }

    fn one(text: &str) -> Call {
        let p = parse(text, &defs());
        assert_eq!(p.calls.len(), 1, "{text} -> {p:?}");
        p.calls[0].clone()
    }

    #[test]
    fn a_call_whose_opening_tag_was_swallowed_is_still_read() {
        // what Bonsai-4B returned through a tools-capable server: the JSON, then a lone closing tag
        let text = "{\"name\": \"calc\", \"arguments\": {\"expression\": \"17 * 23\"}}\n</tool_call>";
        let got = parse(text, &defs());
        assert_eq!(got.calls.len(), 1, "{got:?}");
        assert_eq!(got.calls[0].name, "calc");
        assert_eq!(got.calls[0].arguments["expression"], "17 * 23");
        assert!(got.text.trim().is_empty(), "{:?}", got.text);
    }

    #[test]
    fn a_plain_json_call_is_read() {
        let c = one(r#"{"name": "fs_read", "arguments": {"path": "a.txt"}}"#);
        assert_eq!(c.name, "fs_read");
        assert_eq!(c.arguments, json!({"path": "a.txt"}));
    }

    #[test]
    fn the_hermes_block_and_a_fenced_block_are_read_and_cut_from_the_text() {
        let p = parse(
            "Sure.\n<tool_call>\n{\"name\":\"calc\",\"arguments\":{\"expression\":\"2+2\"}}\n</tool_call>",
            &defs(),
        );
        assert_eq!(p.calls[0].arguments, json!({"expression": "2+2"}));
        assert_eq!(p.text, "Sure.");
        let p = parse(
            "```json\n{\"tool\":\"calc\",\"parameters\":{\"expression\":\"3*3\"}}\n```",
            &defs(),
        );
        assert_eq!(p.calls[0].name, "calc");
        assert_eq!(p.text, "");
    }

    #[test]
    fn openai_shapes_and_a_list_of_calls_are_read() {
        let p = parse(
            r#"[{"type":"function","function":{"name":"fs_read","arguments":"{\"path\":\"x\"}"}},{"name":"calc","arguments":{"expression":"1"}}]"#,
            &defs(),
        );
        assert_eq!(p.calls.len(), 2);
        assert_eq!(p.calls[0].arguments, json!({"path": "x"}));
        let c = one(r#"{"tool_calls":[{"function":{"name":"calc","arguments":{"expression":"5"}}}]}"#);
        assert_eq!(c.name, "calc");
        assert_eq!(one(r#"{"fs_read": {"path": "z"}}"#).arguments, json!({"path": "z"}));
    }

    #[test]
    fn small_model_json_mistakes_are_forgiven() {
        let c = one("{'name': 'fs_read', 'arguments': {'path': 'a.txt', 'start_line': '3',}}");
        assert_eq!(c.arguments, json!({"path": "a.txt", "start_line": 3}));
        let c = one("{name: \"calc\", arguments: {expression: \"1+1\"}}");
        assert_eq!(c.arguments, json!({"expression": "1+1"}));
        let c = one(r#"{"name": "web_fetch", "arguments": {"url": "http://x", "raw": "true"}}"#);
        assert_eq!(c.arguments["raw"], json!(true));
    }

    #[test]
    fn the_function_tag_dialect_is_read() {
        let c = one("<tool_call>\n<function=fs_read>\n<parameter=path>\nsrc/a.rs\n</parameter>\n<parameter=start_line>\n4\n</parameter>\n</function>\n</tool_call>");
        assert_eq!(c.arguments, json!({"path": "src/a.rs", "start_line": 4}));
    }

    #[test]
    fn a_pythonic_call_is_read_with_keywords_or_by_position() {
        assert_eq!(
            one("[fs_read(path=\"a.txt\", start_line=2)]").arguments,
            json!({"path": "a.txt", "start_line": 2})
        );
        assert_eq!(one("calc(\"6*7\")").arguments, json!({"expression": "6*7"}));
        assert_eq!(
            one("<|python_tag|>web_fetch(url='http://x', raw=False)").arguments,
            json!({"url": "http://x", "raw": false})
        );
    }

    #[test]
    fn names_are_matched_loosely_but_never_guessed() {
        let d = defs();
        assert_eq!(resolve_name("FS-Read", &d).unwrap().name, "fs_read");
        assert_eq!(resolve_name("functions.calc", &d).unwrap().name, "calc");
        assert_eq!(resolve_name("web", &d), None, "too short a prefix is not a match");
        assert_eq!(resolve_name("web_f", &d).unwrap().name, "web_fetch");
        assert_eq!(resolve_name("delete_all", &d), None);
        assert_eq!(one(r#"{"name":"FsRead","arguments":{"path":"a"}}"#).name, "fs_read");
    }

    #[test]
    fn json_about_something_else_is_not_a_call() {
        let p = parse(
            r#"The config is {"name": "alpha", "arguments": 3} and a list [1, 2]."#,
            &defs(),
        );
        assert!(p.calls.is_empty());
        assert!(p.text.contains("alpha"));
        let p = parse(r#"{"name": "rm_rf", "arguments": {"path": "/"}}"#, &defs());
        assert!(p.calls.is_empty(), "a tool that was not offered is never run");
    }

    #[test]
    fn a_call_quoted_inside_thinking_does_not_run() {
        let p = parse(
            "<think>maybe {\"name\":\"calc\",\"arguments\":{\"expression\":\"1\"}}</think>The answer is 1.",
            &defs(),
        );
        assert!(p.calls.is_empty());
    }

    #[test]
    fn arguments_are_fitted_to_the_schema() {
        let d = defs();
        let mut a = json!({"Path": 5, "start_line": "7.0"});
        let notes = coerce(&mut a, &d[0].parameters);
        assert_eq!(a, json!({"path": "5", "start_line": 7}));
        assert_eq!(notes.len(), 3, "{notes:?}");
        let mut a = json!("garbage");
        coerce(&mut a, &d[0].parameters);
        assert_eq!(a, json!({}));
    }

    #[test]
    fn problems_name_what_is_missing_unknown_or_out_of_range() {
        let s = json!({"type":"object","properties":{"mode":{"type":"string","enum":["a","b"]},"n":{"type":"integer"}},"required":["n"]});
        let p = problems(&json!({"mode": "c", "x": 1}), &s);
        assert_eq!(p.len(), 3, "{p:?}");
        assert!(problems(&json!({"n": 1, "mode": "a"}), &s).is_empty());
    }

    #[test]
    fn the_prompt_lists_each_tool_in_one_short_line() {
        let p = prompt(&defs());
        assert!(
            p.contains("- fs_read(path: string, start_line?: integer) - Read a file."),
            "{p}"
        );
        assert!(p.contains("<tool_call>"));
        assert!(
            p.len() < 1200,
            "a prompt a small model reads each turn stays short: {}",
            p.len()
        );
        assert_eq!(prompt(&[]), "");
    }

    #[test]
    fn a_correction_shows_the_usage_or_the_real_names() {
        let d = defs();
        assert!(correction("calc", "missing expression", &d).contains("calc(expression: string)"));
        assert!(correction("nope", "", &d).contains("fs_read, calc, web_fetch"));
    }

    #[test]
    fn upstream_errors_about_tools_are_told_apart() {
        assert!(tools_unsupported("model does not support tools"));
        assert!(tools_unsupported(
            "Chat template error: tools are not supported by this jinja template"
        ));
        assert!(!tools_unsupported("out of memory"));
    }

    #[test]
    fn a_reply_with_no_call_comes_back_unchanged() {
        let p = parse("  The capital is Paris.  ", &defs());
        assert!(p.calls.is_empty());
        assert_eq!(p.text, "The capital is Paris.");
    }
}
