//! Line-preserving Jinja2 -> MiniJinja preprocessor, mutable `MutList`/`MutDict`
//! objects (for `{% do cols.append(x) %}` and `{% do d.update(...) %}`), and
//! Python-compatible method dispatch via MiniJinja's unknown-method callback.

use minijinja::value::{Enumerator, Kwargs, Object, ObjectRepr, Value};
use minijinja::{Environment, Error, ErrorKind, State};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};

/// Rewrites dbt Jinja2 constructs that MiniJinja does not parse natively while
/// preserving exact `\n` line counts so error line numbers match the editor 1:1.
///
/// Rewrites handled:
/// - `{% do return(expr) %}` -> `{{ return(expr) }}`
/// - `{% do expr %}` -> `{% set _bqx_do = (expr) %}` (preserving whitespace trim `-`)
/// - `{% set x = [] %}` -> `{% set x = _bqx_list() %}` (and `[...]` if `.append`/`.extend`/`.pop` is used)
/// - `{% set d = {} %}` -> `{% set d = _bqx_dict() %}` (and `{...}` if `.update`/`.setdefault`/`.pop` is used)
pub fn preprocess_jinja(src: &str) -> String {
    let uses_list_mut = src.contains(".append(")
        || src.contains(".extend(")
        || src.contains(".pop(")
        || src.contains(".insert(")
        || src.contains(".remove(")
        || src.contains(".clear(");
    let uses_dict_mut = src.contains(".update(") || src.contains(".setdefault(") || src.contains(".pop(");

    let mut out = String::with_capacity(src.len() + 64);
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut in_raw = false;

    while i < bytes.len() {
        // Preserve Jinja comments `{# ... #}` untouched.
        if !in_raw && i + 1 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'#' {
            let end = src[i + 2..].find("#}").map_or(bytes.len(), |n| i + 2 + n + 2);
            out.push_str(&src[i..end]);
            i = end;
            continue;
        }
        // Rewrite `date +/- timedelta(...)` inside expression tags `{{ ... }}`.
        if !in_raw
            && i + 1 < bytes.len()
            && bytes[i] == b'{'
            && bytes[i + 1] == b'{'
            && let Some(tag_end) = find_tag_end(src, i + 2, b'}')
        {
            let raw_inner = &src[i + 2..tag_end - 2];
            if raw_inner.contains("timedelta(") {
                let lead_trim = raw_inner.starts_with('-');
                let trail_trim = raw_inner.ends_with('-');
                let trimmed = raw_inner
                    .strip_prefix('-')
                    .unwrap_or(raw_inner)
                    .strip_suffix('-')
                    .unwrap_or(raw_inner.strip_prefix('-').unwrap_or(raw_inner));
                let rewritten = rewrite_timedelta_arith(trimmed);
                out.push_str("{{");
                if lead_trim {
                    out.push('-');
                }
                out.push_str(&rewritten);
                if trail_trim {
                    out.push('-');
                }
                out.push_str("}}");
                i = tag_end;
                continue;
            }
            out.push_str(&src[i..tag_end]);
            i = tag_end;
            continue;
        }
        // Inspect statement tags `{% ... %}`.
        if i + 1 < bytes.len()
            && bytes[i] == b'{'
            && bytes[i + 1] == b'%'
            && let Some(tag_end) = find_tag_end(src, i + 2, b'%')
        {
            let raw_inner = &src[i + 2..tag_end - 2];
            let lead_trim = raw_inner.starts_with('-');
            let trail_trim = raw_inner.ends_with('-');
            let trimmed = raw_inner
                .strip_prefix('-')
                .unwrap_or(raw_inner)
                .strip_suffix('-')
                .unwrap_or(raw_inner.strip_prefix('-').unwrap_or(raw_inner));
            let inner_trim = trimmed.trim();

            if in_raw {
                if inner_trim == "endraw" {
                    in_raw = false;
                }
                out.push_str(&src[i..tag_end]);
                i = tag_end;
                continue;
            }
            if inner_trim == "raw" {
                in_raw = true;
                out.push_str(&src[i..tag_end]);
                i = tag_end;
                continue;
            }

            let lt = if lead_trim { "-" } else { "" };
            let rt = if trail_trim { "-" } else { "" };

            if let Some(after_do) = strip_keyword(trimmed, "do") {
                let expr = after_do.trim();
                let nl_before = count_leading_newlines(trimmed) + count_leading_newlines(after_do);
                let nl_after = count_trailing_newlines(after_do);
                if expr.starts_with("return(") && expr.ends_with(')') {
                    out.push_str("{{");
                    out.push_str(lt);
                    for _ in 0..nl_before {
                        out.push('\n');
                    }
                    out.push(' ');
                    out.push_str(expr);
                    out.push(' ');
                    for _ in 0..nl_after {
                        out.push('\n');
                    }
                    out.push_str(rt);
                    out.push_str("}}");
                } else {
                    out.push_str("{%");
                    out.push_str(lt);
                    for _ in 0..nl_before {
                        out.push('\n');
                    }
                    out.push_str(" set _bqx_do = (");
                    out.push_str(expr);
                    out.push_str(") ");
                    for _ in 0..nl_after {
                        out.push('\n');
                    }
                    out.push_str(rt);
                    out.push_str("%}");
                }
                i = tag_end;
                continue;
            }

            if (uses_list_mut || uses_dict_mut)
                && let Some(rewritten) = maybe_rewrite_mutable_set(trimmed, lt, rt, uses_list_mut, uses_dict_mut)
            {
                out.push_str(&rewritten);
                i = tag_end;
                continue;
            }

            if trimmed.contains("timedelta(") {
                let rewritten = rewrite_timedelta_arith(trimmed);
                out.push_str("{%");
                out.push_str(lt);
                out.push_str(&rewritten);
                out.push_str(rt);
                out.push_str("%}");
                i = tag_end;
                continue;
            }

            out.push_str(&src[i..tag_end]);
            i = tag_end;
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strip_keyword<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    let trimmed = s.trim_start();
    let rest = trimmed.strip_prefix(kw)?;
    rest.starts_with(char::is_whitespace).then_some(rest)
}

fn count_leading_newlines(s: &str) -> usize {
    let mut n = 0;
    for b in s.bytes() {
        if b == b'\n' {
            n += 1;
        } else if !b.is_ascii_whitespace() {
            break;
        }
    }
    n
}

fn count_trailing_newlines(s: &str) -> usize {
    let mut n = 0;
    for b in s.bytes().rev() {
        if b == b'\n' {
            n += 1;
        } else if !b.is_ascii_whitespace() {
            break;
        }
    }
    n
}

fn maybe_rewrite_mutable_set(trimmed: &str, lt: &str, rt: &str, list_mut: bool, dict_mut: bool) -> Option<String> {
    let after_set = strip_keyword(trimmed, "set")?;
    // Find top-level `=` (not `==`, `!=`, `<=`, `>=`).
    let bytes = after_set.as_bytes();
    let mut eq_idx = None;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'=' {
            let prev = idx.checked_sub(1).and_then(|j| bytes.get(j)).copied().unwrap_or(0);
            let next = bytes.get(idx + 1).copied().unwrap_or(0);
            if !matches!(prev, b'=' | b'!' | b'<' | b'>') && next != b'=' {
                eq_idx = Some(idx);
                break;
            }
        }
    }
    let eq = eq_idx?;
    let lhs = &after_set[..eq];
    let rhs_raw = &after_set[eq + 1..];
    let rhs = rhs_raw.trim();
    let lead_nl = count_leading_newlines(trimmed) + count_leading_newlines(after_set) + count_leading_newlines(rhs_raw);
    let trail_nl = count_trailing_newlines(rhs_raw);

    let wrapped = if list_mut && rhs.starts_with('[') && rhs.ends_with(']') {
        if rhs == "[]" {
            "_bqx_list()".to_string()
        } else {
            format!("_bqx_list({rhs})")
        }
    } else if dict_mut && rhs.starts_with('{') && rhs.ends_with('}') {
        if rhs == "{}" {
            "_bqx_dict()".to_string()
        } else {
            format!("_bqx_dict({rhs})")
        }
    } else {
        return None;
    };

    let mut out = String::with_capacity(trimmed.len() + 24);
    out.push_str("{%");
    out.push_str(lt);
    for _ in 0..lead_nl {
        out.push('\n');
    }
    out.push_str(" set ");
    out.push_str(lhs.trim());
    out.push_str(" = ");
    out.push_str(&wrapped);
    out.push(' ');
    for _ in 0..trail_nl {
        out.push('\n');
    }
    out.push_str(rt);
    out.push_str("%}");
    Some(out)
}

/// Rewrites `<lhs> - <...timedelta(...)>` and `<lhs> + <...timedelta(...)>`
/// into `_bqx_date_sub(<lhs>, <rhs>)` / `_bqx_date_add(<lhs>, <rhs>)` while
/// preserving newlines so `modules.datetime.date.today() - modules.datetime.timedelta(days=7)`
/// works in MiniJinja.
fn rewrite_timedelta_arith(expr: &str) -> String {
    let mut s = expr.to_string();
    for _ in 0..8 {
        let Some(td_pos) = s.find("timedelta(") else { break };
        // Walk left over dotted prefix (`modules.datetime.timedelta(`).
        let mut rhs_start = td_pos;
        while rhs_start > 0 {
            let b = s.as_bytes()[rhs_start - 1];
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'.' {
                rhs_start -= 1;
            } else {
                break;
            }
        }
        // Find the operator `+` or `-` immediately preceding `rhs_start` (ignoring spaces).
        let mut op_pos = rhs_start;
        while op_pos > 0 && s.as_bytes()[op_pos - 1].is_ascii_whitespace() {
            op_pos -= 1;
        }
        if op_pos == 0 {
            break;
        }
        let op = s.as_bytes()[op_pos - 1];
        if op != b'-' && op != b'+' {
            break;
        }
        let op_idx = op_pos - 1;
        // Find matching `)` of `timedelta(...)`.
        let mut depth = 0usize;
        let mut rhs_end = None;
        for (idx, b) in s.as_bytes()[td_pos..].iter().enumerate() {
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        rhs_end = Some(td_pos + idx + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(rhs_end) = rhs_end else { break };

        // Walk left from `op_idx` to find the start of the LHS expression (stopping at `=`, `(`, `,`, keyword).
        let lhs_end = {
            let mut e = op_idx;
            while e > 0 && s.as_bytes()[e - 1].is_ascii_whitespace() {
                e -= 1;
            }
            e
        };
        let lhs_start = find_lhs_start(&s, lhs_end);
        if lhs_start >= lhs_end {
            break;
        }
        let lhs = &s[lhs_start..lhs_end];
        let rhs = &s[rhs_start..rhs_end];
        let fn_name = if op == b'-' { "_bqx_date_sub" } else { "_bqx_date_add" };
        let repl = format!("{fn_name}({lhs}, {rhs})");
        s.replace_range(lhs_start..rhs_end, &repl);
    }
    s
}

fn find_lhs_start(s: &str, end: usize) -> usize {
    let b = s.as_bytes();
    let mut i = end;
    let mut depth = 0usize;
    while i > 0 {
        let c = b[i - 1];
        match c {
            b')' | b']' => {
                depth += 1;
                i -= 1;
            }
            b'(' | b'[' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
                i -= 1;
            }
            _ if depth > 0 => {
                i -= 1;
            }
            c if c.is_ascii_alphanumeric() || c == b'_' || c == b'.' => {
                i -= 1;
            }
            _ => break,
        }
    }
    i
}

/// Finds the byte index right after `%}` (or `}}`), skipping quoted strings inside the tag.
fn find_tag_end(s: &str, start: usize, close_first: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i + 1 < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'\'' || b == b'"' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == close_first && bytes[i + 1] == b'}' {
            return Some(i + 2);
        }
        i += 1;
    }
    None
}

// ---- Mutable list & dict objects for dbt Jinja2 ----------------------------

#[derive(Debug, Default)]
pub struct MutList {
    items: Mutex<Vec<Value>>,
}

impl MutList {
    pub fn new(initial: Vec<Value>) -> Self {
        Self { items: Mutex::new(initial) }
    }
}

impl fmt::Display for MutList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let items = self.items.lock().unwrap();
        write!(f, "[")?;
        for (i, v) in items.iter().enumerate() {
            if i > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{v:?}")?;
        }
        write!(f, "]")
    }
}

impl Object for MutList {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Seq
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        let items = self.items.lock().unwrap();
        let idx = key.as_i64()?;
        let real = if idx < 0 {
            items.len().checked_sub((-idx) as usize)?
        } else {
            idx as usize
        };
        items.get(real).cloned()
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        let len = self.items.lock().unwrap().len();
        Enumerator::Seq(len)
    }

    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        match name {
            "append" => {
                if let Some(v) = args.first() {
                    self.items.lock().unwrap().push(v.clone());
                }
                Ok(Value::from(()))
            }
            "extend" => {
                if let Some(v) = args.first()
                    && let Ok(iter) = v.try_iter()
                {
                    let mut guard = self.items.lock().unwrap();
                    guard.extend(iter);
                }
                Ok(Value::from(()))
            }
            "insert" => {
                let idx = args.first().and_then(|v| v.as_i64()).unwrap_or(0).max(0) as usize;
                if let Some(v) = args.get(1) {
                    let mut guard = self.items.lock().unwrap();
                    let pos = idx.min(guard.len());
                    guard.insert(pos, v.clone());
                }
                Ok(Value::from(()))
            }
            "pop" => {
                let mut guard = self.items.lock().unwrap();
                if guard.is_empty() {
                    return Ok(Value::from(()));
                }
                let idx = match args.first().and_then(|v| v.as_i64()) {
                    Some(i) if i < 0 => guard.len().saturating_sub((-i) as usize),
                    Some(i) => (i as usize).min(guard.len() - 1),
                    None => guard.len() - 1,
                };
                Ok(guard.remove(idx))
            }
            "remove" => {
                if let Some(v) = args.first() {
                    let mut guard = self.items.lock().unwrap();
                    if let Some(pos) = guard.iter().position(|x| x == v) {
                        guard.remove(pos);
                    }
                }
                Ok(Value::from(()))
            }
            "clear" => {
                self.items.lock().unwrap().clear();
                Ok(Value::from(()))
            }
            "copy" => Ok(Value::from_object(MutList::new(self.items.lock().unwrap().clone()))),
            "count" => {
                let target = args.first();
                let n = self.items.lock().unwrap().iter().filter(|x| Some(*x) == target).count();
                Ok(Value::from(n as i64))
            }
            "index" => {
                let target = args.first();
                let guard = self.items.lock().unwrap();
                match guard.iter().position(|x| Some(x) == target) {
                    Some(pos) => Ok(Value::from(pos as i64)),
                    None => Err(Error::new(ErrorKind::InvalidOperation, "value not in list")),
                }
            }
            "reverse" => {
                self.items.lock().unwrap().reverse();
                Ok(Value::from(()))
            }
            "sort" => {
                self.items.lock().unwrap().sort_by_key(|a| a.to_string());
                Ok(Value::from(()))
            }
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("list has no method `{name}`"))),
        }
    }
}

#[derive(Debug, Default)]
pub struct MutDict {
    entries: Mutex<BTreeMap<String, Value>>,
}

impl MutDict {
    pub fn new(initial: BTreeMap<String, Value>) -> Self {
        Self { entries: Mutex::new(initial) }
    }
}

impl fmt::Display for MutDict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let map = self.entries.lock().unwrap();
        write!(f, "{{")?;
        for (i, (k, v)) in map.iter().enumerate() {
            if i > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{k:?}: {v:?}")?;
        }
        write!(f, "}}")
    }
}

impl Object for MutDict {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Map
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        let k = key.as_str()?;
        self.entries.lock().unwrap().get(k).cloned()
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        let keys: Vec<Value> = self.entries.lock().unwrap().keys().cloned().map(Value::from).collect();
        Enumerator::Values(keys)
    }

    fn call_method(self: &Arc<Self>, _state: &mut State, name: &str, args: &[Value]) -> Result<Value, Error> {
        match name {
            "update" => {
                let mut guard = self.entries.lock().unwrap();
                for arg in args {
                    if let Ok(kw) = Kwargs::try_from(arg.clone()) {
                        for k in kw.args() {
                            if let Ok(v) = kw.get::<Value>(k) {
                                guard.insert(k.to_string(), v);
                            }
                        }
                    } else if let Ok(iter) = arg.try_iter() {
                        for k in iter {
                            if let Some(ks) = k.as_str()
                                && let Ok(v) = arg.get_item(&k)
                            {
                                guard.insert(ks.to_string(), v);
                            }
                        }
                    }
                }
                Ok(Value::from(()))
            }
            "get" => {
                let key = args.first().and_then(|v| v.as_str()).unwrap_or("");
                let def = args.get(1).cloned().unwrap_or_else(|| Value::from(()));
                Ok(self.entries.lock().unwrap().get(key).cloned().unwrap_or(def))
            }
            "setdefault" => {
                let key = args.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
                let def = args.get(1).cloned().unwrap_or_else(|| Value::from(()));
                let mut guard = self.entries.lock().unwrap();
                Ok(guard.entry(key).or_insert(def).clone())
            }
            "pop" => {
                let key = args.first().and_then(|v| v.as_str()).unwrap_or("");
                let def = args.get(1).cloned().unwrap_or_else(|| Value::from(()));
                Ok(self.entries.lock().unwrap().remove(key).unwrap_or(def))
            }
            "keys" => Ok(Value::from(self.entries.lock().unwrap().keys().cloned().map(Value::from).collect::<Vec<_>>())),
            "values" => Ok(Value::from(self.entries.lock().unwrap().values().cloned().collect::<Vec<_>>())),
            "items" => Ok(Value::from(
                self.entries
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| Value::from(vec![Value::from(k.clone()), v.clone()]))
                    .collect::<Vec<_>>(),
            )),
            "clear" => {
                self.entries.lock().unwrap().clear();
                Ok(Value::from(()))
            }
            "copy" => Ok(Value::from_object(MutDict::new(self.entries.lock().unwrap().clone()))),
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("dict has no method `{name}`"))),
        }
    }
}

/// Registers `_bqx_list()`, `_bqx_dict()`, and Python-compatible string/dict/list
/// methods on a `minijinja::Environment`.
pub fn install_python_compat(env: &mut Environment<'_>) {
    env.add_function("_bqx_list", |init: Option<Value>| -> Value {
        let mut items = Vec::new();
        if let Some(v) = init
            && let Ok(it) = v.try_iter()
        {
            items.extend(it);
        }
        Value::from_object(MutList::new(items))
    });
    env.add_function("_bqx_dict", |init: Option<Value>| -> Value {
        let mut map = BTreeMap::new();
        if let Some(v) = init
            && let Ok(it) = v.try_iter()
        {
            for k in it {
                if let Some(ks) = k.as_str()
                    && let Ok(val) = v.get_item(&k)
                {
                    map.insert(ks.to_string(), val);
                }
            }
        }
        Value::from_object(MutDict::new(map))
    });

    env.set_unknown_method_callback(|_state, value, method, args| {
        // String methods
        if let Some(s) = value.as_str() {
            return match method {
                "lower" => Ok(Value::from(s.to_lowercase())),
                "upper" => Ok(Value::from(s.to_uppercase())),
                "title" => {
                    let mut out = String::with_capacity(s.len());
                    let mut cap = true;
                    for c in s.chars() {
                        if c.is_alphanumeric() {
                            if cap {
                                out.extend(c.to_uppercase());
                                cap = false;
                            } else {
                                out.extend(c.to_lowercase());
                            }
                        } else {
                            out.push(c);
                            cap = true;
                        }
                    }
                    Ok(Value::from(out))
                }
                "capitalize" => {
                    let mut chars = s.chars();
                    let out = match chars.next() {
                        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str().to_lowercase()),
                        None => String::new(),
                    };
                    Ok(Value::from(out))
                }
                "strip" => {
                    let res = match args.first().and_then(|v| v.as_str()) {
                        Some(chars) => s.trim_matches(|c| chars.contains(c)),
                        None => s.trim(),
                    };
                    Ok(Value::from(res))
                }
                "lstrip" => {
                    let res = match args.first().and_then(|v| v.as_str()) {
                        Some(chars) => s.trim_start_matches(|c| chars.contains(c)),
                        None => s.trim_start(),
                    };
                    Ok(Value::from(res))
                }
                "rstrip" => {
                    let res = match args.first().and_then(|v| v.as_str()) {
                        Some(chars) => s.trim_end_matches(|c| chars.contains(c)),
                        None => s.trim_end(),
                    };
                    Ok(Value::from(res))
                }
                "split" => {
                    let sep = args.first().and_then(|v| v.as_str());
                    let maxsplit = args.get(1).and_then(|v| v.as_i64());
                    let parts: Vec<Value> = match (sep, maxsplit) {
                        (None, _) => s.split_whitespace().map(Value::from).collect(),
                        (Some(sep), Some(n)) if n >= 0 => s.splitn((n as usize) + 1, sep).map(Value::from).collect(),
                        (Some(sep), _) => s.split(sep).map(Value::from).collect(),
                    };
                    Ok(Value::from(parts))
                }
                "rsplit" => {
                    let sep = args.first().and_then(|v| v.as_str());
                    let maxsplit = args.get(1).and_then(|v| v.as_i64());
                    let mut parts: Vec<Value> = match (sep, maxsplit) {
                        (None, _) => s.split_whitespace().map(Value::from).collect(),
                        (Some(sep), Some(n)) if n >= 0 => {
                            let mut v: Vec<Value> = s.rsplitn((n as usize) + 1, sep).map(Value::from).collect();
                            v.reverse();
                            v
                        }
                        (Some(sep), _) => s.split(sep).map(Value::from).collect(),
                    };
                    if sep.is_none() && let Some(n) = maxsplit && n >= 0 && parts.len() > n as usize + 1 {
                        // Standard whitespace split fallback.
                        let _ = &mut parts;
                    }
                    Ok(Value::from(parts))
                }
                "replace" => {
                    let from = args.first().and_then(|v| v.as_str()).unwrap_or("");
                    let to = args.get(1).and_then(|v| v.as_str()).unwrap_or("");
                    let res = match args.get(2).and_then(|v| v.as_i64()) {
                        Some(n) if n >= 0 => s.replacen(from, to, n as usize),
                        _ => s.replace(from, to),
                    };
                    Ok(Value::from(res))
                }
                "startswith" => {
                    let arg = args.first();
                    let ok = match arg {
                        Some(v) if v.as_str().is_some() => s.starts_with(v.as_str().unwrap()),
                        Some(v) => v.try_iter().ok().is_some_and(|mut it| it.any(|x| x.as_str().is_some_and(|p| s.starts_with(p)))),
                        None => false,
                    };
                    Ok(Value::from(ok))
                }
                "endswith" => {
                    let arg = args.first();
                    let ok = match arg {
                        Some(v) if v.as_str().is_some() => s.ends_with(v.as_str().unwrap()),
                        Some(v) => v.try_iter().ok().is_some_and(|mut it| it.any(|x| x.as_str().is_some_and(|p| s.ends_with(p)))),
                        None => false,
                    };
                    Ok(Value::from(ok))
                }
                "find" => {
                    let sub = args.first().and_then(|v| v.as_str()).unwrap_or("");
                    Ok(Value::from(s.find(sub).map_or(-1i64, |i| i as i64)))
                }
                "rfind" => {
                    let sub = args.first().and_then(|v| v.as_str()).unwrap_or("");
                    Ok(Value::from(s.rfind(sub).map_or(-1i64, |i| i as i64)))
                }
                "count" => {
                    let sub = args.first().and_then(|v| v.as_str()).unwrap_or("");
                    Ok(Value::from(s.matches(sub).count() as i64))
                }
                "join" => {
                    let mut out = String::new();
                    if let Some(seq) = args.first()
                        && let Ok(it) = seq.try_iter()
                    {
                        for (i, item) in it.enumerate() {
                            if i > 0 {
                                out.push_str(s);
                            }
                            out.push_str(&item.to_string());
                        }
                    }
                    Ok(Value::from(out))
                }
                "isdigit" => Ok(Value::from(!s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))),
                "isalpha" => Ok(Value::from(!s.is_empty() && s.chars().all(char::is_alphabetic))),
                "isalnum" => Ok(Value::from(!s.is_empty() && s.chars().all(char::is_alphanumeric))),
                "format" => {
                    // Lightweight Python `"{0} {name}".format(a, name=b)` support.
                    let mut res = s.to_string();
                    let mut pos_idx = 0usize;
                    let kw = args.last().and_then(|v| Kwargs::try_from(v.clone()).ok());
                    let pos_args = if kw.is_some() { &args[..args.len() - 1] } else { args };
                    for (i, v) in pos_args.iter().enumerate() {
                        res = res.replace(&format!("{{{i}}}"), &v.to_string());
                    }
                    while let Some(at) = res.find("{}") {
                        let repl = pos_args.get(pos_idx).map(ToString::to_string).unwrap_or_default();
                        pos_idx += 1;
                        res.replace_range(at..at + 2, &repl);
                    }
                    if let Some(kw) = kw {
                        for k in kw.args() {
                            if let Ok(v) = kw.get::<Value>(k) {
                                res = res.replace(&format!("{{{k}}}"), &v.to_string());
                            }
                        }
                    }
                    Ok(Value::from(res))
                }
                _ => Err(Error::from(ErrorKind::UnknownMethod)),
            };
        }

        // Map / dict methods
        if value.kind() == minijinja::value::ValueKind::Map {
            return match method {
                "get" => {
                    let key = args.first().cloned().unwrap_or_else(|| Value::from(()));
                    let def = args.get(1).cloned().unwrap_or_else(|| Value::from(()));
                    match value.get_item(&key) {
                        Ok(v) if !v.is_undefined() => Ok(v),
                        _ => Ok(def),
                    }
                }
                "keys" => {
                    let keys: Vec<Value> = value.try_iter().map(|it| it.collect()).unwrap_or_default();
                    Ok(Value::from(keys))
                }
                "values" => {
                    let vals: Vec<Value> = value
                        .try_iter()
                        .map(|it| it.filter_map(|k| value.get_item(&k).ok()).collect())
                        .unwrap_or_default();
                    Ok(Value::from(vals))
                }
                "items" => {
                    let pairs: Vec<Value> = value
                        .try_iter()
                        .map(|it| {
                            it.filter_map(|k| value.get_item(&k).ok().map(|v| Value::from(vec![k, v])))
                                .collect()
                        })
                        .unwrap_or_default();
                    Ok(Value::from(pairs))
                }
                "copy" => Ok(value.clone()),
                _ => Err(Error::from(ErrorKind::UnknownMethod)),
            };
        }

        // Sequence methods
        if value.kind() == minijinja::value::ValueKind::Seq {
            return match method {
                "count" => {
                    let target = args.first();
                    let n = value.try_iter().map(|it| it.filter(|x| Some(x) == target).count()).unwrap_or(0);
                    Ok(Value::from(n as i64))
                }
                "index" => {
                    let target = args.first();
                    if let Ok(mut it) = value.try_iter()
                        && let Some(pos) = it.position(|x| Some(&x) == target)
                    {
                        return Ok(Value::from(pos as i64));
                    }
                    Err(Error::new(ErrorKind::InvalidOperation, "value not in sequence"))
                }
                "copy" => Ok(value.clone()),
                _ => Err(Error::from(ErrorKind::UnknownMethod)),
            };
        }

        Err(Error::from(ErrorKind::UnknownMethod))
    });
}
